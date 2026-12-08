//! Validated observations of managed-form behavior in the direct XML.
use roxmltree::Node;
use unica_forms::facts::{FormRuntimeProperties, FormRuntimePropertyValue};
use unica_forms::root_properties::{RootScope, RootValue, ROOT_PROPERTIES};
use unica_xml_format::read::direct_text;

use super::{FORM_LOGFORM_NS as FORM, FORM_V8_NS};

const CONFIG_TYPES: &str = "http://v8.1c.ru/8.1/data/enterprise/current-config";
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

pub(super) fn read(root: Node<'_, '_>) -> FormRuntimeProperties {
    let mut facts = FormRuntimeProperties::default();
    if require_container(root).is_err() {
        facts.limits.push(
            "form behavior properties are unreadable: expected a non-nil Form without direct text"
                .to_string(),
        );
        return facts;
    }
    let mut main_type = None;
    for property in ROOT_PROPERTIES
        .iter()
        .filter(|property| property.is_runtime_observed())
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
    let declarations = attributes
        .children()
        .filter(|child| child.is_element() && child.tag_name().name() == "Attribute");
    let mut main = None;
    for attribute in declarations.clone() {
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
    let name = main
        .attribute("name")
        .filter(|name| simple_name_is_valid(name))
        .ok_or(())?
        .to_lowercase();
    if declarations.filter(|node| *node != main).any(|node| {
        node.attribute("name")
            .is_some_and(|other| other.to_lowercase() == name)
    }) {
        return Err(());
    }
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
    // Only these nameless configuration types are emitted by the form codec.
    let supported_shape = match name.split_once('.') {
        Some((_, object)) => simple_name_is_valid(object),
        None => matches!(name, "DynamicList" | "ConstantsSet" | "ReportObject"),
    };
    if value.lookup_namespace_uri(prefix) != Some(CONFIG_TYPES)
        || !unica_xml_format::names::xml_ncname_is_valid(name)
        || !supported_shape
    {
        return Err(());
    }
    Ok(Some(name.to_string()))
}

fn simple_name_is_valid(name: &str) -> bool {
    !name.contains('.') && unica_xml_format::names::xml_ncname_is_valid(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, to_value};

    fn read_properties(body: &str) -> serde_json::Value {
        read_with_root("", body)
    }

    fn read_with_root(attrs: &str, body: &str) -> serde_json::Value {
        let xml = format!(
            r#"<Form xmlns="{FORM}" xmlns:v8="{FORM_V8_NS}" xmlns:types="{CONFIG_TYPES}" xmlns:foreign="urn:foreign" xmlns:xsi="{XSI}" {attrs}>{body}</Form>"#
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
    fn root_flags_use_xml_booleans_and_report_unreadable_values_locally() {
        for (raw, expected) in [("true", true), ("1", true), ("false", false), ("0", false)] {
            let facts = read_properties(&format!("<ReadOnly>{raw}</ReadOnly>"));
            assert_eq!(facts, json!({"values":{"ReadOnly":expected},"limits":[]}));
        }
        for field in [
            "<ReadOnly>yes</ReadOnly>",
            "<ReadOnly>true</ReadOnly><ReadOnly>0</ReadOnly>",
            "<ReadOnly><part>true</part></ReadOnly>",
        ] {
            let facts = read_properties(&format!("{field}<ShowTitle>1</ShowTitle>"));
            assert_eq!(facts["values"], json!({"ShowTitle":true}));
            assert!(matches!(facts["limits"].as_array().unwrap().as_slice(),
                [limit] if limit.as_str().unwrap().starts_with("ReadOnly ")));
        }
    }

    #[test]
    fn nil_form_cannot_supply_behavior_properties() {
        let body = r#"<AutoTitle>true</AutoTitle><ReadOnly>1</ReadOnly><RepostOnWrite>true</RepostOnWrite>
            <Attributes><Attribute name="Object" id="1"><Type><v8:Type>types:DocumentObject.Order</v8:Type></Type>
            <MainAttribute>true</MainAttribute></Attribute></Attributes>"#;
        for flag in ["1", "true", "unknown"] {
            let facts = read_with_root(&format!(r#"xsi:nil="{flag}""#), body);
            assert_eq!(facts["values"], json!({}));
            assert!(matches!(facts["limits"].as_array().unwrap().as_slice(),
                [limit] if limit.as_str().unwrap().contains("non-nil Form")));
        }
        for attrs in [
            r#"xsi:nil="false""#,
            r#"xsi:nil="0""#,
            r#"foreign:nil="true""#,
        ] {
            assert_eq!(read_with_root(attrs, body), read_properties(body));
        }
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
    fn scoped_properties_require_an_unambiguous_main_attribute_name() {
        let named = r#"<Attribute name="Объект" id="1"><Type><v8:Type>types:DocumentObject.Order</v8:Type></Type><MainAttribute>1</MainAttribute></Attribute>"#;
        let duplicate =
            r#"<Attribute name="ОБЪЕКТ" id="2"><MainAttribute>0</MainAttribute></Attribute>"#;
        let other = r#"<Attribute name="Other"/>"#;
        let properties = "<AutoTime>CurrentOrLast</AutoTime><ReadOnly>1</ReadOnly>";
        for declarations in [
            format!("{named}{duplicate}"),
            format!("{duplicate}{named}"),
            named.replace(r#" name="Объект""#, ""),
            named.replace("Объект", ""),
            named.replace("Объект", " "),
            named.replace("Объект", "1 Bad"),
            named.replace("Объект", "Obj.Část"),
            named.replace("Объект", "obj:Část"),
        ] {
            let section = format!("<Attributes>{declarations}</Attributes>");
            for scope in [section.clone(), format!("<BaseForm>{section}</BaseForm>")] {
                assert_eq!(
                    read_properties(&format!("{properties}{scope}")),
                    json!({
                        "values":{"ReadOnly":true},
                        "limits":["AutoTime is unreadable: main attribute type could not be confirmed"],
                    }),
                );
            }
        }
        let named = named.replace("Объект", "Objednávka_2");
        let unrelated = format!("<Attributes>{named}{other}{other}</Attributes>");
        assert_eq!(
            read_properties(&format!("{properties}{unrelated}")),
            json!({"values":{"ReadOnly":true,"AutoTime":"CurrentOrLast"},"limits":[]}),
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

        let unicode = read_properties(&format!(
            "{explicit}<Attributes>{}</Attributes>",
            document_main.replace(".Order", ".Objednávka_2")
        ));
        assert_eq!(unicode["values"], json!({"AutoTime":"CurrentOrLast"}));
        assert_eq!(unicode["limits"], json!([]));

        let ambiguous = [
            format!("<Attributes>{document_main}{catalog_main}</Attributes>"),
            format!(
                r#"<Attributes>{}</Attributes>"#,
                document_main.replace("</Type>", "<v8:Type>types:CatalogObject.Goods</v8:Type></Type>")
            ),
            format!("<Attributes>{}</Attributes>", document_main.replace("types:", "foreign:")),
            format!("<Attributes>{}</Attributes>", document_main.replace(".Order", ".Order.Extra")),
            format!("<Attributes>{}</Attributes>", document_main.replace(".Order", ".")),
            format!("<Attributes>{}</Attributes>", document_main.replace(".Order", "")),
            format!("<Attributes>{}</Attributes>", document_main.replace(".Order", ".1Order")),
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
