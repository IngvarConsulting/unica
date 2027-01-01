//! Direct object reads reuse the collection facts of the admitted revision.
use super::*;
use crate::infrastructure::v13_read_projection::{
    localized_display_text, metadata_collection, observed_value,
};
use serde_json::{json, Value};
use unica_address::address::{NodeKind, QualifiedAddress};

// resource-limit: view.metadata-fields
// class: format
// unit: count
// scope: record
// value: 400
// resource: Число полей при раскрытии колонок.
// status: unproven
// origin: #2032
// problem: Длинный ответ при большом числе колонок.
// on-reach: Выше порога остаются адреса и счётчики колонок.
// issue: #2032
const FIELD_THRESHOLD: usize = 400;

const KINDS: &[NodeKind] = &[
    NodeKind::Attribute,
    NodeKind::Dimension,
    NodeKind::Resource,
    NodeKind::AddressingAttribute,
    NodeKind::TabularSection,
    NodeKind::StandardAttribute,
    NodeKind::Form,
    NodeKind::Template,
    NodeKind::Command,
];

pub(super) struct Overview {
    groups: Vec<(String, Vec<Value>, bool)>,
    limits: Vec<String>,
}

impl Overview {
    pub(super) fn attach(self, mut view: NodeViewData) -> NodeViewData {
        if let NodeViewData::Node(node) = &mut view {
            for (at, rows, settings) in self.groups {
                node.describe_branch(&at, rows, settings);
            }
        }
        view.with_additional_limits(self.limits)
    }
}

fn short_variant(v: &Value) -> Option<String> {
    let kind = v.get("kind")?.as_str()?;
    let path = || v.get("metadataPath")?.as_str().map(str::to_owned);
    Some(match kind {
        "string" | "binaryData" => {
            let len = v.get("length")?.as_u64()?;
            let mode = match v["allowedLength"].as_str()? {
                "fixed" => ",fixed",
                "variable" => "",
                _ => return None,
            };
            format!(
                "{}({}{mode})",
                if kind == "string" {
                    "String"
                } else {
                    "BinaryData"
                },
                if len == 0 {
                    "*".to_owned()
                } else {
                    len.to_string()
                }
            )
        }
        "number" => format!(
            "Number({},{}{})",
            v.get("digits")?.as_u64()?,
            v.get("fraction")?.as_u64()?,
            match v["sign"].as_str()? {
                "nonNegative" => ",+",
                "any" => "",
                _ => return None,
            }
        ),
        "date" => match v["fractions"].as_str()? {
            "date" => "Date",
            "time" => "Time",
            "dateTime" => "DateTime",
            _ => return None,
        }
        .into(),
        "boolean" => "Boolean".into(),
        "uuid" => "UUID".into(),
        "fixedStructure" => "FixedStructure".into(),
        "valueStorage" => "ValueStorage".into(),
        "reference" | "definedType" => path()?,
        "object" => format!("Object({})", path()?),
        "recordSet" => format!("RecordSet({})", path()?),
        "typeId" => format!("TypeId({})", v["typeId"].as_str()?),
        "referenceFamily" => format!(
            "{{{}}}{}",
            v["namespaceUri"].as_str()?,
            v["typeName"].as_str()?
        ),
        "characteristicTypes" => format!(
            "Characteristic.{}",
            path()?.strip_prefix("ChartOfCharacteristicTypes.")?
        ),
        _ => return None,
    })
}

fn short_type(t: &Value) -> Option<Value> {
    let mut types = t
        .get("variants")?
        .as_array()?
        .iter()
        .map(short_variant)
        .collect::<Option<Vec<_>>>()?;
    match types.len() {
        0 => None,
        1 => types.pop().map(Value::String),
        _ => Some(json!(types)),
    }
}

fn display(s: &str) -> String {
    localized_display_text(s).unwrap_or_else(|| s.to_string())
}

fn member(item: &Value, kind: NodeKind, at: &QualifiedAddress, limits: &mut Vec<String>) -> Value {
    let mut out = json!({"name":item["name"]});
    if kind == NodeKind::StandardAttribute {
        for prop in item["properties"].as_array().into_iter().flatten() {
            let key = match prop["name"].as_str() {
                Some("FillChecking") => "fillChecking",
                Some("FillFromFillingValue") => "fillFromFillingValue",
                Some("Synonym") => "synonym",
                Some("ToolTip") => "toolTip",
                _ => continue,
            };
            if let Some(v) = observed_value(&prop["value"]) {
                out[key] = if matches!(key, "synonym" | "toolTip") {
                    v.as_str().map(display).map(Value::String).unwrap_or(v)
                } else {
                    v
                };
            }
        }
        return out;
    }
    if matches!(kind, NodeKind::Form | NodeKind::Template) {
        return out;
    }
    if let Some(s) = item["synonym"]
        .as_str()
        .map(display)
        .filter(|s| !s.is_empty() && Some(s.as_str()) != item["name"].as_str())
    {
        out["synonym"] = json!(s);
    }
    if kind == NodeKind::Command {
        return out;
    }
    for k in [
        "comment",
        "required",
        "master",
        "mainFilter",
        "denyIncompleteValues",
        "addressingDimension",
    ] {
        if let Some(x) = item
            .get(k)
            .filter(|x| x.as_bool() == Some(true) || x.as_str().is_some_and(|s| !s.is_empty()))
        {
            out[k] = x.clone();
        }
    }
    if let Some(t) = item.get("type").filter(|v| !v.is_null()) {
        if let Some(v) = short_type(t) {
            out["type"] = v;
        } else {
            limits.push(format!("Подробный тип доступен по адресу {at}"));
        }
    }
    out
}

fn names(branch: &QualifiedAddress, items: &[Value]) -> Option<Vec<QualifiedAddress>> {
    let mut seen = std::collections::HashSet::new();
    items
        .iter()
        .map(|x| {
            let n = x["name"].as_str()?;
            if !seen.insert(n.to_lowercase()) {
                return None;
            }
            branch.member(n).ok()
        })
        .collect()
}

impl LogicalViewReadAuthority<'_> {
    #[must_use]
    pub fn with_object_overview(mut self, include: bool) -> Self {
        self.overview = include;
        self
    }
    pub(super) fn object_composition(
        &self,
        at: &QualifiedAddress,
        payload: &Value,
    ) -> Result<Option<Overview>, ViewError> {
        use NodeKind::*;
        let owner = &at.segments()[0];
        if !matches!(
            owner.kind().as_str(),
            "Catalog"
                | "Document"
                | "Task"
                | "BusinessProcess"
                | "Report"
                | "DataProcessor"
                | "ExternalReport"
                | "ExternalDataProcessor"
                | "ExchangePlan"
                | "ChartOfAccounts"
                | "ChartOfCharacteristicTypes"
                | "ChartOfCalculationTypes"
                | "InformationRegister"
                | "AccountingRegister"
                | "AccumulationRegister"
                | "CalculationRegister"
        ) {
            return Ok(None);
        }
        let rows = |k| {
            metadata_collection(payload, k)
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
        };
        let fields = [Attribute, Dimension, Resource, AddressingAttribute]
            .iter()
            .map(|k| rows(*k).len())
            .sum::<usize>()
            + rows(TabularSection)
                .iter()
                .filter_map(|x| x["attributes"].as_array())
                .map(Vec::len)
                .sum::<usize>();
        let mut overview = Overview {
            groups: vec![],
            limits: vec![],
        };
        let limits = &mut overview.limits;
        for &kind in KINDS {
            let items = rows(kind);
            if items.is_empty() {
                continue;
            }
            let addr = format!("{at}.{}", kind.as_str());
            let Ok(branch) = QualifiedAddress::parse(&addr) else {
                continue;
            };
            let Some(paths) = names(&branch, items) else {
                limits.push(format!("Не подтверждены имена элементов {addr}"));
                continue;
            };
            let mut summaries = Vec::new();
            let mut deferred_columns = false;
            for (item, path) in items.iter().zip(paths) {
                self.read_checkpoint()?;
                let mut row = member(item, kind, &path, limits);
                if kind == StandardAttribute && row.as_object().is_some_and(|o| o.len() == 1) {
                    continue;
                }
                if kind == TabularSection {
                    let col_at = format!("{path}.Attribute");
                    let cols = item["attributes"]
                        .as_array()
                        .filter(|_| item["incomplete"] != true);
                    if let Some(cols) = cols {
                        if let Some(paths) = QualifiedAddress::parse(&col_at)
                            .ok()
                            .and_then(|b| names(&b, cols))
                        {
                            if fields > FIELD_THRESHOLD && !cols.is_empty() {
                                row["columnsRef"] = json!({"at":col_at,"count":cols.len()});
                                if !deferred_columns {
                                    limits.push(format!("Более {FIELD_THRESHOLD} полей. Колонки свёрнуты в {addr}. Откройте ветвь и выберите часть."));
                                    deferred_columns = true;
                                }
                            } else {
                                row["columns"] = Value::Array(
                                    cols.iter()
                                        .zip(paths)
                                        .map(|(c, p)| member(c, Attribute, &p, limits))
                                        .collect(),
                                );
                            }
                        } else {
                            limits.push(format!("Не подтверждены имена колонок {col_at}"));
                        }
                    } else {
                        limits.push(format!("Не подтверждён состав {col_at}"));
                    }
                }
                if kind == Template {
                    let target = format!(
                        "{}.{}.Template.{}",
                        owner.kind().as_str(),
                        owner.name().unwrap_or_default(),
                        item["name"].as_str().unwrap_or_default()
                    );
                    let format = MetadataAddress::parse_logical(&target)
                        .ok()
                        .and_then(|child| {
                            if self.read.source_set_kind() == SourceSetKind::Extension
                                && !matches!(
                                    self.read.inherited_resource(&child, "Template.xml"),
                                    Ok(None)
                                )
                            {
                                return None;
                            }
                            match self.read.metadata_child_profile(&child).ok()? {
                                MetadataChildProfile::Template(t) => Some(t.descriptor_value()),
                                _ => None,
                            }
                        });
                    if let Some(f) = format {
                        row["type"] = json!(f);
                    } else {
                        limits.push(format!("Вид макета не подтверждён. Откройте {path}"));
                    }
                }
                summaries.push(row);
            }
            overview
                .groups
                .push((addr, summaries, kind == StandardAttribute));
        }
        Ok(Some(overview))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn composition_keeps_observed_false_and_dont_check() {
        let at = QualifiedAddress::parse("main:Catalog.Items.StandardAttribute.Owner").unwrap();
        let row = member(
            &json!({"name":"Owner","properties":[{"name":"FillChecking","value":{"kind":"text","value":"DontCheck"}},{"name":"FillFromFillingValue","value":{"kind":"boolean","value":false}}]}),
            NodeKind::StandardAttribute,
            &at,
            &mut vec![],
        );
        assert_eq!(
            row,
            json!({"name":"Owner","fillChecking":"DontCheck","fillFromFillingValue":false})
        );
    }
    #[test]
    fn composition_preserves_union_and_qualifiers() {
        let t = json!({"variants":[{"kind":"reference","metadataPath":"Catalog.Items"},{"kind":"string","length":30,"allowedLength":"fixed"},{"kind":"number","digits":15,"fraction":2,"sign":"nonNegative"}]});
        assert_eq!(
            short_type(&t),
            Some(json!([
                "Catalog.Items",
                "String(30,fixed)",
                "Number(15,2,+)"
            ]))
        );
    }
}
