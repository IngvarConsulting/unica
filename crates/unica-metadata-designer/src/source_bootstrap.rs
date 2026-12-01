//! The initial Designer files for one empty source set. All paths are relative
//! to that set. The preview owns the UUIDs and the resulting bytes.
use crate::dialect::root_version;
use unica_metadata::configuration::cf_validate_class_ids;
use unica_metadata::identifier::is_1c_identifier;
use unica_metadata::source_creation::{anchor, validate_descriptor_basename, ExternalSourceKind};
use unica_source_designer::layout::full_md_namespace_declarations;
use unica_xml_format::text::utf8_bom_bytes;
use uuid::Uuid;

mod configuration;
mod parent;
pub use parent::base_language_name;

#[derive(Debug, Clone, Copy)]
pub enum ExtensionPurpose {
    Patch,
    Customization,
    AddOn,
}

impl ExtensionPurpose {
    fn as_str(self) -> &'static str {
        match self {
            Self::Patch => "Patch",
            Self::Customization => "Customization",
            Self::AddOn => "AddOn",
        }
    }
}

pub enum SourceRoot<'a> {
    Configuration,
    Extension {
        base_configuration: &'a [u8],
        base_language: &'a [u8],
        name_prefix: &'a str,
        purpose: ExtensionPurpose,
    },
    External {
        kind: ExternalSourceKind,
        form_name: Option<&'a str>,
    },
}

type Files = Vec<(String, Vec<u8>)>;

pub fn emit(
    name: &str,
    root: SourceRoot<'_>,
    mut next_id: impl FnMut() -> Uuid,
) -> Result<Files, String> {
    if !is_1c_identifier(name) {
        return Err("Name must be a 1C identifier".to_owned());
    }
    match root {
        SourceRoot::Configuration => Ok(configuration::emit(name, &mut next_id)),
        SourceRoot::Extension {
            base_configuration,
            base_language,
            name_prefix,
            purpose,
        } => {
            if !is_1c_identifier(name_prefix) {
                return Err("NamePrefix must be a 1C identifier".to_owned());
            }
            parent::emit(
                name,
                name_prefix,
                purpose,
                base_configuration,
                base_language,
                &mut next_id,
            )
        }
        SourceRoot::External { kind, form_name } => external(name, kind, form_name, &mut next_id),
    }
}

// The 8.3.27 report dump ends its form slots at DefaultVariantForm.
const REPORT_PROPERTIES: &str = concat!(
    "\n\t\t\t<MainDataCompositionSchema/>",
    "\n\t\t\t<DefaultSettingsForm/>",
    "\n\t\t\t<AuxiliarySettingsForm/>",
    "\n\t\t\t<DefaultVariantForm/>",
    "\n\t\t\t<VariantsStorage/>",
    "\n\t\t\t<SettingsStorage/>"
);

fn external(
    name: &str,
    kind: ExternalSourceKind,
    form_name: Option<&str>,
    next_id: &mut impl FnMut() -> Uuid,
) -> Result<Files, String> {
    validate_descriptor_basename(name)?;
    let tag = anchor(kind.source_set()).as_str();
    let (class, extra) = match kind {
        ExternalSourceKind::Processor => ("c3831ec8-d8d5-4f93-8a22-f9bfae07327f", ""),
        ExternalSourceKind::Report => ("e41aff26-25cf-4bb6-b6c1-3f478a75f374", REPORT_PROPERTIES),
    };
    let (default_form, children) = match form_name {
        Some(form_name) => {
            if !is_1c_identifier(form_name) {
                return Err("Form name must be a 1C identifier".to_owned());
            }
            validate_descriptor_basename(form_name)?;
            (
                format!("<DefaultForm>{tag}.{name}.Form.{form_name}</DefaultForm>"),
                format!("<ChildObjects>\n\t\t\t<Form>{form_name}</Form>\n\t\t</ChildObjects>"),
            )
        }
        None => ("<DefaultForm/>".into(), "<ChildObjects/>".into()),
    };
    let id = next_id();
    let contained = contained_object(class, next_id());
    let type_id = next_id();
    let value_id = next_id();
    let body = format!(
        r#"	<{tag} uuid="{id}">
		<InternalInfo>
{contained}
			<xr:GeneratedType name="{tag}Object.{name}" category="Object">
				<xr:TypeId>{type_id}</xr:TypeId>
				<xr:ValueId>{value_id}</xr:ValueId>
			</xr:GeneratedType>
		</InternalInfo>
		<Properties>
			<Name>{name}</Name>
			<Synonym/>
			<Comment/>
			{default_form}
			<AuxiliaryForm/>{extra}
		</Properties>
		{children}
	</{tag}>"#
    );
    Ok(vec![(format!("{name}.xml"), descriptor(&body))])
}

fn contained_object(class: &str, id: Uuid) -> String {
    format!("\t\t\t<xr:ContainedObject>\n\t\t\t\t<xr:ClassId>{class}</xr:ClassId>\n\t\t\t\t<xr:ObjectId>{id}</xr:ObjectId>\n\t\t\t</xr:ContainedObject>")
}

fn configuration_objects(next_id: &mut impl FnMut() -> Uuid) -> String {
    cf_validate_class_ids()
        .iter()
        .map(|class| contained_object(class, next_id()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn descriptor(body: &str) -> Vec<u8> {
    let version = root_version::writable();
    let namespaces = full_md_namespace_declarations(version);
    let xml = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<MetaDataObject {namespaces} version=\"{version}\">\n{body}\n</MetaDataObject>");
    utf8_bom_bytes(&xml.replace('\n', "\r\n"))
}

#[cfg(test)]
mod tests;
