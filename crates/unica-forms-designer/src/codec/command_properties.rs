//! Closed command facts; malformed properties retain independent observations.
use super::*;

const XR_NS: &str = "http://v8.1c.ru/8.3/xcf/readable";
const XSI_NS: &str = "http://www.w3.org/2001/XMLSchema-instance";
const XS_NS: &str = "http://www.w3.org/2001/XMLSchema";

fn damage(limits: &mut Vec<String>, name: &str) {
    let message = format!("{name} is unreadable: malformed or duplicate command property");
    if !limits.contains(&message) {
        limits.push(message);
    }
}

fn property<'a>(
    node: roxmltree::Node<'a, 'a>,
    name: &str,
    ns: &str,
    limits: &mut Vec<String>,
) -> Option<roxmltree::Node<'a, 'a>> {
    let values = node
        .children()
        .filter(|child| child.is_element() && child.tag_name().name() == name)
        .collect::<Vec<_>>();
    match values.as_slice() {
        [] => None,
        [value] if value.tag_name().namespace() == Some(ns) => Some(*value),
        _ => {
            damage(limits, name);
            None
        }
    }
}

fn text(
    node: roxmltree::Node<'_, '_>,
    name: &str,
    ns: &str,
    limits: &mut Vec<String>,
) -> Option<String> {
    let value = property(node, name, ns, limits)?;
    let attributes_valid = value.attributes().all(|attribute| {
        if name != "AssociatedTableElementId"
            || attribute.namespace() != Some(XSI_NS)
            || attribute.name() != "type"
        {
            return false;
        }
        let qualified = xml_trim(attribute.value());
        let (prefix, local) = match qualified.split_once(':') {
            Some((prefix, local)) => (Some(prefix), local),
            None => (None, qualified),
        };
        local == "string" && value.lookup_namespace_uri(prefix) == Some(XS_NS)
    });
    if !attributes_valid || value.children().any(|child| child.is_element()) {
        damage(limits, name);
        return None;
    }
    Some(unica_xml_format::read::direct_text(value))
}

fn flag(
    node: roxmltree::Node<'_, '_>,
    name: &str,
    ns: &str,
    limits: &mut Vec<String>,
) -> Option<bool> {
    let value = text(node, name, ns, limits)?;
    match xml_trim(&value) {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => {
            damage(limits, name);
            None
        }
    }
}

fn options(node: roxmltree::Node<'_, '_>, limits: &mut Vec<String>) -> Option<Vec<String>> {
    let container = property(node, "FunctionalOptions", FORM_LOGFORM_NS, limits)?;
    if container.attributes().len() != 0
        || !xml_trim(&unica_xml_format::read::direct_text(container)).is_empty()
    {
        damage(limits, "FunctionalOptions");
        return None;
    }
    let mut references = Vec::new();
    for item in container.children().filter(|child| child.is_element()) {
        let value = unica_xml_format::read::direct_text(item);
        let value = xml_trim(&value);
        if !item.has_tag_name((FORM_LOGFORM_NS, "Item"))
            || item.attributes().len() != 0
            || item.children().any(|child| child.is_element())
            || !value
                .strip_prefix("FunctionalOption.")
                .is_some_and(unica_metadata::identifier::is_1c_identifier)
        {
            damage(limits, "FunctionalOptions");
        } else {
            references.push(value.to_string());
        }
    }
    Some(references)
}

pub(super) fn read(command: roxmltree::Node<'_, '_>) -> FormInfoCommand {
    let mut limits = Vec::new();
    let current_row_use =
        text(command, "CurrentRowUse", FORM_LOGFORM_NS, &mut limits).and_then(|value| {
            let value = xml_trim(&value);
            if matches!(value, "Auto" | "DontUse" | "Use") {
                Some(value.to_string())
            } else {
                damage(&mut limits, "CurrentRowUse");
                None
            }
        });
    let modifies_saved_data = flag(command, "ModifiesSavedData", FORM_LOGFORM_NS, &mut limits);
    let associated_table_element_id = text(
        command,
        "AssociatedTableElementId",
        FORM_LOGFORM_NS,
        &mut limits,
    );
    let functional_options = options(command, &mut limits);
    let picture = property(command, "Picture", FORM_LOGFORM_NS, &mut limits).filter(|picture| {
        if picture.attributes().len() != 0
            || !xml_trim(&unica_xml_format::read::direct_text(*picture)).is_empty()
        {
            damage(&mut limits, "Picture");
            false
        } else {
            true
        }
    });
    let picture_ref = picture
        .and_then(|picture| text(picture, "Ref", XR_NS, &mut limits))
        .map(|value| xml_trim(&value).to_string())
        .filter(|value| !value.is_empty());
    let picture_load_transparent =
        picture.and_then(|picture| flag(picture, "LoadTransparent", XR_NS, &mut limits));
    FormInfoCommand {
        name: command.attribute("name").unwrap_or("").to_string(),
        actions: form_children(command, "Action")
            .into_iter()
            .map(|action| FormInfoEvent {
                name: "Execute".to_string(),
                handler: action.text().unwrap_or("").to_string(),
                call_type: action.attribute("callType").map(str::to_string),
            })
            .collect(),
        title: form_child_text(command, "Title"),
        localized: form_localized_properties(
            command,
            &[("Title", "title"), ("ToolTip", "tooltip")],
        ),
        tooltip: form_child_text(command, "ToolTip"),
        shortcut: text(command, "Shortcut", FORM_LOGFORM_NS, &mut limits)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty()),
        picture: picture_ref,
        representation: text(command, "Representation", FORM_LOGFORM_NS, &mut limits).and_then(
            |value| {
                let value = xml_trim(&value);
                if crate::dialect::enum_values("DefaultRepresentation")
                    .is_some_and(|allowed| allowed.contains(&value))
                {
                    Some(value.to_string())
                } else {
                    damage(&mut limits, "Representation");
                    None
                }
            },
        ),
        current_row_use,
        modifies_saved_data,
        associated_table_element_id,
        functional_options,
        picture_load_transparent,
        property_limits: limits,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(properties: &str) -> FormInfoCommand {
        let xml = format!(
            r#"<Command xmlns="{FORM_LOGFORM_NS}" name="Fill" id="1">{properties}<CurrentRowUse>Use</CurrentRowUse></Command>"#
        );
        read(Document::parse(&xml).unwrap().root_element())
    }

    #[test]
    fn command_display_reads_full_text_and_preserves_defaults() {
        let display = command("<Shortcut> Ctrl+<!--split-->F5 </Shortcut><Representation>Text<!--split-->Picture</Representation>");
        assert_eq!(display.shortcut.as_deref(), Some("Ctrl+F5"));
        assert_eq!(display.representation.as_deref(), Some("TextPicture"));
        assert!(display.property_limits.is_empty());
        let empty = command("<Shortcut/>");
        assert!(empty.shortcut.is_none());
        assert!(empty.representation.is_none());
        assert!(empty.property_limits.is_empty());
    }

    // rule: INV.SOURCE.INCOMPLETE-METADATA-READ
    #[test]
    fn malformed_command_display_preserves_independent_properties() {
        for (tag, xml) in [
            ("Shortcut", "<Shortcut xmlns='urn:other'>F1</Shortcut>"),
            ("Shortcut", "<Shortcut>F1</Shortcut><Shortcut>F2</Shortcut>"),
            ("Shortcut", "<Shortcut>F1<Extra/></Shortcut>"),
            (
                "Representation",
                "<Representation>PictureAndText</Representation>",
            ),
            ("Representation", "<Representation/>"),
            (
                "Representation",
                "<Representation>Text</Representation><Representation>Auto</Representation>",
            ),
            (
                "Representation",
                "<Representation xmlns='urn:other'>Text</Representation>",
            ),
            (
                "Representation",
                "<Representation>&#160;Text</Representation>",
            ),
        ] {
            let result = command(xml);
            assert!(result.shortcut.is_none(), "{xml}");
            assert!(result.representation.is_none(), "{xml}");
            assert_eq!(result.current_row_use.as_deref(), Some("Use"));
            assert_eq!(
                result.property_limits,
                [format!(
                    "{tag} is unreadable: malformed or duplicate command property"
                )]
            );
        }
    }
}
