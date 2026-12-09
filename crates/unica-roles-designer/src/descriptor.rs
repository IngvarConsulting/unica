//! Role descriptor validation from already-read bytes.
use crate::writer::{
    decode_role_xml, direct_role_children, role_text_content, ROLE_METADATA_NAMESPACE,
};
use roxmltree::Document;

pub fn validate_role_edit_descriptor(raw: &[u8], role_name: &str) -> Result<(), String> {
    let (_, text) = decode_role_xml(raw)?;
    let document =
        Document::parse(&text).map_err(|_| "role descriptor is not well-formed XML".to_string())?;
    let root = document.root_element();
    if root.tag_name().name() != "MetaDataObject"
        || root.tag_name().namespace() != Some(ROLE_METADATA_NAMESPACE)
        || !crate::dialect::root_version::is_writable(
            unica_source_designer::roots::root_version_literal(&text, root).as_deref(),
        )
    {
        return Err(format!(
            "role descriptor must use exact MDClasses format {}",
            crate::dialect::root_version::writable_formats()
        ));
    }
    let roles = direct_role_children(root, "Role", ROLE_METADATA_NAMESPACE);
    if roles.len() != 1 {
        return Err("role descriptor must contain exactly one direct Role".to_string());
    }
    let properties = direct_role_children(roles[0], "Properties", ROLE_METADATA_NAMESPACE);
    if properties.len() != 1 {
        return Err("Role must contain exactly one direct Properties element".to_string());
    }
    let names = direct_role_children(properties[0], "Name", ROLE_METADATA_NAMESPACE);
    if names.len() != 1 || role_text_content(names[0]) != role_name {
        return Err("Role.Properties.Name does not match metadataPath".to_string());
    }
    Ok(())
}

/// The platform can omit Rights.xml for an unborrowed extension role. This
/// layout is confirmed by the native 8.5.1 export in #2908.
pub fn own_role_without_rights_format(
    source_kind: unica_source_contract::SourceSetKind,
    raw: &[u8],
    role_name: &str,
) -> Option<&'static str> {
    use unica_source_contract::format_identity::PlatformLine;
    use unica_source_designer::format_profile::writable_platform_xml_version_of_line;

    if source_kind != unica_source_contract::SourceSetKind::Extension {
        return None;
    }
    let version = writable_platform_xml_version_of_line(PlatformLine::new(8, 5, 1))?;
    let (source, document) = unica_xml_format::read::parse_metadata_image(raw).ok()?;
    let root = document.root_element();
    if !root.has_tag_name((ROLE_METADATA_NAMESPACE, "MetaDataObject"))
        || unica_source_designer::roots::root_version_literal(source, root).as_deref()
            != Some(version)
    {
        return None;
    }
    let mut artifacts = root.children().filter(roxmltree::Node::is_element);
    let role = artifacts.next()?;
    if !role.has_tag_name((ROLE_METADATA_NAMESPACE, "Role")) || artifacts.next().is_some() {
        return None;
    }
    let properties = unica_xml_format::read::child_elements(role, "Properties");
    let [properties] = properties.as_slice() else {
        return None;
    };
    let names = unica_xml_format::read::child_elements(*properties, "Name");
    let [name] = names.as_slice() else {
        return None;
    };
    if !properties.has_tag_name((ROLE_METADATA_NAMESPACE, "Properties"))
        || !name.has_tag_name((ROLE_METADATA_NAMESPACE, "Name"))
        || name.children().any(|child| child.is_element())
        || role_text_content(*name) != role_name
    {
        return None;
    }
    let mut belonging = properties
        .children()
        .filter(|child| child.has_tag_name("ObjectBelonging"));
    if belonging.next().is_some_and(|node| {
        !node.has_tag_name((ROLE_METADATA_NAMESPACE, "ObjectBelonging"))
            || node.children().any(|child| child.is_element())
            || role_text_content(node) != "Own"
    }) || belonging.next().is_some()
        || properties
            .children()
            .any(|child| child.has_tag_name("ExtendedConfigurationObject"))
    {
        return None;
    }
    Some(version)
}

/// `lang` is the `LanguageCode` the synonym is written in.
pub fn role_metadata_xml(
    role_name: &str,
    synonym: &str,
    comment: &str,
    format_version: &str,
    uid: &str,
    lang: &str,
) -> String {
    let mut lines = Vec::<String>::new();
    lines.push("<?xml version=\"1.0\" encoding=\"UTF-8\"?>".to_string());
    lines.push("<MetaDataObject xmlns=\"http://v8.1c.ru/8.3/MDClasses\"".to_string());
    lines.push("        xmlns:app=\"http://v8.1c.ru/8.2/managed-application/core\"".to_string());
    lines.push(
        "        xmlns:cfg=\"http://v8.1c.ru/8.1/data/enterprise/current-config\"".to_string(),
    );
    lines.push("        xmlns:cmi=\"http://v8.1c.ru/8.2/managed-application/cmi\"".to_string());
    lines.push("        xmlns:ent=\"http://v8.1c.ru/8.1/data/enterprise\"".to_string());
    lines.push("        xmlns:lf=\"http://v8.1c.ru/8.2/managed-application/logform\"".to_string());
    lines.push("        xmlns:style=\"http://v8.1c.ru/8.1/data/ui/style\"".to_string());
    lines.push("        xmlns:sys=\"http://v8.1c.ru/8.1/data/ui/fonts/system\"".to_string());
    lines.push("        xmlns:v8=\"http://v8.1c.ru/8.1/data/core\"".to_string());
    lines.push("        xmlns:v8ui=\"http://v8.1c.ru/8.1/data/ui\"".to_string());
    lines.push("        xmlns:web=\"http://v8.1c.ru/8.1/data/ui/colors/web\"".to_string());
    lines.push("        xmlns:win=\"http://v8.1c.ru/8.1/data/ui/colors/windows\"".to_string());
    lines.push("        xmlns:xen=\"http://v8.1c.ru/8.3/xcf/enums\"".to_string());
    lines.push("        xmlns:xpr=\"http://v8.1c.ru/8.3/xcf/predef\"".to_string());
    lines.push("        xmlns:xr=\"http://v8.1c.ru/8.3/xcf/readable\"".to_string());
    lines.push("        xmlns:xs=\"http://www.w3.org/2001/XMLSchema\"".to_string());
    lines.push("        xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"".to_string());
    lines.push(format!("        version=\"{format_version}\">"));
    lines.push(format!("    <Role uuid=\"{uid}\">"));
    lines.push("        <Properties>".to_string());
    lines.push(format!(
        "            <Name>{}</Name>",
        unica_xml_format::text::escape_xml(role_name)
    ));
    lines.push("            <Synonym>".to_string());
    lines.push("                <v8:item>".to_string());
    lines.push(format!(
        "                    <v8:lang>{}</v8:lang>",
        unica_xml_format::text::escape_xml(lang)
    ));
    lines.push(format!(
        "                    <v8:content>{}</v8:content>",
        unica_xml_format::text::escape_xml(synonym)
    ));
    lines.push("                </v8:item>".to_string());
    lines.push("            </Synonym>".to_string());
    if comment.is_empty() {
        lines.push("            <Comment/>".to_string());
    } else {
        lines.push(format!(
            "            <Comment>{}</Comment>",
            unica_xml_format::text::escape_xml(comment)
        ));
    }
    lines.push("        </Properties>".to_string());
    lines.push("    </Role>".to_string());
    lines.push("</MetaDataObject>".to_string());
    unica_source_designer::layout::declare_format_namespaces(
        format!("{}\n", lines.join("\n")),
        format_version,
    )
}

#[cfg(test)]
mod format_tests {
    /// The namespaces a root declares, as roxmltree reads them.
    fn declarations(xml: &str) -> Vec<(Option<String>, String)> {
        let document = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}')).unwrap();
        let mut declared: Vec<_> = document
            .root_element()
            .namespaces()
            .map(|namespace| {
                (
                    namespace.name().map(str::to_owned),
                    namespace.uri().to_owned(),
                )
            })
            .collect();
        declared.sort();
        declared
    }

    /// rule: INV.SOURCE.WRITABLE-PROFILE
    #[test]
    fn a_new_role_declares_the_namespaces_of_its_set_format() {
        // The writer puts one declaration on a line; the platform, all on one.
        let role = |version| super::role_metadata_xml("Role", "Role", "", version, "uuid", "ru");
        for (version, corpus) in [
            (
                "2.20",
                include_str!("../../../tests/fixtures/formats/platform_xml/2.20/all_kinds/src/Roles/SalesReader.xml"),
            ),
            (
                "2.21",
                include_str!("../../../tests/fixtures/formats/platform_xml/2.21/all_kinds/src/Roles/SalesReader.xml"),
            ),
            (
                "2.22",
                include_str!("../../../tests/fixtures/formats/platform_xml/2.22/all_kinds/src/Roles/SalesReader.xml"),
            ),
        ] {
            assert_eq!(declarations(&role(version)), declarations(corpus), "{version}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unica_source_contract::SourceSetKind;

    /// rule: INV.SOURCE.ROLE-RIGHT-LOCAL-CHANGE
    #[test]
    fn absent_rights_requires_native_version_exact_own_role() {
        let source = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/formats/platform_xml/2.21/all_kinds/src/Roles/SalesReader.xml",
        ));
        let observed = |text: &str| {
            own_role_without_rights_format(SourceSetKind::Extension, text.as_bytes(), "SalesReader")
        };
        assert_eq!(observed(source), Some("2.21"));
        assert_eq!(
            own_role_without_rights_format(
                SourceSetKind::Configuration,
                source.as_bytes(),
                "SalesReader",
            ),
            None
        );
        assert_eq!(
            observed(&source.replace("version=\"2.21\"", "version=\"2.22\"")),
            None
        );
        assert_eq!(
            observed(&source.replace("<Name>SalesReader", "<Name>OtherReader")),
            None
        );
        for marker in [
            "<ExtendedConfigurationObject/>",
            "<ExtendedConfigurationObject>not-a-uuid</ExtendedConfigurationObject>",
            "<ObjectBelonging>Adopted</ObjectBelonging>",
            "<x:ExtendedConfigurationObject xmlns:x=\"urn:foreign\"/>",
        ] {
            assert_eq!(
                observed(&source.replace("<Properties>", &format!("<Properties>{marker}"))),
                None,
                "{marker}"
            );
        }
    }
}
