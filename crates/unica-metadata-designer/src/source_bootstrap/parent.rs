//! The extension adopts its parent's default language by the metadata UUID.
use super::{configuration_objects, descriptor, ExtensionPurpose, Files};
use crate::configuration::configuration_root_enum_is_allowed;
use crate::dialect::{self, AdoptedNode, MetadataDialect};
use crate::info_projection::{
    direct_meta_info_property, direct_text_content, meta_info_property_value_is_valid,
};
use roxmltree::{Document, Node};
use std::path::Path;
use unica_metadata::configuration::cf_validate_guid;
use unica_metadata::identifier::is_1c_identifier;
use unica_metadata::language_code::validate_language_code;
use unica_metadata::source_creation::validate_descriptor_basename;
use unica_metadata::MetaInfoPropertyValueKind;
use unica_source_designer::format_profile::{
    writable_export_formats_text, writable_platform_xml_version,
};
use unica_source_designer::owner::{
    is_configuration_extension_artifact, parse_platform_xml_document, MD_CLASSES_NS,
};
use unica_source_designer::roots::root_version_literal;
use unica_xml_format::text::escape_xml;
use uuid::Uuid;

fn document<'a>(bytes: &'a [u8], label: &str) -> Result<(Document<'a>, &'static str), String> {
    let (source, doc) =
        parse_platform_xml_document(Path::new(label), bytes).map_err(|e| e.message)?;
    let root = doc.root_element();
    let version = root_version_literal(source, root);
    let version = writable_platform_xml_version(version.as_deref())
        .filter(|_| root.has_tag_name((MD_CLASSES_NS, "MetaDataObject")))
        .ok_or_else(|| {
            format!(
                "{label} must be a Designer MetaDataObject of format {}",
                writable_export_formats_text()
            )
        })?;
    Ok((doc, version))
}

fn owner<'a, 'i>(doc: &'a Document<'i>, tag: &str) -> Result<Node<'a, 'i>, String> {
    let mut elements = doc.root_element().children().filter(Node::is_element);
    let owner = elements
        .next()
        .filter(|node| node.has_tag_name((MD_CLASSES_NS, tag)));
    owner
        .filter(|_| elements.next().is_none())
        .ok_or_else(|| format!("expected one {tag} metadata owner"))
}

fn field<'a, 'i>(node: Node<'a, 'i>, tag: &str) -> Result<Node<'a, 'i>, String> {
    direct_meta_info_property(node, node.tag_name().name(), tag)
        .map_err(|error| error.message)?
        .ok_or_else(|| format!("{} has no {tag}", node.tag_name().name()))
}

fn scalar(node: Node<'_, '_>, tag: &str) -> Result<String, String> {
    let value = field(node, tag)?;
    if !meta_info_property_value_is_valid(value, MetaInfoPropertyValueKind::String) {
        return Err(format!("invalid scalar {tag}"));
    }
    Ok(direct_text_content(value))
}

fn parent_language(cfg: Node<'_, '_>) -> Result<String, String> {
    if is_configuration_extension_artifact(cfg) {
        return Err("the selected base must be a main configuration".to_owned());
    }
    let reference = scalar(field(cfg, "Properties")?, "DefaultLanguage")?;
    let name = reference
        .strip_prefix("Language.")
        .filter(|name| is_1c_identifier(name))
        .ok_or("expected a DefaultLanguage reference to Language.<name>")?;
    validate_descriptor_basename(name)?;
    let matches = field(cfg, "ChildObjects")?
        .children()
        .filter(|n| {
            n.has_tag_name((MD_CLASSES_NS, "Language"))
                && direct_text_content(*n) == name
                && meta_info_property_value_is_valid(*n, MetaInfoPropertyValueKind::String)
        })
        .count();
    if matches != 1 {
        return Err("DefaultLanguage must identify one registered language".to_owned());
    }
    Ok(name.to_owned())
}

/// The registered metadata name for the caller's second tracked read
/// (`Languages/<name>.xml`).
pub fn base_language_name(base_configuration: &[u8]) -> Result<String, String> {
    let (doc, _) = document(base_configuration, "Configuration.xml")?;
    parent_language(owner(&doc, "Configuration")?)
}

fn enum_property(
    properties: Node<'_, '_>,
    tag: &str,
    dialect: &MetadataDialect,
) -> Result<String, String> {
    let value = scalar(properties, tag)?;
    if !configuration_root_enum_is_allowed(dialect, tag, &value) {
        return Err(format!("unsupported {tag} in the base configuration"));
    }
    Ok(value)
}

pub(super) fn emit(
    name: &str,
    name_prefix: &str,
    purpose: ExtensionPurpose,
    base_configuration: &[u8],
    base_language: &[u8],
    next_id: &mut impl FnMut() -> Uuid,
) -> Result<Files, String> {
    let (cfg, version) = document(base_configuration, "Configuration.xml")?;
    let dialect = dialect::for_version(Some(version));
    let cfg = owner(&cfg, "Configuration")?;
    let language_name = parent_language(cfg)?;
    let props = field(cfg, "Properties")?;
    let compatibility = enum_property(props, "CompatibilityMode", dialect)?;
    let interface = enum_property(props, "InterfaceCompatibilityMode", dialect)?;

    let language_path = format!("Languages/{language_name}.xml");
    let (language, language_version) = document(base_language, &language_path)?;
    if language_version != version {
        return Err(format!(
            "{language_path} uses Designer format {language_version}, expected {version} from Configuration.xml"
        ));
    }
    let language = owner(&language, "Language")?;
    let props = field(language, "Properties")?;
    if props.children().any(|node| {
        node.has_tag_name((MD_CLASSES_NS, "ObjectBelonging"))
            || node.has_tag_name((MD_CLASSES_NS, "ExtendedConfigurationObject"))
    }) {
        return Err("the selected language must belong to the main configuration".to_owned());
    }
    if scalar(props, "Name")? != language_name {
        return Err("the language descriptor does not match DefaultLanguage".to_owned());
    }
    let base_uuid = language
        .attribute("uuid")
        .filter(|id| cf_validate_guid(id) && *id != crate::extension::CFE_PATCH_NIL_UUID)
        .ok_or("the base language requires a non-nil metadata UUID")?;
    let code = scalar(props, "LanguageCode")?;
    validate_language_code(&code)?;
    let code = escape_xml(&code).replace('\r', "&#13;");

    let id = next_id();
    let contained = configuration_objects(next_id);
    let purpose = purpose.as_str();
    let layout = &dialect.extension_bootstrap;
    let after_purpose = layout
        .after_purpose
        .map_or_else(String::new, |property| format!("\n\t\t\t{property}"));
    let after_keep_mapping = layout.after_keep_mapping;
    let after_version = layout.after_version;
    let body = format!(
        r#"	<Configuration uuid="{id}">
		<InternalInfo>
{contained}
		</InternalInfo>
		<Properties>
			<ObjectBelonging>Adopted</ObjectBelonging>
			<Name>{name}</Name>
			<Synonym>
				<v8:item>
					<v8:lang>{code}</v8:lang>
					<v8:content>{name}</v8:content>
				</v8:item>
			</Synonym>
			<Comment/>
			<ConfigurationExtensionPurpose>{purpose}</ConfigurationExtensionPurpose>{after_purpose}
			<KeepMappingToExtendedConfigurationObjectsByIDs>true</KeepMappingToExtendedConfigurationObjectsByIDs>{after_keep_mapping}
			<NamePrefix>{name_prefix}</NamePrefix>
			<ConfigurationExtensionCompatibilityMode>{compatibility}</ConfigurationExtensionCompatibilityMode>
			<DefaultRunMode>ManagedApplication</DefaultRunMode>
			<UsePurposes>
				<v8:Value xsi:type="app:ApplicationUsePurpose">PlatformApplication</v8:Value>
			</UsePurposes>
			<ScriptVariant>Russian</ScriptVariant>
			<DefaultRoles/>
			<Vendor/>
			<Version/>{after_version}
			<DefaultLanguage>Language.{language_name}</DefaultLanguage>
			<BriefInformation/>
			<DetailedInformation/>
			<Copyright/>
			<VendorInformationAddress/>
			<ConfigurationInformationAddress/>
			<InterfaceCompatibilityMode>{interface}</InterfaceCompatibilityMode>
		</Properties>
		<ChildObjects>
			<Language>{language_name}</Language>
		</ChildObjects>
	</Configuration>"#
    );
    let id = next_id();
    let adopted_properties: String = (dialect.adopted_properties)(AdoptedNode::Object)
        .iter()
        .map(|property| format!("\n\t\t\t{property}"))
        .collect();
    let borrowed = format!(
        r#"	<Language uuid="{id}">
		<InternalInfo/>
		<Properties>
			<ObjectBelonging>Adopted</ObjectBelonging>
			<Name>{language_name}</Name>
			<Comment/>
			<ExtendedConfigurationObject>{base_uuid}</ExtendedConfigurationObject>{adopted_properties}
			<LanguageCode>{code}</LanguageCode>
		</Properties>
	</Language>"#
    );
    Ok(vec![
        ("Configuration.xml".to_owned(), descriptor(&body, version)),
        (language_path, descriptor(&borrowed, version)),
    ])
}
