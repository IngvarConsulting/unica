//! Факты из уже прочитанного `Ext/Picture.xml` общей картинки.

use roxmltree::{Document, Node};
use unica_metadata::read_codec::{CommonPictureFacts, ReadFinding};
use unica_source_contract::format_identity::ReadResolution;
use unica_source_designer::{
    format_profile::resolve_platform_xml_read, roots::root_version_literal,
};

const EXTERNAL: &str = "http://v8.1c.ru/8.3/xcf/extrnprops";
const READABLE: &str = "http://v8.1c.ru/8.3/xcf/readable";

pub(crate) fn read(bytes: &[u8]) -> Result<CommonPictureFacts, String> {
    let text = std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
        .map_err(|_| "Picture.xml is not UTF-8".to_string())?;
    let document = Document::parse(text).map_err(|_| "Picture.xml is not valid XML".to_string())?;
    let root = document.root_element();
    if !root.has_tag_name((EXTERNAL, "ExtPicture")) || has_direct_text(root) {
        return Err("Picture.xml has an unsupported ExtPicture root".to_string());
    }
    let version = root_version_literal(text, root)
        .ok_or_else(|| "Picture.xml has an unsupported Platform XML format".to_string())?;
    // A direct Props.Picture lookup carries only the value. Expose facts
    // there only when the companion has a verified dialect of its own.
    match resolve_platform_xml_read(Some(&version)) {
        ReadResolution::Dialect => {}
        ReadResolution::Unverified { read_as } => {
            let nearest = read_as.parts().join(", ");
            return Err(format!(
                "formatVersionUnverified: Picture.xml format {version} has no verified dialect. Closest dialect: {nearest}"
            ));
        }
        ReadResolution::Unsupported => {
            return Err("Picture.xml has an unsupported Platform XML format".to_string());
        }
    }
    let mut pictures = root.children().filter(|node| node.has_tag_name("Picture"));
    let picture = pictures
        .next()
        .filter(|node| {
            node.has_tag_name((EXTERNAL, "Picture"))
                && node.attributes().len() == 0
                && !has_direct_text(*node)
                && pictures.next().is_none()
        })
        .ok_or_else(|| "Picture.xml must contain one supported Picture".to_string())?;

    let mut facts = CommonPictureFacts::default();
    match scalar(picture, "Abs") {
        Ok(Some(value)) if picture_file_name(&value) => facts.reference = Some(value),
        Ok(None) => facts.unreadable.push(finding("Abs", "is absent")),
        _ => facts.unreadable.push(finding("Abs", "is malformed")),
    }
    match scalar(picture, "LoadTransparent")
        .as_ref()
        .map(|value| value.as_deref())
    {
        Ok(Some("true")) => facts.load_transparent = Some(true),
        Ok(Some("false")) => facts.load_transparent = Some(false),
        Ok(None) => {}
        _ => facts
            .unreadable
            .push(finding("LoadTransparent", "is malformed")),
    }
    Ok(facts)
}

fn scalar(picture: Node<'_, '_>, field: &str) -> Result<Option<String>, ()> {
    let mut entries = picture.children().filter(|node| node.has_tag_name(field));
    let Some(node) = entries.next() else {
        return Ok(None);
    };
    if !node.has_tag_name((READABLE, field))
        || node.attributes().len() != 0
        || node.children().any(|child| child.is_element())
        || entries.next().is_some()
    {
        return Err(());
    }
    Ok(Some(crate::info_projection::direct_text_content(node)))
}

fn has_direct_text(node: Node<'_, '_>) -> bool {
    node.children()
        .any(|child| child.is_text() && !child.text().unwrap_or_default().trim().is_empty())
}

fn picture_file_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name.trim() == name
        && !name.contains(['/', '\\', ':'])
        && !name.contains(char::is_control)
}

fn finding(field: &str, message: &str) -> ReadFinding {
    ReadFinding {
        field: format!("properties.Picture.{field}"),
        message: format!("Picture.{field} {message}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(content: &str) -> String {
        let version = crate::dialect::root_version::writable();
        format!("<ExtPicture xmlns=\"{EXTERNAL}\" xmlns:r=\"{READABLE}\" version=\"{version}\"><Picture>{content}</Picture></ExtPicture>")
    }

    /// rule: INV.APP.META-OBSERVATION
    #[test]
    fn picture_facts_keep_explicit_flags_and_ignore_unknown_vendor_fields() {
        for (reference, flag) in [
            ("Picture.png", Some(false)),
            ("Picture.zip", Some(true)),
            ("Picture.svg", None),
        ] {
            let transparent = flag.map_or(String::new(), |value| {
                format!("<r:LoadTransparent>{value}</r:LoadTransparent>")
            });
            let source = picture(&format!(
                "<r:Abs>{reference}</r:Abs>{transparent}<VendorTag>private</VendorTag>"
            ));
            let facts = read(source.as_bytes()).unwrap();
            assert_eq!(facts.reference.as_deref(), Some(reference));
            assert_eq!(facts.load_transparent, flag);
            assert!(facts.unreadable.is_empty(), "{facts:?}");
        }
    }

    /// rule: INV.APP.META-OBSERVATION
    #[test]
    fn malformed_picture_facts_leave_independent_values_available() {
        for invalid_reference in [
            "",
            "<Abs>own.png</Abs>",
            "<r:Abs>../own.png</r:Abs>",
            "<r:Abs>C:\\own.png</r:Abs>",
            "<r:Abs>a.png</r:Abs><r:Abs>b.png</r:Abs>",
        ] {
            let source = picture(&format!(
                "{invalid_reference}<r:LoadTransparent>false</r:LoadTransparent>"
            ));
            let facts = read(source.as_bytes()).unwrap();
            assert_eq!(facts.reference, None, "{source}");
            assert_eq!(facts.load_transparent, Some(false), "{source}");
            assert_eq!(facts.unreadable[0].field, "properties.Picture.Abs");
        }
        let source =
            picture("<r:Abs>Picture.png</r:Abs><r:LoadTransparent>maybe</r:LoadTransparent>");
        let facts = read(source.as_bytes()).unwrap();
        assert_eq!(facts.reference.as_deref(), Some("Picture.png"));
        assert_eq!(facts.load_transparent, None);
        assert_eq!(
            facts.unreadable[0].field,
            "properties.Picture.LoadTransparent"
        );
        assert!(read(b"<ExtPicture/>").is_err());
        assert!(read(b"<not xml").is_err());
    }

    /// rule: INV.SOURCE.INCOMPLETE-METADATA-READ
    #[test]
    fn picture_requires_a_verified_companion_dialect() {
        let version = crate::dialect::root_version::writable();
        let source = picture("<r:Abs>Picture.png</r:Abs>");
        let with_version = |replacement| {
            source.replace(
                &format!("version=\"{version}\""),
                &format!("version=\"{replacement}\""),
            )
        };
        let future = read(with_version("2.30").as_bytes()).unwrap_err();
        assert!(future.contains("formatVersionUnverified"), "{future}");
        assert!(future.contains("2.30"), "{future}");
        let unsupported = read(with_version("2.16").as_bytes()).unwrap_err();
        assert!(unsupported.contains("unsupported"), "{unsupported}");
    }
}
