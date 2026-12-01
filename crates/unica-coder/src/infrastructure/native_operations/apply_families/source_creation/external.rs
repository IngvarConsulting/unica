use crate::infrastructure::form_composition::validate_form_input;
use roxmltree::{Document, Node};
use std::path::Path;
use unica_address::address::NodeKind;
use unica_address::source_target::MetadataAddress;
use unica_forms_designer::codec::{
    form_add_content_xml, form_add_metadata_xml, form_add_module_bsl, parse_form_attributes_xml,
};
use unica_metadata::source_creation::{anchor, ExternalSourceKind};
use unica_metadata_designer::source_bootstrap::{emit, SourceRoot};
use unica_source_contract::format_identity::{INITIAL_DESIGNER_FORMAT, INITIAL_DESIGNER_PROFILE};
use unica_source_contract::portable_path::PortablePathExt;
use unica_source_designer::language::EXTERNAL_SOURCE_TEXT_LANGUAGE;
use unica_source_designer::layout::{
    external_attached_resource_relative, external_metadata_descriptor_relative,
};
use unica_source_designer::owner::{
    metadata_artifact_property, parse_platform_xml_document, validate_source_set_owner,
    MD_CLASSES_NS,
};
use unica_source_designer::registration::root_child_objects;
use unica_xml_format::text::utf8_bom_bytes;
use uuid::Uuid;

const OBJECT_MODULE: &str = "#Область ПрограммныйИнтерфейс\r\n\r\n#КонецОбласти\r\n";

pub(super) fn emit_tree(
    name: &str,
    kind: ExternalSourceKind,
    form_name: Option<&str>,
    mut next_id: impl FnMut() -> Uuid,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut files = emit(name, SourceRoot::External { kind, form_name }, &mut next_id)?;
    let Some(form_name) = form_name else {
        return Ok(files);
    };
    let source_set = kind.source_set();
    let owner = anchor(source_set);
    let tag = owner.as_str();
    let form_address = format!("{tag}.{name}.Form.{form_name}");
    let form = MetadataAddress::parse_logical(&form_address).map_err(|error| error.to_string())?;
    let descriptor = external_metadata_descriptor_relative(&form, source_set)?;
    let body_path = external_attached_resource_relative(&form, "Form.xml", source_set)?;
    let module_path = external_attached_resource_relative(&form, "Form/Module.bsl", source_set)?;

    let body = form_add_content_xml(tag, name, "Object", INITIAL_DESIGNER_FORMAT)?;
    let metadata = form_add_metadata_xml(
        form_name,
        form_name,
        tag,
        INITIAL_DESIGNER_FORMAT,
        &next_id().to_string(),
        EXTERNAL_SOURCE_TEXT_LANGUAGE,
    );
    let module = form_add_module_bsl();
    let [(owner_path, owner_xml)] = files.as_slice() else {
        return Err("expected one external root descriptor".into());
    };
    let (_, root) = parse_platform_xml_document(Path::new(owner_path), owner_xml)
        .map_err(|error| error.message)?;
    validate_source_set_owner(root.root_element(), source_set, Path::new(owner_path))
        .map_err(|error| error.message)?;
    validate_registration(&root, name, form_name, &form_address)?;
    validate_descriptor(&metadata, form_name)?;
    validate_body(&body_path, &body, module, owner, name)?;

    files.extend([
        (
            format!("{name}/Ext/ObjectModule.bsl"),
            utf8_bom_bytes(OBJECT_MODULE),
        ),
        (descriptor.portable().to_string(), utf8_bom_bytes(&metadata)),
        (body_path.portable().to_string(), utf8_bom_bytes(&body)),
        (module_path.portable().to_string(), utf8_bom_bytes(module)),
    ]);
    Ok(files)
}

fn validate_registration(
    doc: &Document<'_>,
    name: &str,
    form_name: &str,
    form_address: &str,
) -> Result<(), String> {
    let root = doc.root_element();
    let owner = root
        .first_element_child()
        .ok_or("missing external metadata owner")?;
    let members: Vec<_> = root_child_objects(doc)?
        .children()
        .filter(Node::is_element)
        .collect();
    if root.attribute("version") != Some(INITIAL_DESIGNER_FORMAT)
        || metadata_artifact_property(owner, "Name").as_deref() != Some(name)
        || metadata_artifact_property(owner, "DefaultForm").as_deref() != Some(form_address)
        || !matches!(members.as_slice(), [member]
            if member.has_tag_name((MD_CLASSES_NS, "Form")) && member.text() == Some(form_name))
    {
        return Err("the external descriptor does not register the planned default form".into());
    }
    Ok(())
}

fn validate_descriptor(xml: &str, form_name: &str) -> Result<(), String> {
    let doc = Document::parse(xml).map_err(|error| error.to_string())?;
    let root = doc.root_element();
    let children: Vec<_> = root.children().filter(Node::is_element).collect();
    if !root.has_tag_name((MD_CLASSES_NS, "MetaDataObject"))
        || root.attribute("version") != Some(INITIAL_DESIGNER_FORMAT)
        || !matches!(children.as_slice(), [form] if form.has_tag_name((MD_CLASSES_NS, "Form"))
            && metadata_artifact_property(*form, "Name").as_deref() == Some(form_name)
            && metadata_artifact_property(*form, "FormType").as_deref() == Some("Managed"))
    {
        return Err("the form descriptor does not identify the planned managed form".into());
    }
    Ok(())
}

fn validate_body(
    path: &Path,
    body: &str,
    module: &str,
    owner: NodeKind,
    owner_name: &str,
) -> Result<(), String> {
    let attributes = parse_form_attributes_xml(body)?;
    let mut main_attributes = attributes.iter().filter(|attribute| attribute.is_main);
    let expected_type = format!("{}Object.{owner_name}", owner.as_str());
    if main_attributes
        .next()
        .and_then(|attribute| attribute.type_name.as_deref())
        != Some(expected_type.as_str())
        || main_attributes.next().is_some()
    {
        return Err(format!(
            "the form must have one main attribute of type {expected_type}"
        ));
    }
    let validation = validate_form_input(
        path,
        body,
        Some(module),
        false,
        Some(owner),
        INITIAL_DESIGNER_PROFILE.semantic_line(),
    );
    if !validation.ok {
        return Err(validation.errors.join(", "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
    #[test]
    fn external_form_preview_requires_the_planned_default_registration() {
        let files = emit(
            "Corpus",
            SourceRoot::External {
                kind: ExternalSourceKind::Report,
                form_name: Some("Main"),
            },
            Uuid::new_v4,
        )
        .unwrap();
        let text = std::str::from_utf8(&files[0].1).unwrap();
        let address = "ExternalReport.Corpus.Form.Main";
        let verify = |text: &str| {
            validate_registration(&Document::parse(text).unwrap(), "Corpus", "Main", address)
        };
        assert!(verify(text).is_ok());
        assert!(verify(&text.replace(address, "ExternalReport.Corpus.Form.Foreign")).is_err());
        assert!(verify(&text.replace("<Form>Main</Form>", "<Form>Foreign</Form>")).is_err());
    }

    /// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
    #[test]
    fn external_form_preview_requires_a_matching_managed_descriptor() {
        let descriptor = form_add_metadata_xml(
            "Main",
            "Main",
            "ExternalReport",
            INITIAL_DESIGNER_FORMAT,
            &Uuid::new_v4().to_string(),
            EXTERNAL_SOURCE_TEXT_LANGUAGE,
        );
        assert!(validate_descriptor(&descriptor, "Main").is_ok());
        let foreign_name = descriptor.replace("<Name>Main</Name>", "<Name>Foreign</Name>");
        assert!(validate_descriptor(&foreign_name, "Main").is_err());
        let ordinary_form = descriptor.replace(
            "<FormType>Managed</FormType>",
            "<FormType>Ordinary</FormType>",
        );
        assert!(validate_descriptor(&ordinary_form, "Main").is_err());
    }

    /// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
    #[test]
    fn external_form_preview_checks_the_owner_and_type_namespace() {
        let body = form_add_content_xml(
            "ExternalReport",
            "Corpus",
            "Object",
            INITIAL_DESIGNER_FORMAT,
        )
        .unwrap();
        let verify = |text: &str, name: &str| {
            validate_body(
                Path::new("Corpus/Forms/Main/Ext/Form.xml"),
                text,
                form_add_module_bsl(),
                NodeKind::ExternalReport,
                name,
            )
        };
        assert!(verify(&body, "Corpus").is_ok());
        assert!(verify(&body, "OtherReport")
            .unwrap_err()
            .contains("one main attribute"));
        let wrong_namespace = body.replace(
            "http://v8.1c.ru/8.1/data/enterprise/current-config",
            "urn:foreign-cfg",
        );
        assert!(verify(&wrong_namespace, "Corpus")
            .unwrap_err()
            .contains("prefix 'cfg'"));
    }
}
