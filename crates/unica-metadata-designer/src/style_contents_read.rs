//! Закрытый профиль значений из уже прочитанного `Ext/Style.xml`.

use roxmltree::{Document, Node};
use std::collections::BTreeMap;
use unica_metadata::read_codec::{StyleContents, StyleFontRef, StyleRecord, StyleRecordValue};
use unica_metadata::style_color::StyleItemColor;
use unica_source_contract::format_identity::ReadResolution;
use unica_source_designer::{
    format_profile::resolve_platform_xml_read, roots::root_version_literal,
};
use unica_xml_format::read::direct_text;

const EXTERNAL: &str = "http://v8.1c.ru/8.3/xcf/extrnprops";
const STYLE: &str = "http://v8.1c.ru/8.1/data/ui/style";
const WEB: &str = "http://v8.1c.ru/8.1/data/ui/colors/web";
const FONT_FLAGS: [&str; 4] = ["bold", "italic", "underline", "strikeout"];

pub(crate) fn read(bytes: &[u8]) -> Result<StyleContents, String> {
    let text = std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
        .map_err(|_| "Style.xml is not UTF-8".to_string())?;
    let document = Document::parse(text).map_err(|_| "Style.xml is not valid XML".to_string())?;
    let root = document.root_element();
    if !root.has_tag_name((EXTERNAL, "Style")) || has_text(root) {
        return Err("Style.xml has an unsupported Style root".to_string());
    }
    let unsupported_format = || "Style.xml has an unsupported Platform XML format".to_string();
    let version = root_version_literal(text, root).ok_or_else(unsupported_format)?;
    match resolve_platform_xml_read(Some(&version)) {
        ReadResolution::Dialect => {}
        ReadResolution::Unverified { read_as } => {
            let nearest = read_as.parts().join(", ");
            return Err(format!(
                "formatVersionUnverified: Style.xml format {version} has no verified dialect. Closest dialect: {nearest}"
            ));
        }
        ReadResolution::Unsupported => return Err(unsupported_format()),
    }

    let mut contents = StyleContents::default();
    let mut names = BTreeMap::<String, usize>::new();
    let mut missing_name = false;
    let mut unknown_element = false;
    for node in root.children().filter(Node::is_element) {
        if !node.has_tag_name((EXTERNAL, "Item")) {
            unknown_element = true;
            continue;
        }
        let Some(name) = node.attribute("name").filter(|name| valid_name(name)) else {
            missing_name = true;
            continue;
        };
        *names.entry(name.to_string()).or_default() += 1;
        let (value, limits) = match item_value(node) {
            Ok(value) => (Some(value), Vec::new()),
            Err(message) => (None, vec![message.to_string()]),
        };
        contents.items.push(StyleRecord {
            name: name.to_string(),
            value,
            limits,
        });
    }
    for row in &mut contents.items {
        if names[&row.name] > 1 {
            row.limits.push("duplicate Style Item name".to_string());
        }
    }
    if missing_name {
        contents
            .limits
            .push("Style.xml contains an Item without a valid name".to_string());
    }
    if unknown_element {
        contents
            .limits
            .push("Style.xml contains an unsupported child element".to_string());
    }
    if contents.items.iter().any(|row| !row.limits.is_empty()) {
        contents
            .limits
            .push("Style.xml contains incomplete Item observations".to_string());
    }
    Ok(contents)
}

fn item_value(item: Node<'_, '_>) -> Result<StyleRecordValue, &'static str> {
    let mut children = item.children().filter(Node::is_element);
    let Some(value) = children.next() else {
        return Err("missing Style Item value");
    };
    if children.next().is_some() || has_text(item) {
        return Err("malformed Style Item value");
    }
    match (value.tag_name().namespace(), value.tag_name().name()) {
        (Some(EXTERNAL), "Color") => color_value(value),
        (Some(EXTERNAL), "Font") => font_value(value),
        (Some(EXTERNAL), "Border") => {
            if has_text(value)
                || value.children().any(|child| child.is_element())
                || !only_attrs(value, &["ref"])
            {
                return Err("unsupported Style Item Border value shape");
            }
            let reference = reference(value, "malformed Style Item Border reference")?;
            Ok(StyleRecordValue::BorderRef { reference })
        }
        _ => Err("unsupported Style Item value type"),
    }
}

fn color_value(node: Node<'_, '_>) -> Result<StyleRecordValue, &'static str> {
    if node.attributes().len() != 0 || node.children().any(|child| child.is_element()) {
        return Err("unsupported Style Item Color value shape");
    }
    let text = direct_text(node);
    let value = text.trim();
    if StyleItemColor::parse_rgb(value).is_some() {
        return Ok(StyleRecordValue::Color(value.to_string()));
    }
    match reference_namespace(node, value) {
        Some(STYLE | WEB) => Ok(StyleRecordValue::Color(value.to_string())),
        Some(_) => Err("unsupported Style Item Color namespace"),
        None => Err("malformed Style Item Color value"),
    }
}

fn font_value(node: Node<'_, '_>) -> Result<StyleRecordValue, &'static str> {
    if has_text(node)
        || node.children().any(|child| child.is_element())
        || !only_attrs(
            node,
            &["ref", "kind", "bold", "italic", "underline", "strikeout"],
        )
    {
        return Err("unsupported Style Item Font value shape");
    }
    let reference = reference(node, "malformed Style Item Font reference")?;
    let kind = node
        .attribute("kind")
        .filter(|kind| *kind == "StyleItem")
        .ok_or("unsupported Style Item Font reference kind")?;
    let mut flags = [None; FONT_FLAGS.len()];
    for (field, flag) in FONT_FLAGS.into_iter().zip(&mut flags) {
        *flag = match node.attribute(field) {
            None => None,
            Some("true" | "1") => Some(true),
            Some("false" | "0") => Some(false),
            _ => return Err("malformed Style Item Font flag"),
        };
    }
    let [bold, italic, underline, strikeout] = flags;
    Ok(StyleRecordValue::FontRef(StyleFontRef {
        reference,
        kind: kind.to_string(),
        bold,
        italic,
        underline,
        strikeout,
    }))
}

fn reference(node: Node<'_, '_>, malformed: &'static str) -> Result<String, &'static str> {
    let value = node.attribute("ref").ok_or(malformed)?;
    match reference_namespace(node, value) {
        Some(STYLE) => Ok(value.to_string()),
        Some(_) => Err("unsupported Style Item reference namespace"),
        None => Err(malformed),
    }
}

fn reference_namespace<'a>(node: Node<'a, '_>, value: &str) -> Option<&'a str> {
    let (prefix, name) = value.split_once(':')?;
    if name.is_empty() || !name.chars().all(|c| c == '_' || c.is_alphanumeric()) {
        return None;
    }
    node.lookup_namespace_uri(Some(prefix))
}

fn only_attrs(node: Node<'_, '_>, supported: &[&str]) -> bool {
    node.attributes()
        .all(|attribute| attribute.namespace().is_none() && supported.contains(&attribute.name()))
}

fn has_text(node: Node<'_, '_>) -> bool {
    node.children()
        .any(|child| child.is_text() && child.text().is_some_and(|text| !text.trim().is_empty()))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.trim() == name && !name.contains(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn style(items: &str) -> String {
        let version = crate::dialect::root_version::writable();
        format!("<Style xmlns=\"{EXTERNAL}\" xmlns:s=\"{STYLE}\" xmlns:w=\"{WEB}\" version=\"{version}\">{items}</Style>")
    }

    /// rule: INV.SOURCE.INCOMPLETE-METADATA-READ
    #[test]
    fn style_contents_preserve_observed_values_and_order() {
        let source = style(concat!(
            "<Item name=\"StyleItem.Цвет\"><Color>#aBc012</Color></Item>",
            "<Item name=\"A\"><Color>w:Cream</Color></Item>",
            "<Item name=\"B\"><Font ref=\"s:TextFont\" kind=\"StyleItem\" bold=\"0\" italic=\"true\"/></Item>",
            "<Item name=\"C\"><Border ref=\"s:ControlBorder\"/></Item>",
        ));
        let contents = read(source.as_bytes()).unwrap();
        assert_eq!(
            serde_json::to_value(contents).unwrap(),
            json!({"items":[
                {"name":"StyleItem.Цвет","kind":"Color","value":"#aBc012"},
                {"name":"A","kind":"Color","value":"w:Cream"},
                {"name":"B","kind":"FontRef","value":{"ref":"s:TextFont","kind":"StyleItem","bold":false,"italic":true}},
                {"name":"C","kind":"BorderRef","value":{"ref":"s:ControlBorder"}},
            ]})
        );
    }

    /// rule: INV.SOURCE.INCOMPLETE-METADATA-READ
    #[test]
    fn style_contents_distinguish_unsupported_values_damage_and_duplicate_names() {
        let source = style(concat!(
            "<Item name=\"Same\"><Future><value>2</value></Future></Item>",
            "<Item name=\"Same\"><Font ref=\"s:TextFont\" kind=\"StyleItem\" bold=\"maybe\"/></Item>",
            "<Item name=\"Valid\"><Color>w:Cream</Color></Item>",
            "<Item><Color>w:Cream</Color></Item>",
        ));
        let contents = read(source.as_bytes()).unwrap();
        assert_eq!(contents.items.len(), 3);
        assert_eq!(
            contents.items[0].limits,
            [
                "unsupported Style Item value type",
                "duplicate Style Item name"
            ]
        );
        assert_eq!(
            contents.items[1].limits,
            [
                "malformed Style Item Font flag",
                "duplicate Style Item name"
            ]
        );
        assert!(contents.items[2].limits.is_empty());
        assert_eq!(contents.items[0].value, None);
        assert_eq!(contents.items[1].value, None);
        assert!(read(style("").as_bytes()).unwrap().items.is_empty());
        assert!(read(b"<broken").is_err());
    }
}
