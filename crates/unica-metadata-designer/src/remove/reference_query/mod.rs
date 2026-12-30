//! Read-side matching of references to a metadata object.
mod common_attribute;
mod descriptor;
mod index;
mod style_reference;
mod xdto;
pub use index::ReferenceIndex;

use super::{scalar_text, MetaRemoveReference, MetaRemoveSearch};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub(crate) const DESCRIPTOR_KINDS: &[&str] = &[
    "CommonAttribute",
    "CommonCommand",
    "CommonPicture",
    "FunctionalOption",
    "FunctionalOptionsParameter",
    "Style",
    "StyleItem",
    "PaletteColor",
];
use unica_source_designer::layout::MetadataLayout;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReferenceSearchArea {
    Properties,
    Forms,
    Templates,
    Help,
    Aggregates,
    AdditionalIndexes,
    Modules,
    RouteMaps,
}

impl ReferenceSearchArea {
    pub fn of_source(relative: &Path) -> Self {
        if relative
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("bsl"))
        {
            return Self::Modules;
        }
        match relative.file_name().and_then(|name| name.to_str()) {
            Some("Form.xml") if super::meta_remove_is_form(relative) => Self::Forms,
            Some("Template.xml") if relative.ends_with("Ext/Template.xml") => Self::Templates,
            Some("Help.xml") if relative.ends_with("Ext/Help.xml") => Self::Help,
            Some("Aggregates.xml") if relative.ends_with("Ext/Aggregates.xml") => Self::Aggregates,
            Some("AdditionalIndexes.xml") if relative.ends_with("Ext/AdditionalIndexes.xml") => {
                Self::AdditionalIndexes
            }
            Some("Flowchart.xml") if relative.ends_with("Ext/Flowchart.xml") => Self::RouteMaps,
            _ => Self::Properties,
        }
    }
}

fn qualified_patterns(layout: &MetadataLayout, name: &str) -> Vec<String> {
    let kind = layout.tag;
    let mut patterns = super::meta_remove_search_patterns(kind, name, layout.directory);
    let spellings =
        unica_address::source_target::metadata_address_kind_spellings(kind).unwrap_or_default();
    patterns.extend(
        spellings
            .iter()
            .map(|spelling| format!("{spelling}.{name}")),
    );
    for derived in super::meta_remove_derived_type_names(kind) {
        patterns.extend(
            super::meta_remove_ru_derived_type_names(
                kind,
                &derived,
                spellings.get(1..).unwrap_or_default(),
            )
            .into_iter()
            .map(|spelling| format!("{spelling}.{name}")),
        );
    }
    patterns
}

pub(crate) fn module_references(
    source: &str,
    relative: &Path,
    text: &str,
    code: &super::MetaRemoveSearch,
    functional_option: Option<&str>,
) -> Vec<MetaRemoveReference> {
    let parsed = unica_bsl_parser::parse(text);
    let (text, starts) = prepare_bsl_references(text, &parsed);
    let line_for = |offset| starts.partition_point(|start| *start <= offset) - 1;
    let mut found = super::meta_remove_references(source, relative, &text, code);
    if let Some(name) = functional_option {
        let (owner, _) = super::meta_remove_referrer(relative);
        let owner = unica_source_designer::module_layout::platform_xml_module_identity(relative)
            .ok()
            .and_then(|identity| {
                unica_source_designer::module_layout::logical_module_from_metadata(
                    identity.address.as_str(),
                )
            })
            .unwrap_or(owner);
        for call in parsed.calls() {
            let [getter] = call.path.as_slice() else {
                continue;
            };
            if FUNCTIONAL_OPTION_GETTERS
                .iter()
                .any(|known| unica_metadata::metadata_name_eq(known, getter))
                && call
                    .first_string_argument
                    .as_deref()
                    .is_some_and(|argument| unica_metadata::metadata_name_eq(argument, name))
            {
                let row = MetaRemoveReference::Code {
                    at: format!("{source}:{owner}"),
                    line: line_for(call.range.start) + 1,
                };
                if !found.contains(&row) {
                    found.push(row);
                }
            }
        }
    }
    found
}

fn prepare_bsl_references(
    text: &str,
    parsed: &unica_bsl_parser::ParsedModule<'_>,
) -> (String, Vec<usize>) {
    let mut lines = text
        .split_inclusive('\n')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut starts = Vec::with_capacity(lines.len());
    let mut offset = 0;
    for line in &lines {
        starts.push(offset);
        offset += line.len();
    }
    let line_for = |offset| starts.partition_point(|start| *start <= offset) - 1;
    for comment in parsed.comment_ranges() {
        let index = line_for(comment.start);
        lines[index].truncate(comment.start - starts[index]);
    }
    for (offset, content) in parsed.string_literal_concatenations() {
        let line = &mut lines[line_for(offset)];
        line.truncate(line.trim_end_matches(['\r', '\n']).len());
        line.push(' ');
        line.push_str(&content);
    }
    let normalized = lines
        .iter()
        .map(|line| line.trim_end_matches(['\r', '\n']))
        .collect::<Vec<_>>()
        .join("\n");
    (normalized, starts)
}

fn joined_bsl_literals(text: &str) -> Vec<(usize, String)> {
    unica_bsl_parser::parse(text).string_literal_concatenations()
}

pub struct ReferenceQuery {
    metadata: MetaRemoveSearch,
    code: MetaRemoveSearch,
    qualified: String,
    kind: unica_address::address::NodeKind,
    descriptor_uuid: Option<String>,
    xdto: Option<(String, String)>,
    functional_option: Option<String>,
    common_attribute: Option<common_attribute::CommonAttributeScope>,
    descriptor_references: Option<descriptor::OwnedRemovalReferences>,
    own_declaration_files: BTreeMap<PathBuf, DeclarationEvidence>,
}

struct DeclarationEvidence {
    image: [u8; 32],
    ids: BTreeSet<uuid::Uuid>,
}

impl DeclarationEvidence {
    fn new(bytes: &[u8]) -> Self {
        Self {
            image: Sha256::digest(bytes).into(),
            ids: BTreeSet::new(),
        }
    }
}

impl ReferenceQuery {
    /// Removal also needs the UUID of a package or a subsystem even though
    /// neither kind can use the qualified-name index to narrow its inputs.
    pub(crate) fn for_unreferenced_removal(
        layout: &MetadataLayout,
        name: &str,
        descriptor: &[u8],
    ) -> Result<Self, String> {
        let mut no_form = |_: &str| Err("unexpected child form in a root descriptor".to_string());
        let mut query = Self::new(layout, name, descriptor, &mut no_form)?;
        if query.descriptor_references.is_none() {
            query.descriptor_references = Some(descriptor::OwnedRemovalReferences::read(
                layout.tag,
                name,
                descriptor,
                &mut no_form,
            )?);
        }
        Ok(query)
    }

    pub fn new(
        layout: &MetadataLayout,
        name: &str,
        descriptor: &[u8],
        mut read_form: impl FnMut(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        let kind = unica_address::address::NodeKind::parse(layout.tag)
            .map_err(|error| error.to_string())?;
        let (mut metadata, code) =
            super::meta_remove_searches(layout.tag, name, layout.directory, descriptor)?;
        if unica_metadata::applicability::tracks_removal_reference_ids(kind) {
            metadata.owned_references =
                super::OwnedRemovalReferences::read(layout.tag, name, descriptor, &mut read_form)?;
        }
        let qualified = format!("{}.{name}", layout.tag);
        let descriptor_uuid = if crate::configuration_references::removal_slots(kind).is_empty() {
            None
        } else {
            let relative = Path::new(layout.directory).join(name).with_extension("xml");
            let owner = unica_source_designer::owner::prove_already_read_metadata_owner(
                &relative, descriptor,
            )
            .map_err(|error| error.message)?;
            Some(
                owner
                    .artifact_uuid()
                    .filter(|id| uuid::Uuid::parse_str(id).is_ok_and(|uuid| !uuid.is_nil()))
                    .ok_or_else(|| format!("{qualified} has no valid descriptor UUID"))?
                    .to_owned(),
            )
        };
        let xdto = (layout.tag == "XDTOPackage")
            .then(|| {
                xdto::package_namespace(descriptor, name)
                    .map(|namespace| (name.to_owned(), namespace))
            })
            .transpose()?;
        let common_attribute = (layout.tag == "CommonAttribute")
            .then(|| common_attribute::CommonAttributeScope::read(name, descriptor))
            .transpose()?;
        let descriptor_references = DESCRIPTOR_KINDS
            .contains(&layout.tag)
            .then(|| {
                descriptor::OwnedRemovalReferences::read(
                    layout.tag,
                    name,
                    descriptor,
                    &mut read_form,
                )
            })
            .transpose()?;
        Ok(Self {
            descriptor_references,
            functional_option: (layout.tag == "FunctionalOption").then(|| name.to_owned()),
            common_attribute,
            xdto,
            metadata,
            code,
            qualified,
            kind,
            descriptor_uuid,
            own_declaration_files: BTreeMap::new(),
        })
    }

    pub fn for_search(
        layout: &MetadataLayout,
        name: &str,
        descriptor: &[u8],
        mut read_form: impl FnMut(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        let payload = Path::new(layout.directory).join(name);
        let declaring_path = |form: Option<&str>| match form {
            Some(form) => payload.join("Forms").join(form).with_extension("xml"),
            None => payload.with_extension("xml"),
        };
        let mut files = BTreeMap::new();
        let mut query = Self::new(layout, name, descriptor, |form| {
            let bytes = read_form(form)?;
            let evidence = DeclarationEvidence::new(&bytes);
            let image = evidence.image;
            let stored = files.entry(declaring_path(Some(form))).or_insert(evidence);
            if stored.image != image {
                return Err(format!(
                    "the descriptor of {}.{name}.Form.{form} changed during reference search",
                    layout.tag
                ));
            }
            Ok(bytes)
        })?;
        if !query.metadata.owned_references.is_empty() {
            files.insert(declaring_path(None), DeclarationEvidence::new(descriptor));
            for (form, id) in query.metadata.owned_references.declarations() {
                files
                    .get_mut(&declaring_path(form))
                    .expect("the owned declaration's descriptor was read")
                    .ids
                    .insert(id);
            }
            query.own_declaration_files = files;
        }
        Ok(query)
    }

    fn configuration_slots(&self, text: &str) -> Result<Vec<&'static str>, String> {
        use crate::configuration_references::{blocking_removal_slots, removal_slots};
        use unica_metadata::descriptor_operations::{
            DescriptorPropertyKind, CONFIGURATION_REFERENCES, CONFIGURATION_REFERENCE_LISTS,
        };
        let dedicated = removal_slots(self.kind);
        let properties = CONFIGURATION_REFERENCE_LISTS
            .iter()
            .chain(CONFIGURATION_REFERENCES)
            .copied()
            .filter(|property| {
                property.reference_kinds().contains(&self.kind)
                    && !dedicated.contains(&property.names()[0])
            })
            .collect::<Vec<_>>();
        if self.descriptor_uuid.is_none()
            && properties.is_empty()
            && self.metadata.owned_references.is_empty()
        {
            return Ok(Vec::new());
        }
        let (_, document) = unica_xml_format::read::parse_metadata_image(text.as_bytes())?;
        let configuration = crate::configuration_reference_lists::properties(&document)?;
        let mut slots = Vec::new();
        if let Some(uuid) = &self.descriptor_uuid {
            slots.extend(blocking_removal_slots(
                configuration,
                self.kind,
                &self.qualified,
                uuid,
            )?);
        }
        for (form, uuid) in self.metadata.owned_references.forms() {
            slots.extend(blocking_removal_slots(
                configuration,
                unica_address::address::NodeKind::CommonForm,
                form,
                &uuid.to_string(),
            )?);
        }
        let names_target =
            |reference: &String| reference.to_lowercase() == self.qualified.to_lowercase();
        for property in properties {
            let refers = if property.kind() == DescriptorPropertyKind::Reference {
                crate::configuration_references::read(configuration, property)
                    .map_err(|error| format!("{}: {error:?}", property.names()[0]))?
                    .as_ref()
                    .is_some_and(names_target)
            } else {
                crate::configuration_reference_lists::read(configuration, property)
                    .map_err(|error| format!("{}: {error:?}", property.names()[0]))?
                    .iter()
                    .flatten()
                    .any(names_target)
            };
            if refers {
                slots.push(property.names()[0]);
            }
        }
        Ok(slots)
    }

    pub fn index_ids(&self) -> Option<Vec<uuid::Uuid>> {
        if self
            .common_attribute
            .as_ref()
            .is_some_and(common_attribute::CommonAttributeScope::has_fields)
        {
            return None;
        }
        Some(
            self.descriptor_references
                .iter()
                .flat_map(|owned| owned.ids())
                .collect(),
        )
    }

    pub fn package_references(
        &self,
        source: &str,
        relative: &Path,
        bytes: &[u8],
    ) -> Result<Option<Vec<MetaRemoveReference>>, String> {
        let Some((selected, namespace)) = &self.xdto else {
            return Ok(None);
        };
        xdto::Input::classify(relative, selected)?
            .map(|input| input.references(relative, bytes, namespace, source))
            .transpose()?
            .map(|found| {
                found
                    .into_iter()
                    .map(|entry| {
                        let (at, property) = entry
                            .strip_prefix('`')
                            .and_then(|value| value.split_once("` → "))
                            .ok_or("invalid XDTO reference address")?;
                        Ok(MetaRemoveReference::Metadata {
                            at: at.to_owned(),
                            property: property.to_owned(),
                        })
                    })
                    .collect()
            })
            .transpose()
    }

    pub fn references(
        &self,
        source: &str,
        relative: &Path,
        text: &str,
        read: impl FnMut(&Path) -> Result<Vec<u8>, String>,
    ) -> Result<Vec<MetaRemoveReference>, String> {
        self.references_in_file(source, relative, text, None, read)
    }

    pub fn search_references(
        &self,
        source: &str,
        relative: &Path,
        text: &str,
        read: impl FnMut(&Path) -> Result<Vec<u8>, String>,
    ) -> Result<Vec<MetaRemoveReference>, String> {
        // A live read can see an edit between proving the owner and scanning
        // the file. The previous proof only applies to the same image.
        let own_declarations = self
            .own_declaration_files
            .get(relative)
            .filter(|file| file.image == <[u8; 32]>::from(Sha256::digest(text.as_bytes())))
            .map(|file| &file.ids);
        self.references_in_file(
            source,
            relative,
            text.trim_start_matches('\u{feff}'),
            own_declarations,
            read,
        )
    }

    fn references_in_file(
        &self,
        source: &str,
        relative: &Path,
        text: &str,
        own_declarations: Option<&BTreeSet<uuid::Uuid>>,
        mut read: impl FnMut(&Path) -> Result<Vec<u8>, String>,
    ) -> Result<Vec<MetaRemoveReference>, String> {
        if ReferenceSearchArea::of_source(relative) == ReferenceSearchArea::Modules {
            return Ok(module_references(
                source,
                relative,
                text,
                &self.code,
                self.functional_option.as_deref(),
            ));
        }
        if relative == Path::new("Configuration.xml") {
            let at = format!("{source}:Configuration");
            return Ok(self
                .configuration_slots(text)?
                .into_iter()
                .map(|property| MetaRemoveReference::Metadata {
                    at: at.clone(),
                    property: property.to_owned(),
                })
                .collect());
        }
        let mut found =
            super::meta_references(source, relative, text, &self.metadata, own_declarations);
        self.extend_structural_references(source, relative, text, &mut read, &mut found)?;
        if let Some((rules, property)) = super::meta_remove_composition(relative) {
            let (_, count) = super::remove_composition_entries(
                text,
                rules,
                &self.qualified,
                &self.metadata.owned_references,
            )?;
            let descriptor_entry = self
                .descriptor_references
                .as_ref()
                .is_some_and(|proof| has_descriptor_entry(text, rules, &self.qualified, proof));
            if count != 0 || descriptor_entry {
                let (owner, _) = super::meta_remove_referrer(relative);
                let reference = MetaRemoveReference::Metadata {
                    at: format!("{source}:{owner}"),
                    property: property.to_owned(),
                };
                if !found.contains(&reference) {
                    found.push(reference);
                }
            }
        }
        Ok(found)
    }

    /// Read the original image. An unreadable XML file, duplicated UUID or
    /// uncertain dependency is not evidence that a root is unused.
    pub(crate) fn removal_references(
        &self,
        source: &str,
        relative: &Path,
        bytes: &[u8],
        read: impl FnMut(&Path) -> Result<Vec<u8>, String>,
    ) -> Result<Vec<MetaRemoveReference>, String> {
        if let Some(rows) = self.package_references(source, relative, bytes)? {
            if relative
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("bin"))
                || !rows.is_empty()
            {
                return Ok(rows);
            }
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|e| e.to_string())?
            .trim_start_matches('\u{feff}');
        if ReferenceSearchArea::of_source(relative) == ReferenceSearchArea::Modules {
            if self.functional_option.is_some() && functional_option_calls(text).is_none() {
                return Err("cannot verify a functional option getter in the module".into());
            }
            return self.references(source, relative, text, read);
        }
        let doc = roxmltree::Document::parse(text).map_err(|e| e.to_string())?;
        let proof = self
            .descriptor_references
            .as_ref()
            .ok_or("missing descriptor identity")?;
        if doc
            .descendants()
            .filter_map(descriptor::OwnedRemovalReferences::declared_id)
            .any(|id| proof.ids().any(|owned| owned == id))
        {
            return Err(format!(
                "a UUID of {} is also declared by another object",
                self.qualified
            ));
        }
        let mut found = self.references(source, relative, text, read)?;
        if relative == Path::new("Configuration.xml") {
            found.extend(super::meta_remove_references(
                source,
                relative,
                text,
                &self.metadata,
            ));
            self.extend_structural_references(
                source,
                relative,
                text,
                |_| Err("unexpected form in Configuration".to_string()),
                &mut found,
            )?;
        }
        if super::subsystem_parent_descriptors(relative).is_some()
            && has_descriptor_entry(text, super::SUBSYSTEM_CONTENT, &self.qualified, proof)
        {
            let (owner, _) = super::meta_remove_referrer(relative);
            found.push(MetaRemoveReference::Metadata {
                at: format!("{source}:{owner}"),
                property: "Content".into(),
            });
        }
        Ok(found)
    }

    pub(crate) fn extend_structural_references(
        &self,
        source: &str,
        relative: &Path,
        text: &str,
        mut read: impl FnMut(&Path) -> Result<Vec<u8>, String>,
        found: &mut Vec<MetaRemoveReference>,
    ) -> Result<(), String> {
        if let Some((scope, form)) = self
            .common_attribute
            .as_ref()
            .filter(|_| super::meta_remove_is_form(relative))
            .and_then(|scope| {
                roxmltree::Document::parse(text)
                    .ok()
                    .map(|form| (scope, form))
            })
        {
            use common_attribute::FieldReference;
            let (owner, _) = super::meta_remove_referrer(relative);
            let at = format!("{source}:{owner}");
            let mut fields = Vec::new();
            scope.form_field_references(&form, &mut fields);
            for field in fields {
                let property = match field {
                    FieldReference::Unresolved(message) => message,
                    FieldReference::Resolved {
                        property,
                        owner,
                        via,
                    } => {
                        if !scope.applies_to(&owner, &via, &mut read)? {
                            continue;
                        }
                        property
                    }
                };
                let row = MetaRemoveReference::Metadata {
                    at: at.clone(),
                    property,
                };
                if !found.contains(&row) {
                    found.push(row);
                }
            }
        }
        if let Some(proof) = &self.descriptor_references {
            if let Ok(xml) = roxmltree::Document::parse(text) {
                let (owner, descriptor) = super::meta_remove_referrer(relative);
                for node in xml.descendants().filter(|node| proof.blocks(*node)) {
                    let row = MetaRemoveReference::Metadata {
                        at: super::nested_referrer(source, &owner, node),
                        property: if descriptor {
                            super::descriptor_property(node)
                        } else {
                            super::file_stem_string(relative)
                        },
                    };
                    if !found.contains(&row) {
                        found.push(row);
                    }
                }
            }
        }
        Ok(())
    }
}

const FUNCTIONAL_OPTION_GETTERS: &[&str] = &[
    "GetFunctionalOption",
    "ПолучитьФункциональнуюОпцию",
    "GetInterfaceFunctionalOption",
    "ПолучитьФункциональнуюОпциюИнтерфейса",
];

// A computed argument or an unreadable call cannot prove that the option
// is unused. Keep this input in the index's uncertain set for exact checking.
fn functional_option_calls(text: &str) -> Option<Vec<String>> {
    static NAMES: std::sync::LazyLock<super::MetaRemovePatterns> = std::sync::LazyLock::new(|| {
        super::MetaRemovePatterns::for_bsl(
            &FUNCTIONAL_OPTION_GETTERS
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>(),
        )
    });
    if !NAMES.mentioned_in(text) {
        return Some(Vec::new());
    }
    let parsed = unica_bsl_parser::parse(text);
    if !parsed.errors().is_empty() {
        return None;
    }
    parsed
        .calls()
        .into_iter()
        .filter_map(|call| {
            let [getter] = call.path.as_slice() else {
                return None;
            };
            FUNCTIONAL_OPTION_GETTERS
                .iter()
                .any(|known| unica_metadata::metadata_name_eq(known, getter))
                .then_some(call.first_string_argument)
        })
        .collect()
}

fn has_descriptor_entry(
    text: &str,
    rules: &[super::CompositionRule],
    target: &str,
    proof: &descriptor::OwnedRemovalReferences,
) -> bool {
    use super::CompositionKey;
    use std::borrow::Cow;
    let Ok(document) = roxmltree::Document::parse(text) else {
        return false;
    };
    let prefix = format!("{target}.");
    document
        .descendants()
        .filter(roxmltree::Node::is_element)
        .any(|node| {
            rules.iter().any(|rule| {
                node.tag_name().name() == rule.entry
                    && rule.parent.is_none_or(|parent| {
                        node.parent_element()
                            .is_some_and(|element| element.tag_name().name() == parent)
                    })
                    && match rule.key {
                        CompositionKey::CommonAttributeObject
                        | CompositionKey::FormStandardCommand => {
                            return super::exact_object_setting(node, rule.key, target);
                        }
                        CompositionKey::Text => scalar_text(node),
                        CompositionKey::Attribute(name) => node.attribute(name).map(Cow::Borrowed),
                        CompositionKey::Child(name) => node
                            .children()
                            .find(|child| child.is_element() && child.tag_name().name() == name)
                            .and_then(scalar_text),
                    }
                    .is_some_and(|key| {
                        let name = key.trim();
                        proof.lists(node, &key, name == target || name.starts_with(&prefix))
                    })
            })
        })
}

#[cfg(test)]
mod reference_search_area_tests {
    use super::{Path, ReferenceSearchArea};

    #[test]
    fn separates_source_areas_even_when_they_share_a_form_owner() {
        use ReferenceSearchArea::*;
        for (path, expected) in [
            ("Documents/First.xml", Properties),
            ("Documents/First/Forms/List.xml", Properties),
            ("Documents/First/Forms/List/Ext/Form.xml", Forms),
            ("Documents/First/Forms/List/Ext/Form/Module.bsl", Modules),
            ("Reports/First/Templates/Main/Ext/Template.xml", Templates),
            ("Catalogs/First/Ext/Help.xml", Help),
            ("AccumulationRegisters/First/Ext/Aggregates.xml", Aggregates),
            (
                "InformationRegisters/First/Ext/AdditionalIndexes.xml",
                AdditionalIndexes,
            ),
            ("BusinessProcesses/First/Ext/Flowchart.xml", RouteMaps),
        ] {
            assert_eq!(
                ReferenceSearchArea::of_source(Path::new(path)),
                expected,
                "{path}"
            );
        }
    }
}

#[cfg(test)]
#[test]
fn reference_search_rejects_different_images_of_the_same_registered_form() {
    let layout = unica_source_designer::layout::metadata_kind("FilterCriterion").unwrap();
    let descriptor = br#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20">
        <FilterCriterion uuid="28f62fb2-ce0f-5515-95e3-152363df0320">
            <Properties><Name>Owner</Name></Properties>
            <ChildObjects><Form>Main</Form><Form>Main</Form></ChildObjects>
        </FilterCriterion>
    </MetaDataObject>"#;
    let mut ids = [
        "cc9559ee-1360-4f6b-a686-1d201c249372",
        "6bff169a-659e-5f71-9cd3-fb4dfea68f90",
    ]
    .into_iter();
    let result = ReferenceQuery::for_search(layout, "Owner", descriptor, |form| {
        assert_eq!(form, "Main");
        let id = ids.next().expect("each registration is read once");
        Ok(format!(
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20">
            <Form uuid="{id}"><Properties><Name>Main</Name></Properties></Form>
        </MetaDataObject>"#
        )
        .into_bytes())
    });
    assert!(ids.next().is_none());
    assert_eq!(
        result.err().as_deref(),
        Some("the descriptor of FilterCriterion.Owner.Form.Main changed during reference search")
    );
}

#[cfg(test)]
#[test]
fn prepared_bsl_keeps_joined_query_references_and_discards_comments() {
    let text = r#"Function ReadOrders()
    Return "SELECT * FROM Document." + "Order";
    // Document.Other
EndFunction"#;
    let (prepared, _) = prepare_bsl_references(text, &unica_bsl_parser::parse(text));
    assert!(prepared.lines().nth(1).unwrap().contains("Document.Order"));
    assert!(!prepared.contains("Document.Other"));
}
