//! Prove the targets of a Document's anonymous Characteristics declarations.

use super::{
    json, route_logical_address, LogicalViewReadAuthority, MetadataAddress, NodeKind,
    QualifiedAddress, RefusalCode, RefusalDetail, Value, ViewError, ViewSourceSnapshot,
};
use std::collections::BTreeMap;
use unica_address::address::AddressSegment;
use unica_metadata::identifier::is_1c_identifier;
use unica_metadata::validation_subject::MetaLocalInfo;
use unica_metadata::{metadata_name_eq, MetaElementData};

struct Reference<'a> {
    relation: &'static str,
    path: &'a str,
    at: QualifiedAddress,
}

impl LogicalViewReadAuthority<'_> {
    pub(super) fn characteristic_relations(
        &self,
        source_set: &str,
        local: &MetaLocalInfo,
        admitted: &ViewSourceSnapshot,
    ) -> Result<(Vec<Value>, usize), ViewError> {
        let Some(Some(declarations)) = &local.declarations.characteristics else {
            return Ok((Vec::new(), 0));
        };
        let mut references = Vec::new();
        let mut unavailable = 0;
        for declaration in declarations {
            self.read_checkpoint()?;
            let types = &declaration.types;
            append_group(
                source_set,
                ("characteristicTypesSource", &types.source),
                &[
                    ("characteristicTypesKeyField", &types.key_field),
                    ("characteristicTypesFilterField", &types.types_filter_field),
                ],
                &mut references,
                &mut unavailable,
            );
            let values = &declaration.values;
            append_group(
                source_set,
                ("characteristicValuesSource", &values.source),
                &[
                    ("characteristicValuesObjectField", &values.object_field),
                    ("characteristicValuesTypeField", &values.type_field),
                    ("characteristicValuesValueField", &values.value_field),
                ],
                &mut references,
                &mut unavailable,
            );
        }

        let mut by_owner = BTreeMap::<String, Vec<usize>>::new();
        for (index, reference) in references.iter().enumerate() {
            self.read_checkpoint()?;
            if route_logical_address(&reference.at, self.profile).is_err() {
                continue;
            }
            let owner = &reference.at.segments()[0];
            let name = owner.name().expect("named characteristic owner");
            by_owner
                .entry(format!("{}.{name}", owner.kind().as_str()))
                .or_default()
                .push(index);
        }

        let mut proved = vec![false; references.len()];
        for (logical_owner, indexes) in by_owner {
            self.read_checkpoint()?;
            let loaded;
            let owner = if logical_owner == local.metadata_path.as_str() {
                local
            } else {
                let Ok(target) = MetadataAddress::parse_logical(&logical_owner) else {
                    continue;
                };
                let read = self
                    .verify_registered_owner(&target, admitted)
                    .and_then(|()| {
                        self.read
                            .metadata_local(&target, &mut || self.read_checkpoint())
                    });
                loaded = match read {
                    Ok(read) => read.info,
                    Err(error)
                        if error.code() == RefusalCode::NotFound
                            || error.detail() == Some(RefusalDetail::SourceUnreadable) =>
                    {
                        continue
                    }
                    Err(error) => return Err(error),
                };
                &loaded
            };
            let mut observed = BTreeMap::new();
            for index in indexes {
                self.read_checkpoint()?;
                let reference = &references[index];
                proved[index] = *observed
                    .entry(reference.path)
                    .or_insert_with(|| has_member(owner, &reference.at.segments()[1..]));
            }
        }
        // Identity is proved per owner, but public order is declaration order.
        let mut rows = Vec::new();
        for (reference, proved) in references.into_iter().zip(proved) {
            self.read_checkpoint()?;
            if proved {
                rows.push(json!({"relation": reference.relation, "target": reference.path}));
            } else {
                unavailable += 1;
            }
        }
        Ok((rows, unavailable))
    }
}

fn append_group<'a>(
    source_set: &str,
    source: (&'static str, &'a str),
    fields: &[(&'static str, &'a str)],
    references: &mut Vec<Reference<'a>>,
    unavailable: &mut usize,
) {
    let source_at = declared_address(source_set, source.1).filter(|at| match at.segments() {
        [_] => true,
        [_, part] => part.kind() == NodeKind::TabularSection,
        _ => false,
    });
    let Some(at) = source_at else {
        *unavailable += usize::from(source.1.contains('.'))
            + fields.iter().filter(|(_, path)| path.contains('.')).count();
        return;
    };
    let first = references.len();
    references.push(Reference {
        relation: source.0,
        path: source.1,
        at,
    });
    for &(relation, path) in fields {
        let target = declared_address(source_set, path).filter(|at| {
            let Some((field, parent)) = at.segments().split_last() else {
                return false;
            };
            references[first].at.segments() == parent
                && matches!(
                    field.kind(),
                    NodeKind::Attribute
                        | NodeKind::Dimension
                        | NodeKind::Resource
                        | NodeKind::StandardAttribute
                )
        });
        if let Some(at) = target {
            references.push(Reference { relation, path, at });
        } else if path.contains('.') {
            *unavailable += 1;
        }
    }
}

fn declared_address(source_set: &str, path: &str) -> Option<QualifiedAddress> {
    if !path.contains('.') || path.contains(':') {
        return None;
    }
    let qualified = format!("{source_set}:{path}");
    let at = QualifiedAddress::parse(&qualified).ok()?;
    let [owner, ..] = at.segments() else {
        return None;
    };
    (matches!(
        owner.kind(),
        NodeKind::Catalog
            | NodeKind::Document
            | NodeKind::ChartOfCharacteristicTypes
            | NodeKind::InformationRegister
    ) && at
        .segments()
        .iter()
        .all(|part| part.name().is_some_and(is_1c_identifier))
        && at.to_string() == qualified)
        .then_some(at)
}

fn has_member(owner: &MetaLocalInfo, path: &[AddressSegment]) -> bool {
    use NodeKind::{Attribute, Dimension, Resource, StandardAttribute, TabularSection};

    let members = &owner.collections;
    match path {
        [] => true,
        [part] => match part.kind() {
            Attribute => proved_member(&members.attributes, part).is_some(),
            Dimension => proved_member(&members.dimensions, part).is_some(),
            Resource => proved_member(&members.resources, part).is_some(),
            StandardAttribute => owner
                .declarations
                .standard_attributes
                .as_ref()
                .and_then(Option::as_ref)
                .is_some_and(|rows| unique(rows.iter(), part, |row| &row.name).is_some()),
            TabularSection => proved_member(&members.tabular_sections, part).is_some(),
            _ => false,
        },
        [section, part] if section.kind() == TabularSection => {
            let Some(section) = proved_member(&members.tabular_sections, section) else {
                return false;
            };
            match part.kind() {
                Attribute => proved_member(&section.attributes, part).is_some(),
                StandardAttribute => section
                    .standard_attributes
                    .as_ref()
                    .and_then(Option::as_ref)
                    .is_some_and(|rows| unique(rows.iter(), part, |row| &row.name).is_some()),
                _ => false,
            }
        }
        _ => false,
    }
}

fn proved_member<'a>(
    rows: &'a [MetaElementData],
    segment: &AddressSegment,
) -> Option<&'a MetaElementData> {
    unique(rows.iter(), segment, |row| &row.name).filter(|row| row.identity_proved)
}

fn unique<'a, T: 'a>(
    rows: impl Iterator<Item = &'a T>,
    segment: &AddressSegment,
    name: impl Fn(&T) -> &str,
) -> Option<&'a T> {
    let expected = segment.name()?;
    let mut matching = rows.filter(|row| metadata_name_eq(name(row), expected));
    let first = matching.next()?;
    (name(first) == expected && matching.next().is_none()).then_some(first)
}
