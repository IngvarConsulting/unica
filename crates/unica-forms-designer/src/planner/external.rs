use super::{form_owner_child, form_owner_text, FORM_OWNER_MD_NS};
use crate::codec::{
    parse_form_attributes_xml, validate_form_image_with_context, FormValidationContext,
};
use roxmltree::Document;
use std::path::Path;
use unica_source_contract::{format_identity::PlatformLine, SourceSetKind};
use unica_source_designer::external_artifact::ExternalArtifactBinding;
use unica_source_designer::owner::prove_already_read_source_set_owner;
use unica_source_designer::roots::root_version_literal;

pub(super) fn default_form(text: &str, owner_kind: &str) -> Result<Option<String>, String> {
    let doc = Document::parse(text).map_err(|error| error.to_string())?;
    let owner = form_owner_child(doc.root_element(), owner_kind)?
        .ok_or("the external source has no form owner")?;
    let properties = form_owner_child(owner, "Properties")?
        .ok_or("the external form owner has no Properties")?;
    Ok(form_owner_child(properties, "DefaultForm")?.map(form_owner_text))
}

pub(super) fn validate_registration(
    text: &str,
    binding: &ExternalArtifactBinding,
    source_kind: SourceSetKind,
    forms: &[(String, String)],
    default_before: Option<&str>,
) -> Result<(), String> {
    let evidence =
        prove_already_read_source_set_owner(binding.descriptor(), text.as_bytes(), source_kind)
            .map_err(|error| error.message)?;
    if evidence.artifact_name() != Some(binding.name())
        || evidence.version() != binding.version()
        || forms
            .iter()
            .any(|(name, _)| !evidence.registers("Form", name))
    {
        return Err("the external descriptor does not register the planned forms".into());
    }
    let actual = default_form(text, binding.kind())?;
    let expected = default_before.map(|previous| match forms.first() {
        Some((name, _)) if previous.trim().is_empty() => {
            format!("{}.{}.Form.{name}", binding.kind(), binding.name())
        }
        _ => previous.to_string(),
    });
    if actual != expected {
        return Err("the external descriptor does not preserve the planned DefaultForm".into());
    }
    Ok(())
}

pub fn validate_descriptor(xml: &str, name: &str, version: &str) -> Result<(), String> {
    let doc = Document::parse(xml).map_err(|error| error.to_string())?;
    let root = doc.root_element();
    let mut children = root.children().filter(roxmltree::Node::is_element);
    let form = children
        .next()
        .ok_or("the form descriptor lacks its Form element")?;
    let properties = form_owner_child(form, "Properties")?.ok_or("missing form Properties")?;
    let scalar = |field| -> Result<String, String> {
        let value =
            form_owner_child(properties, field)?.ok_or_else(|| format!("missing form {field}"))?;
        if value.children().any(|child| child.is_element()) {
            return Err(format!("invalid form {field}"));
        }
        Ok(form_owner_text(value))
    };
    if !root.has_tag_name((FORM_OWNER_MD_NS, "MetaDataObject"))
        || root_version_literal(xml, root).as_deref() != Some(version)
        || children.next().is_some()
        || !form.has_tag_name((FORM_OWNER_MD_NS, "Form"))
        || scalar("Name")?.trim() != name
        || scalar("FormType")?.trim() != "Managed"
    {
        return Err("the form descriptor does not identify the planned managed form".into());
    }
    Ok(())
}

pub(super) fn validate_body(
    path: &Path,
    body: &str,
    module: &str,
    binding: &ExternalArtifactBinding,
    source_kind: SourceSetKind,
    platform_line: Option<PlatformLine>,
) -> Result<(), String> {
    let attributes = parse_form_attributes_xml(body)?;
    let mut main = attributes
        .iter()
        .filter(|attribute| attribute.is_main == Some(true));
    let type_name = format!("{}Object.{}", binding.kind(), binding.name());
    if main
        .next()
        .and_then(|attribute| attribute.type_name.as_deref())
        != Some(type_name.as_str())
        || main.next().is_some()
    {
        return Err(format!(
            "the form must have one main attribute of type {type_name}"
        ));
    }
    let owner = unica_metadata::source_creation::anchor(source_kind);
    let (ok, _, _, errors, _) = validate_form_image_with_context(
        &serde_json::Map::new(),
        path,
        body,
        FormValidationContext {
            config_context: false,
            metadata_owner: Some(owner),
            module: Some(module),
            platform_line,
        },
    )?;
    if !ok {
        return Err(errors.join(", "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{form_add_content_xml, form_add_metadata_xml, form_add_module_bsl};
    use unica_source_contract::format_identity::{
        INITIAL_DESIGNER_FORMAT, INITIAL_DESIGNER_PROFILE,
    };

    const REPORT: &str = include_str!("../../../../tests/fixtures/formats/platform_xml/2.20/external_artifacts/erf/SyntheticReport.xml");
    const KIND: SourceSetKind = SourceSetKind::ExternalReport;

    fn report_binding() -> ExternalArtifactBinding {
        ExternalArtifactBinding::from_descriptor(KIND, Path::new("alias.xml"), REPORT.as_bytes())
            .unwrap()
            .unwrap()
    }

    /// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
    #[test]
    fn external_form_preview_requires_the_planned_default_registration() {
        let binding = report_binding();
        let forms = [("Auxiliary".to_string(), "Object".to_string())];
        let default = "ExternalReport.SyntheticReport.Form.Main";
        let verify =
            |text: &str| validate_registration(text, &binding, KIND, &forms, Some(default));
        assert!(verify(REPORT).is_ok());
        assert!(verify(&REPORT.replace("<Form>Auxiliary</Form>", "<Form>Other</Form>")).is_err());
        assert!(
            verify(&REPORT.replace(default, "ExternalReport.SyntheticReport.Form.Auxiliary"))
                .is_err()
        );
    }

    /// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
    #[test]
    fn external_form_preview_requires_a_matching_managed_descriptor() {
        let descriptor = form_add_metadata_xml(
            "Main",
            "Main",
            "ExternalReport",
            INITIAL_DESIGNER_FORMAT,
            "08b99f55-40ac-45ee-80e8-e50f17eaf922",
            "ru",
        );
        let verify = |text: &str| validate_descriptor(text, "Main", INITIAL_DESIGNER_FORMAT);
        assert!(verify(&descriptor).is_ok());
        assert!(verify(&descriptor.replace("<Name>Main</Name>", "<Name>Other</Name>")).is_err());
        assert!(verify(&descriptor.replace(
            "<FormType>Managed</FormType>",
            "<FormType>Ordinary</FormType>"
        ))
        .is_err());
    }

    /// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
    #[test]
    fn external_form_preview_checks_the_owner_and_type_namespace() {
        let binding = report_binding();
        let body = form_add_content_xml(
            binding.kind(),
            binding.name(),
            "Object",
            INITIAL_DESIGNER_FORMAT,
        )
        .unwrap();
        let verify = |text: &str| {
            validate_body(
                Path::new("alias/Forms/Main/Ext/Form.xml"),
                text,
                form_add_module_bsl(),
                &binding,
                KIND,
                INITIAL_DESIGNER_PROFILE.semantic_line(),
            )
        };
        assert!(verify(&body).is_ok());
        assert!(verify(&body.replace(
            "cfg:ExternalReportObject.SyntheticReport",
            "cfg:ExternalReportObject.Other"
        ))
        .is_err());
        assert!(verify(&body.replace(
            "http://v8.1c.ru/8.1/data/enterprise/current-config",
            "urn:other"
        ))
        .is_err());
    }
}
