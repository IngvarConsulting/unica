//! Validated observations of managed-form behavior in the direct XML.
use roxmltree::Node;
use unica_forms::facts::{FormRuntimeProperties, FormRuntimePropertyValue};
use unica_forms::root_properties::{RootScope, RootValue, ROOT_PROPERTIES, RUNTIME_PROPERTY_NAMES};
use unica_xml_format::read::direct_text;

use super::{FORM_LOGFORM_NS as FORM, FORM_V8_NS};

const CONFIG_TYPES: &str = "http://v8.1c.ru/8.1/data/enterprise/current-config";
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

pub(super) fn read(root: Node<'_, '_>) -> FormRuntimeProperties {
    let mut facts = FormRuntimeProperties::default();
    let mut main_type = None;
    for property in ROOT_PROPERTIES
        .iter()
        .filter(|property| RUNTIME_PROPERTY_NAMES.contains(&property.name))
    {
        let name = property.name;
        let text = match one(root, name).and_then(|node| node.map(scalar).transpose()) {
            Ok(Some(value)) if !trim_xml_space(&value).is_empty() => value,
            Ok(_) => continue,
            Err(()) => {
                facts.limits.push(format!(
                    "{name} is unreadable: expected one direct text property in the form namespace"
                ));
                continue;
            }
        };

        if property.scope != RootScope::Any {
            let main_type = main_type.get_or_insert_with(|| form_main_type(root));
            let problem = match main_type {
                Ok(main_type) if property.scope.admits(main_type.as_deref()) => None,
                Ok(_) => Some(format!("property applies to {}", property.scope.describe())),
                Err(()) => Some("main attribute type could not be confirmed".to_string()),
            };
            if let Some(problem) = problem {
                facts
                    .limits
                    .push(format!("{name} is unreadable: {problem}"));
                continue;
            }
        }

        let text = trim_xml_space(&text);
        let value = match (property.value, name, text) {
            (RootValue::Flag, _, _) => boolean(text).map(FormRuntimePropertyValue::Boolean),
            // Donor Form.xml exports use this spelling. The write profile stays separate.
            (RootValue::Choice(_), "WindowOpeningMode", "DontBlock") => {
                Some(FormRuntimePropertyValue::Choice("DontBlock"))
            }
            (RootValue::Choice(choices), _, _) => choices
                .iter()
                .copied()
                .find(|choice| *choice == text)
                .map(FormRuntimePropertyValue::Choice),
            _ => None,
        };
        if let Some(value) = value {
            facts.values.insert(name, value);
        } else {
            facts
                .limits
                .push(format!("{name} is unreadable: invalid form property value"));
        }
    }
    facts
}

fn one<'a, 'i>(parent: Node<'a, 'i>, name: &str) -> Result<Option<Node<'a, 'i>>, ()> {
    let mut matches = parent
        .children()
        .filter(|child| child.is_element() && child.tag_name().name() == name);
    let first = matches.next();
    match first {
        None => Ok(None),
        Some(node) if node.has_tag_name((FORM, name)) && matches.next().is_none() => Ok(first),
        Some(_) => Err(()),
    }
}

fn scalar(node: Node<'_, '_>) -> Result<String, ()> {
    if node.attributes().len() != 0 || node.children().any(|child| child.is_element()) {
        return Err(());
    }
    Ok(direct_text(node))
}

fn trim_xml_space(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\n', '\r'])
}

fn boolean(text: &str) -> Option<bool> {
    match text {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

fn form_main_type(root: Node<'_, '_>) -> Result<Option<String>, ()> {
    let local = main_attribute_type(root)?;
    if local.is_some() {
        return Ok(local);
    }
    match one(root, "BaseForm")? {
        Some(base) => {
            require_container(base)?;
            main_attribute_type(base)?.map(Some).ok_or(())
        }
        None => Ok(None),
    }
}

fn require_container(node: Node<'_, '_>) -> Result<(), ()> {
    if node
        .attribute((XSI, "nil"))
        .is_some_and(|value| boolean(trim_xml_space(value)) != Some(false))
        || !trim_xml_space(&direct_text(node)).is_empty()
    {
        return Err(());
    }
    Ok(())
}

fn main_attribute_type(root: Node<'_, '_>) -> Result<Option<String>, ()> {
    let Some(attributes) = one(root, "Attributes")? else {
        return Ok(None);
    };
    require_container(attributes)?;
    let mut main = None;
    for attribute in attributes
        .children()
        .filter(|child| child.is_element() && child.tag_name().name() == "Attribute")
    {
        if !attribute.has_tag_name((FORM, "Attribute")) {
            return Err(());
        }
        let Some(flag) = one(attribute, "MainAttribute")? else {
            continue;
        };
        if boolean(trim_xml_space(&scalar(flag)?)).ok_or(())? && main.replace(attribute).is_some() {
            return Err(());
        }
    }
    let Some(main) = main else {
        return Ok(None);
    };
    require_container(main)?;
    let types = one(main, "Type")?.ok_or(())?;
    require_container(types)?;
    let mut values = types.children().filter(|child| child.is_element());
    let value = values.next().ok_or(())?;
    if !value.has_tag_name((FORM_V8_NS, "Type")) || values.next().is_some() {
        return Err(());
    }

    let raw = scalar(value)?;
    let raw = trim_xml_space(&raw);
    let (prefix, name) = raw
        .split_once(':')
        .map_or((None, raw), |(prefix, name)| (Some(prefix), name));
    if value.lookup_namespace_uri(prefix) != Some(CONFIG_TYPES)
        || !unica_xml_format::names::xml_ncname_is_valid(name)
        || name.ends_with('.')
    {
        return Err(());
    }
    Ok(Some(name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, to_value};

    fn read_properties(body: &str) -> serde_json::Value {
        let xml = format!(
            r#"<Form xmlns="{FORM}" xmlns:v8="{FORM_V8_NS}" xmlns:types="{CONFIG_TYPES}" xmlns:foreign="urn:foreign" xmlns:xsi="{XSI}">{body}</Form>"#
        );
        to_value(read(
            roxmltree::Document::parse(&xml).unwrap().root_element(),
        ))
        .unwrap()
    }

    #[test]
    fn runtime_property_values_use_observed_scalar_types() {
        let facts = read_properties(
            r#"<WindowOpeningMode>Lock<!-- real -->OwnerWindow</WindowOpeningMode>
               <AutoSaveDataInSettings>Use</AutoSaveDataInSettings>
               <AutoTitle>0</AutoTitle>
               <AutoTime>CurrentOrLast</AutoTime>
               <UsePostingMode>Auto</UsePostingMode>
               <RepostOnWrite>1</RepostOnWrite>
               <Attributes><Attribute name="Object" id="1">
                 <Type><v8:Type>types:DocumentObject.Order</v8:Type></Type>
                 <MainAttribute>1</MainAttribute>
               </Attribute></Attributes>"#,
        );
        assert_eq!(
            facts,
            json!({
                "values": {
                    "WindowOpeningMode": "LockOwnerWindow",
                    "AutoSaveDataInSettings": "Use",
                    "AutoTitle": false,
                    "AutoTime": "CurrentOrLast",
                    "UsePostingMode": "Auto",
                    "RepostOnWrite": true,
                },
                "limits": [],
            }),
        );
        assert_eq!(
            read_properties("<WindowOpeningMode>DontBlock</WindowOpeningMode>"),
            json!({"values":{"WindowOpeningMode":"DontBlock"},"limits":[]}),
        );
        let catalog = read_properties(
            r#"<UseForFoldersAndItems>Items</UseForFoldersAndItems>
               <Attributes><Attribute name="Object" id="1">
                 <Type><v8:Type>types:CatalogObject.Goods</v8:Type></Type>
                 <MainAttribute>true</MainAttribute>
               </Attribute></Attributes>"#,
        );
        assert_eq!(
            catalog,
            json!({"values":{"UseForFoldersAndItems":"Items"},"limits":[]}),
        );
    }

    #[test]
    fn bad_runtime_properties_do_not_hide_neighboring_facts() {
        let facts = read_properties(
            r#"<WindowOpeningMode>LockOwnerWindow</WindowOpeningMode>
               <WindowOpeningMode>Independent</WindowOpeningMode>
               <AutoSaveDataInSettings/>
               <AutoTitle>&#160;false&#160;</AutoTitle>
               <UseForFoldersAndItems>Items</UseForFoldersAndItems>
               <AutoTime>bogus</AutoTime>
               <foreign:UsePostingMode>Auto</foreign:UsePostingMode>
               <RepostOnWrite>false</RepostOnWrite>
               <Attributes><Attribute name="Object" id="1">
                 <Type><v8:Type>types:DocumentObject.Order</v8:Type></Type>
                 <MainAttribute>true</MainAttribute>
               </Attribute></Attributes>"#,
        );
        assert_eq!(facts["values"], json!({"RepostOnWrite":false}));
        let limits = facts["limits"].as_array().unwrap();
        assert_eq!(limits.len(), 5);
        for name in [
            "WindowOpeningMode",
            "AutoTitle",
            "UseForFoldersAndItems",
            "AutoTime",
            "UsePostingMode",
        ] {
            assert!(
                limits
                    .iter()
                    .any(|limit| limit.as_str().unwrap().starts_with(name)),
                "missing limit for {name}: {limits:?}"
            );
        }
    }

    #[test]
    fn strict_runtime_evidence_keeps_legacy_form_info_shape() {
        use unica_metadata::support_state::{ObjectSupportData, ObjectSupportState};

        let xml =
            format!(r#"<Form xmlns="{FORM}" version="2.20"><AutoTitle>invalid</AutoTitle></Form>"#);
        let data = crate::codec::parse_form_info_xml(
            &xml,
            "Example".to_owned(),
            String::new(),
            ObjectSupportData {
                state: ObjectSupportState::NotSupported,
                direct_edit_safe: Some(true),
            },
            None,
        )
        .unwrap();
        let observed = to_value(&data.runtime_properties).unwrap();
        assert_eq!(observed["values"], json!({}));
        assert_eq!(observed["limits"].as_array().unwrap().len(), 1);
        let legacy = to_value(data).unwrap();
        assert!(legacy.get("runtimeProperties").is_none());
        assert_eq!(
            legacy["properties"],
            json!([{"name":"AutoTitle","value":"invalid"}])
        );
    }

    #[test]
    fn scope_uses_only_the_unique_observed_main_attribute() {
        let document_main = r#"<Attribute name="Order" id="1">
            <Type><v8:Type>types:DocumentObject.Order</v8:Type></Type>
            <MainAttribute>true</MainAttribute>
        </Attribute>"#;
        let catalog_main = r#"<Attribute name="Goods" id="2">
            <Type><v8:Type>types:CatalogObject.Goods</v8:Type></Type>
            <MainAttribute>1</MainAttribute>
        </Attribute>"#;
        let explicit = "<AutoTime>CurrentOrLast</AutoTime>";
        let from_base = read_properties(&format!(
            "{explicit}<BaseForm><Attributes>{document_main}</Attributes></BaseForm>"
        ));
        assert_eq!(from_base["values"]["AutoTime"], "CurrentOrLast");
        assert_eq!(from_base["limits"], json!([]));

        let ambiguous = [
            format!("<Attributes>{document_main}{catalog_main}</Attributes>"),
            format!(
                r#"<Attributes>{}</Attributes>"#,
                document_main.replace("</Type>", "<v8:Type>types:CatalogObject.Goods</v8:Type></Type>")
            ),
            format!("<Attributes>{}</Attributes>", document_main.replace("types:", "foreign:")),
            format!(
                "<BaseForm><Attributes>{document_main}</Attributes></BaseForm><Attributes>{}</Attributes>",
                catalog_main.replace(">1<", ">unknown<")
            ),
            format!("<Attributes>{}</Attributes>", document_main.replace("<Type>", "<Type>junk")),
            format!(
                "<Attributes>{}</Attributes>",
                document_main.replace("<Type>", r#"<Type xsi:nil="true">"#)
            ),
            format!(
                "<Attributes>{}</Attributes>",
                document_main.replace("<Attribute ", r#"<Attribute xsi:nil="true" "#)
            ),
            "<BaseForm version=\"1\"/>".to_string(),
        ];
        for attributes in ambiguous {
            let facts = read_properties(&format!(
                "{explicit}<AutoTitle>true</AutoTitle>{attributes}"
            ));
            assert_eq!(facts["values"], json!({"AutoTitle":true}));
            assert_eq!(
                facts["limits"],
                json!(["AutoTime is unreadable: main attribute type could not be confirmed"])
            );
        }

        let only_in_base = read_properties(&format!(
            "<BaseForm>{explicit}<Attributes>{document_main}</Attributes></BaseForm>"
        ));
        assert_eq!(only_in_base, json!({"values":{},"limits":[]}));
    }
}
