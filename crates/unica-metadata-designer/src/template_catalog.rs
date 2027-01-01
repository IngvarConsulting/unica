//! Platform metadata descriptor templates and lazy prerequisite discovery.
use super::layout::creatable_layout;
use roxmltree::Document;
use std::path::{Path, PathBuf};
use unica_address::source_target::{MetadataAddress, SourceTarget, TargetKind};
use unica_bsl_parser::{first_exported_bsl_procedure, BslProcedureRequirement};

use unica_metadata::{CreatableKind, MetaDiagnostic, MetaDiagnosticCode, MetadataKind};

pub struct MetadataTemplateSource<'a, G> {
    pub source_root: &'a Path,
    pub owner_path: &'a Path,
    pub owner_preimage: &'a [u8],
    pub format_version: &'a str,
    pub reader: &'a dyn MetadataTemplateRead<Guard = G>,
    pub fresh_uuid: fn() -> String,
}
pub struct MetadataModuleResolution<G> {
    pub target_kind: TargetKind,
    pub handle: G,
}
pub struct MetadataModuleEvidence {
    pub source_root: PathBuf,
    pub registration_path: PathBuf,
    pub target_path: PathBuf,
}
/// Retains the original resolve → kind → resource-evidence → file-read phases.
/// The port exposes no source mutation or publication operation.
pub trait MetadataTemplateRead {
    type Guard;
    fn resolve_module(
        &self,
        target: &SourceTarget,
    ) -> Option<MetadataModuleResolution<Self::Guard>>;
    fn resource_evidence(&self, guard: &Self::Guard) -> Option<MetadataModuleEvidence>;
    fn read_relative_regular_file(
        &self,
        relative: &Path,
    ) -> Result<Vec<u8>, crate::resource_plan::MetadataReadFailure>;
}
#[derive(Debug, Clone, Default)]
pub struct MetadataTemplateOperationOverrides {
    pub source: bool,
    pub handler: bool,
    pub creation_method: Option<String>,
    /// Canonical apply fills the binding in the same proposal before publication.
    pub explicit_subscription_binding: bool,
    /// The `LanguageCode` of every language of the staged image. A batch
    /// passes it so a new language skips the codes an earlier operation
    /// took; without it the template reads the languages on disk.
    pub language_codes: Option<Vec<String>>,
    /// Read from the staged configuration for a batch that emits template BSL.
    pub script_variant: Option<unica_source_contract::ScriptVariant>,
    pub creation_type: Option<unica_metadata::MetadataType>,
    pub creation_namespace: Option<String>,
}

pub struct MetadataPostImage<G = ()> {
    pub metadata_path: MetadataAddress,
    pub files: Vec<MetadataTemplateFile<G>>,
}

pub struct MetadataTemplateFile<G = ()> {
    pub role: MetadataTemplateFileRole,
    pub mode: MetadataTemplateFileMode,
    pub relative_path: PathBuf,
    pub bytes: Vec<u8>,
    pub preimage: Option<Vec<u8>>,
    pub guard_handle: Option<G>,
    /// How a `Replace` dependency derives `bytes` from its image. A batch
    /// re-derives it from the image an earlier operation already staged
    /// instead of overwriting that operation with the on-disk derivation.
    pub edit: Option<MetadataDependencyEdit>,
}

/// The one change a new object makes to an existing prerequisite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataDependencyEdit {
    /// The registrar document lists the new register in `RegisterRecords`.
    AddRegisterRecord(String),
}

impl MetadataDependencyEdit {
    pub fn apply(&self, image: &[u8]) -> Result<Vec<u8>, String> {
        match self {
            Self::AddRegisterRecord(register) => add_document_register_record(image, register),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataTemplateFileRole {
    Descriptor,
    Module,
    AuxiliaryXml(unica_metadata::validation_subject::MetadataAuxiliaryXmlKind),
    Dependency(MetadataAddress),
    DependencyModule(MetadataAddress),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataTemplateFileMode {
    Create,
    Guard,
    Replace,
}

pub struct MinimalTemplateContext<G = ()> {
    pub chart_of_accounts: Option<String>,
    pub chart_of_calculation_types: Option<String>,
    pub task: Option<String>,
    pub registered_documents: Vec<String>,
    pub method_name: Option<String>,
    pub event_source: Option<String>,
    pub event_handler: Option<String>,
    pub event: Option<&'static str>,
    pub dependencies: Vec<MetadataTemplateFile<G>>,
    /// `LanguageCode` of the source set's default language.
    pub language: String,
    /// `LanguageCode` of a new language: the first free numbered code.
    pub new_language_code: Option<String>,
}

impl<G> MinimalTemplateContext<G> {
    /// The context of a kind whose template reads nothing from the source set.
    fn without_dependencies(language: &str) -> Self {
        Self {
            language: language.to_string(),
            chart_of_accounts: None,
            task: None,
            registered_documents: Vec::new(),
            chart_of_calculation_types: None,
            method_name: None,
            event_source: None,
            event_handler: None,
            event: Some("BeforeWrite"),
            dependencies: Vec::new(),
            new_language_code: None,
        }
    }

    fn from_source(
        source: &MetadataTemplateSource<'_, G>,
        kind: MetadataKind,
        new_name: &str,
        overrides: MetadataTemplateOperationOverrides,
        source_set: &str,
        language: &str,
    ) -> Result<Self, unica_metadata::request::MetaFailure> {
        let mut context = Self::without_dependencies(language);
        match kind {
            MetadataKind::AccumulationRegister => {
                context.dependencies.push(registrar_dependency(
                    source,
                    &format!("AccumulationRegister.{new_name}"),
                    kind,
                )?);
            }
            MetadataKind::BusinessProcess => {
                let task = required_registered_name(source, "Task", kind)?;
                context.task = Some(format!("Task.{task}"));
                context.dependencies.push(read_dependency(
                    source,
                    "Task",
                    &task,
                    MetadataTemplateFileMode::Guard,
                    None,
                )?);
            }
            MetadataKind::DocumentJournal => {
                let document = required_registered_name(source, "Document", kind)?;
                context
                    .registered_documents
                    .push(format!("Document.{document}"));
                context.dependencies.push(read_dependency(
                    source,
                    "Document",
                    &document,
                    MetadataTemplateFileMode::Guard,
                    None,
                )?);
            }
            MetadataKind::AccountingRegister => {
                let chart = required_registered_name(source, "ChartOfAccounts", kind)?;
                context.chart_of_accounts = Some(format!("ChartOfAccounts.{chart}"));
                context.dependencies.push(read_dependency(
                    source,
                    "ChartOfAccounts",
                    &chart,
                    MetadataTemplateFileMode::Guard,
                    None,
                )?);
                context.dependencies.push(registrar_dependency(
                    source,
                    &format!("AccountingRegister.{new_name}"),
                    kind,
                )?);
            }
            MetadataKind::CalculationRegister => {
                let chart = required_registered_name(source, "ChartOfCalculationTypes", kind)?;
                context.chart_of_calculation_types =
                    Some(format!("ChartOfCalculationTypes.{chart}"));
                context.dependencies.push(read_dependency(
                    source,
                    "ChartOfCalculationTypes",
                    &chart,
                    MetadataTemplateFileMode::Guard,
                    None,
                )?);
                context.dependencies.push(registrar_dependency(
                    source,
                    &format!("CalculationRegister.{new_name}"),
                    kind,
                )?);
            }
            MetadataKind::ScheduledJob if overrides.creation_method.is_some() => {
                context.method_name = overrides.creation_method;
            }
            MetadataKind::ScheduledJob => {
                let (module, method, module_guard) = required_common_module_method(
                    source,
                    source_set,
                    kind,
                    BslProcedureRequirement::CallableWithoutArguments,
                )?;
                context.method_name = Some(format!("CommonModule.{module}.{method}"));
                context.dependencies.push(read_dependency(
                    source,
                    "CommonModule",
                    &module,
                    MetadataTemplateFileMode::Guard,
                    None,
                )?);
                context.dependencies.push(module_guard);
            }
            MetadataKind::EventSubscription if overrides.explicit_subscription_binding => {
                context.event = None;
            }
            MetadataKind::EventSubscription => {
                if !overrides.handler {
                    let (module, method, module_guard) = required_common_module_method(
                        source,
                        source_set,
                        kind,
                        BslProcedureRequirement::ExactArity(2),
                    )?;
                    context.event_handler = Some(format!("CommonModule.{module}.{method}"));
                    context.dependencies.push(read_dependency(
                        source,
                        "CommonModule",
                        &module,
                        MetadataTemplateFileMode::Guard,
                        None,
                    )?);
                    context.dependencies.push(module_guard);
                }
                if !overrides.source {
                    let catalog = required_registered_name(source, "Catalog", kind)?;
                    context.event_source = Some(format!("CatalogObject.{catalog}"));
                    context.dependencies.push(read_dependency(
                        source,
                        "Catalog",
                        &catalog,
                        MetadataTemplateFileMode::Guard,
                        None,
                    )?);
                }
            }
            _ => {}
        }
        Ok(context)
    }
}

pub fn required_common_module_method<G>(
    source: &MetadataTemplateSource<'_, G>,
    source_set: &str,
    requested: MetadataKind,
    requirement: BslProcedureRequirement,
) -> Result<(String, String, MetadataTemplateFile<G>), unica_metadata::request::MetaFailure> {
    for module in registered_names(source.owner_preimage, "CommonModule") {
        let relative_path = PathBuf::from("CommonModules")
            .join(&module)
            .join("Ext/Module.bsl");
        let Ok(module_address) =
            MetadataAddress::parse_logical(&format!("CommonModule.{module}.Module"))
        else {
            continue;
        };
        let target = SourceTarget {
            source_set: source_set.to_string(),
            metadata_path: Some(module_address),
        };
        let Some(resolution) = source.reader.resolve_module(&target) else {
            continue;
        };
        if resolution.target_kind != TargetKind::Module {
            continue;
        }
        let Some(evidence) = source.reader.resource_evidence(&resolution.handle) else {
            continue;
        };
        if evidence.source_root != source.source_root
            || evidence.registration_path != source.owner_path
            || evidence.target_path != source.source_root.join(&relative_path)
        {
            continue;
        }
        let Ok(bytes) = source.reader.read_relative_regular_file(&relative_path) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let Ok(Some(method)) =
            first_exported_bsl_procedure(text.trim_start_matches('\u{feff}'), requirement)
        else {
            continue;
        };
        let module_target = MetadataAddress::parse_logical(&format!("CommonModule.{module}"))
            .expect("registered common module has a canonical logical address");
        return Ok((
            module,
            method,
            MetadataTemplateFile {
                role: MetadataTemplateFileRole::DependencyModule(module_target),
                mode: MetadataTemplateFileMode::Guard,
                relative_path,
                bytes: bytes.clone(),
                preimage: Some(bytes),
                guard_handle: Some(resolution.handle),
                edit: None,
            },
        ));
    }
    let signature = match requirement {
        BslProcedureRequirement::ExactArity(count) => format!("with exactly {count} parameters"),
        BslProcedureRequirement::CallableWithoutArguments => {
            "callable without arguments (every parameter must have a default value)".to_string()
        }
    };
    Err(MetaDiagnostic::error(
        MetaDiagnosticCode::CapabilityUnavailable,
        format!(
            "sourceSet does not contain an exported common-module procedure {signature} required by {}",
            requested.as_str()
        ),
    )
    .into())
}

pub fn required_registered_name<G>(
    source: &MetadataTemplateSource<'_, G>,
    tag: &str,
    requested: MetadataKind,
) -> Result<String, unica_metadata::request::MetaFailure> {
    registered_names(source.owner_preimage, tag)
        .into_iter()
        .next()
        .ok_or_else(|| {
            MetaDiagnostic::error(
                MetaDiagnosticCode::CapabilityUnavailable,
                format!(
                    "sourceSet does not contain the {tag} prerequisite required by {}",
                    requested.as_str()
                ),
            )
            .into()
        })
}

pub fn registered_names(owner: &[u8], tag: &str) -> Vec<String> {
    let Ok(xml) = std::str::from_utf8(owner) else {
        return Vec::new();
    };
    let Ok(document) = Document::parse(xml.trim_start_matches('\u{feff}')) else {
        return Vec::new();
    };
    document
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == tag)
        .filter_map(|node| node.text().map(str::trim))
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

pub fn read_dependency<G>(
    source: &MetadataTemplateSource<'_, G>,
    tag: &str,
    name: &str,
    mode: MetadataTemplateFileMode,
    edit: Option<MetadataDependencyEdit>,
) -> Result<MetadataTemplateFile<G>, unica_metadata::request::MetaFailure> {
    let layout = unica_source_designer::layout::metadata_kind(tag).ok_or_else(|| {
        unica_metadata::request::MetaFailure::from(MetaDiagnostic::error(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata prerequisite layout is unavailable",
        ))
    })?;
    let relative_path = PathBuf::from(layout.directory).join(format!("{name}.xml"));
    let preimage = source
        .reader
        .read_relative_regular_file(&relative_path)
        .map_err(|_| {
            unica_metadata::request::MetaFailure::from(MetaDiagnostic::error(
                MetaDiagnosticCode::ProviderUnavailable,
                format!("metadata prerequisite `{tag}.{name}` image is unavailable"),
            ))
        })?;
    let target = MetadataAddress::parse_logical(&format!("{tag}.{name}")).map_err(|_| {
        unica_metadata::request::MetaFailure::from(MetaDiagnostic::error(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata prerequisite identity is invalid",
        ))
    })?;
    let bytes = match &edit {
        Some(edit) => edit.apply(&preimage).map_err(|_| {
            unica_metadata::request::MetaFailure::from(MetaDiagnostic::error(
                MetaDiagnosticCode::ProviderUnavailable,
                "registrar document image cannot accept the mandatory register relation",
            ))
        })?,
        None => preimage.clone(),
    };
    Ok(MetadataTemplateFile {
        role: MetadataTemplateFileRole::Dependency(target),
        mode,
        relative_path,
        bytes,
        preimage: Some(preimage),
        guard_handle: None,
        edit,
    })
}

pub fn registrar_dependency<G>(
    source: &MetadataTemplateSource<'_, G>,
    register: &str,
    requested: MetadataKind,
) -> Result<MetadataTemplateFile<G>, unica_metadata::request::MetaFailure> {
    let document = required_registered_name(source, "Document", requested)?;
    read_dependency(
        source,
        "Document",
        &document,
        MetadataTemplateFileMode::Replace,
        Some(MetadataDependencyEdit::AddRegisterRecord(
            register.to_string(),
        )),
    )
}

pub fn add_document_register_record(bytes: &[u8], register: &str) -> Result<Vec<u8>, String> {
    let has_bom = bytes.starts_with(b"\xef\xbb\xbf");
    let source = std::str::from_utf8(bytes)
        .map_err(|_| "document is not UTF-8".to_string())?
        .trim_start_matches('\u{feff}');
    // The record is written in the default-namespace spelling; a prefixed
    // document gets its prefix back below.
    let (normalized, form) = unica_xml_format::prefix_form::PrefixForm::normalize(source)?;
    let source = normalized.as_str();
    let escaped = unica_xml_format::text::escape_xml(register);
    let item = format!("<xr:Item xsi:type=\"xr:MDObjectRef\">{escaped}</xr:Item>");
    let empty = ["<RegisterRecords/>", "<RegisterRecords />"]
        .into_iter()
        .find(|tag| source.contains(tag));
    let updated = if let Some(tag) = empty {
        // 8.3.27 writes the first record on its own line, one level deeper
        // than an empty property that stands on its own line.
        let start = source.find(tag).expect("the empty tag was found");
        let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
        let indentation = &source[line_start..start];
        let rest = &source[start + tag.len()..];
        let rest = &rest[..rest.find(['\r', '\n']).unwrap_or(rest.len())];
        let replacement = if line_start > 0
            && indentation.bytes().all(|byte| matches!(byte, b' ' | b'\t'))
            && rest.trim().is_empty()
        {
            let ending = if source[..line_start].ends_with("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            format!(
                "<RegisterRecords>{ending}{indentation}\t{item}{ending}{indentation}</RegisterRecords>"
            )
        } else {
            format!("<RegisterRecords>{item}</RegisterRecords>")
        };
        source.replacen(tag, &replacement, 1)
    } else if let Some(end) = source.find("</RegisterRecords>") {
        let mut updated = source.to_string();
        let line_start = source[..end].rfind('\n').map_or(0, |index| index + 1);
        let indentation = &source[line_start..end];
        if line_start > 0 && indentation.bytes().all(|byte| matches!(byte, b' ' | b'\t')) {
            // A closing tag on its own line: the record takes its own line
            // before it, as the 8.3.27 export lists every record.
            let ending = if source[..line_start].ends_with("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            updated.insert_str(line_start, &format!("{indentation}\t{item}{ending}"));
        } else {
            updated.insert_str(end, &item);
        }
        updated
    } else {
        return Err("document has no RegisterRecords property".to_string());
    };
    let updated = form.restore(&updated)?;
    let mut output = Vec::new();
    if has_bom {
        output.extend_from_slice(b"\xef\xbb\xbf");
    }
    output.extend_from_slice(updated.as_bytes());
    Ok(output)
}

/// The `uuid` of the metadata object a descriptor declares.
pub fn descriptor_object_uuid(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes)
        .ok()?
        .trim_start_matches('\u{feff}');
    let document = Document::parse(text).ok()?;
    document
        .root_element()
        .children()
        .find(|node| node.is_element())?
        .attribute("uuid")
        .map(str::to_ascii_lowercase)
}

/// Moves the record of `register`, each record on its own line, before the
/// first record whose register UUID is greater, as 8.3.27 orders them. Records
/// whose UUID is unknown are not compared; nothing moves when the new
/// register's UUID is unknown or the layout is not one record per line.
pub fn place_register_record(
    bytes: &[u8],
    register: &str,
    uuid_of: &mut dyn FnMut(&str) -> Option<String>,
) -> Option<Vec<u8>> {
    let (bom, text) = match bytes.strip_prefix(b"\xef\xbb\xbf") {
        Some(text) => (&b"\xef\xbb\xbf"[..], text),
        None => (&b""[..], bytes),
    };
    let text = std::str::from_utf8(text).ok()?;
    let open = text.find("<RegisterRecords>")? + "<RegisterRecords>".len();
    let close = open + text[open..].find("</RegisterRecords>")?;
    // One record per line: (line range, reference).
    let mut lines = Vec::new();
    let mut cursor = open;
    for line in text[open..close].split_inclusive('\n') {
        let range = cursor..cursor + line.len();
        cursor = range.end;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let reference = trimmed
            .strip_prefix("<xr:Item xsi:type=\"xr:MDObjectRef\">")?
            .strip_suffix("</xr:Item>")?;
        lines.push((range, reference.to_string()));
    }
    // The first record must begin its own line; a record on the opening
    // tag's line has no per-record layout to keep.
    let first = lines.first()?.0.clone();
    let first_record = first.start + (text[first.clone()].len() - text[first].trim_start().len());
    if !text[open..first_record].contains('\n') {
        return None;
    }
    // The record just added is the last one with this reference.
    let own = lines
        .iter()
        .rposition(|(_, reference)| *reference == unica_xml_format::text::escape_xml(register))?;
    let new_uuid = uuid_of(register)?;
    let target = lines
        .iter()
        .enumerate()
        .find_map(|(index, (_, reference))| {
            (index != own
                && uuid_of(&unica_xml_format::text::unescape_xml(reference))
                    .is_some_and(|uuid| uuid > new_uuid))
            .then_some(index)
        });
    let target = target.unwrap_or(lines.len());
    if target == own || target == own + 1 {
        return None;
    }
    let moved = text[lines[own].0.clone()].to_string();
    let mut updated = text.to_string();
    let insert_at = lines
        .get(target)
        .map_or(lines.last()?.0.end, |(range, _)| range.start);
    if insert_at > lines[own].0.start {
        updated.insert_str(insert_at, &moved);
        updated.replace_range(lines[own].0.clone(), "");
    } else {
        updated.replace_range(lines[own].0.clone(), "");
        updated.insert_str(insert_at, &moved);
    }
    let mut output = bom.to_vec();
    output.extend_from_slice(updated.as_bytes());
    Some(output)
}

/// The code the Configurator gives a new language: the prefix and the first
/// `N` from 1 that no language of the set uses.
fn first_free_language_code(prefix: &str, codes: &[String]) -> String {
    (1usize..)
        .map(|number| format!("{prefix}{number}"))
        .find(|code| {
            !codes
                .iter()
                .any(|used| crate::language_code::same(used, code))
        })
        .expect("a free numbered code")
}

pub fn template_failure(
    target: &MetadataAddress,
    message: String,
) -> unica_metadata::request::MetaFailure {
    MetaDiagnostic::error(MetaDiagnosticCode::ProviderUnavailable, message)
        .with_metadata_path(target.clone())
        .into()
}

/// The empty Package.bin emitted on supported Designer profiles.
pub(crate) fn empty_xdto_package(namespace: &str) -> Vec<u8> {
    let namespace = unica_xml_format::text::escape_xml(namespace);
    let text = format!(
        concat!(
            "<package xmlns=\"http://v8.1c.ru/8.1/xdto\" ",
            "xmlns:xs=\"http://www.w3.org/2001/XMLSchema\" ",
            "xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" ",
            "targetNamespace=\"{namespace}\">\r\n",
            "</package>\r\n",
        ),
        namespace = namespace,
    );
    with_utf8_bom(text.as_bytes())
}

pub fn with_utf8_bom(bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(3 + bytes.len());
    output.extend_from_slice(b"\xef\xbb\xbf");
    output.extend_from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes));
    output
}

pub fn minimal_module_files(kind: MetadataKind) -> &'static [&'static str] {
    match kind {
        MetadataKind::Catalog
        | MetadataKind::Document
        | MetadataKind::ChartOfAccounts
        | MetadataKind::ChartOfCharacteristicTypes
        | MetadataKind::ChartOfCalculationTypes
        | MetadataKind::BusinessProcess
        | MetadataKind::Task
        | MetadataKind::ExchangePlan => &["ObjectModule.bsl"],
        MetadataKind::Enum => &["ManagerModule.bsl"],
        MetadataKind::Constant => &["ManagerModule.bsl", "ValueManagerModule.bsl"],
        MetadataKind::InformationRegister
        | MetadataKind::AccumulationRegister
        | MetadataKind::AccountingRegister
        | MetadataKind::CalculationRegister => &["RecordSetModule.bsl"],
        MetadataKind::Report | MetadataKind::DataProcessor => {
            &["ObjectModule.bsl", "ManagerModule.bsl"]
        }
        MetadataKind::CommonModule | MetadataKind::HTTPService | MetadataKind::WebService => {
            &["Module.bsl"]
        }
        MetadataKind::ScheduledJob
        | MetadataKind::EventSubscription
        | MetadataKind::DocumentJournal
        | MetadataKind::DefinedType
        | MetadataKind::CommandGroup => &[],
    }
}

pub fn minimal_auxiliary_files(
    kind: MetadataKind,
    format_version: &str,
) -> Vec<(
    &'static str,
    unica_metadata::validation_subject::MetadataAuxiliaryXmlKind,
    String,
)> {
    match kind {
        MetadataKind::ExchangePlan => vec![(
            "Content.xml",
            unica_metadata::validation_subject::MetadataAuxiliaryXmlKind::ExchangePlanContent,
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<ExchangePlanContent xmlns=\"http://v8.1c.ru/8.3/xcf/extrnprops\" xmlns:xr=\"http://v8.1c.ru/8.3/xcf/readable\" xmlns:xs=\"http://www.w3.org/2001/XMLSchema\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" version=\"{format_version}\"/>\r\n"
            ),
        )],
        MetadataKind::BusinessProcess => vec![(
            "Flowchart.xml",
            unica_metadata::validation_subject::MetadataAuxiliaryXmlKind::BusinessProcessFlowchart,
            unica_source_designer::layout::declare_format_namespaces(format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n\
<GraphicalSchema xmlns=\"http://v8.1c.ru/8.3/xcf/scheme\" xmlns:sch=\"http://v8.1c.ru/8.2/data/graphscheme\" xmlns:style=\"http://v8.1c.ru/8.1/data/ui/style\" xmlns:v8=\"http://v8.1c.ru/8.1/data/core\" xmlns:v8ui=\"http://v8.1c.ru/8.1/data/ui\" xmlns:web=\"http://v8.1c.ru/8.1/data/ui/colors/web\" xmlns:win=\"http://v8.1c.ru/8.1/data/ui/colors/windows\" xmlns:xs=\"http://www.w3.org/2001/XMLSchema\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" version=\"{format_version}\">\r\n\
\t<BackColor>style:FieldBackColor</BackColor>\r\n\
\t<GridEnabled>true</GridEnabled>\r\n\
\t<DrawGridMode>Lines</DrawGridMode>\r\n\
\t<GridHorizontalStep>20</GridHorizontalStep>\r\n\
\t<GridVerticalStep>20</GridVerticalStep>\r\n\
\t<PrintParameters>\r\n\
\t\t<TopMargin>10</TopMargin>\r\n\
\t\t<LeftMargin>10</LeftMargin>\r\n\
\t\t<BottomMargin>10</BottomMargin>\r\n\
\t\t<RightMargin>10</RightMargin>\r\n\
\t\t<BlackAndWhite>false</BlackAndWhite>\r\n\
\t\t<FitPageMode>Auto</FitPageMode>\r\n\
\t</PrintParameters>\r\n\
\t<Items/>\r\n\
</GraphicalSchema>\r\n"
            ), format_version),
        )],
        _ => Vec::new(),
    }
}

pub struct MetaTemplateDefinition {
    chart_of_accounts: Option<String>,
    chart_of_calculation_types: Option<String>,
    task: Option<String>,
    registered_documents: Vec<String>,
    method_name: Option<String>,
    sources: Vec<String>,
    handler: Option<String>,
    event: Option<&'static str>,
    language: String,
}

pub fn emit_meta_catalog_xml(
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    format_version: &str,
    fresh_uuid: fn() -> String,
) -> Result<(String, String), String> {
    let mut next_uuid = fresh_uuid;
    let obj_uuid = next_uuid();
    let synonym = split_meta_camel_case(obj_name);

    let mut lines = Vec::<String>::new();
    lines.push("<?xml version=\"1.0\" encoding=\"UTF-8\"?>".to_string());
    lines.push(format!(
        "<MetaDataObject {} version=\"{}\">",
        meta_xmlns_decl(format_version),
        unica_xml_format::text::escape_xml(format_version)
    ));
    lines.push(format!("\t<Catalog uuid=\"{obj_uuid}\">"));
    emit_meta_internal_info(&mut lines, "\t\t", "Catalog", obj_name, &mut next_uuid);
    lines.push("\t\t<Properties>".to_string());
    emit_meta_catalog_properties(&mut lines, "\t\t\t", defn, obj_name, &synonym);
    lines.push("\t\t</Properties>".to_string());

    lines.push("\t\t<ChildObjects/>".to_string());

    lines.push("\t</Catalog>".to_string());
    lines.push("</MetaDataObject>".to_string());
    Ok((lines.join("\r\n"), obj_uuid))
}

pub fn minimal_metadata_xml<G>(
    kind: CreatableKind,
    obj_name: &str,
    format_version: &str,
    context: &MinimalTemplateContext<G>,
    fresh_uuid: fn() -> String,
) -> Result<(String, String), String> {
    minimal_metadata_xml_with_inputs(
        kind,
        obj_name,
        format_version,
        context,
        None,
        None,
        fresh_uuid,
    )
}

fn minimal_metadata_xml_with_inputs<G>(
    kind: CreatableKind,
    obj_name: &str,
    format_version: &str,
    context: &MinimalTemplateContext<G>,
    creation_type: Option<&unica_metadata::MetadataType>,
    creation_namespace: Option<&str>,
    fresh_uuid: fn() -> String,
) -> Result<(String, String), String> {
    let defn = MetaTemplateDefinition {
        chart_of_accounts: context.chart_of_accounts.clone(),
        chart_of_calculation_types: context.chart_of_calculation_types.clone(),
        task: context.task.clone(),
        registered_documents: context.registered_documents.clone(),
        method_name: context.method_name.clone(),
        sources: context.event_source.clone().into_iter().collect(),
        handler: context.event_handler.clone(),
        event: context.event,
        language: context.language.clone(),
    };
    if kind == CreatableKind::Typed(MetadataKind::Catalog) {
        return emit_meta_catalog_xml(&defn, obj_name, format_version, fresh_uuid);
    }

    let object_type = kind.as_str();
    let mut next_uuid = fresh_uuid;
    let obj_uuid = next_uuid();
    let synonym = split_meta_camel_case(obj_name);
    let mut lines = vec![
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>".to_string(),
        format!(
            "<MetaDataObject {} version=\"{}\">",
            meta_xmlns_decl(format_version),
            unica_xml_format::text::escape_xml(format_version)
        ),
        format!("\t<{object_type} uuid=\"{obj_uuid}\">"),
    ];
    emit_meta_internal_info(&mut lines, "\t\t", object_type, obj_name, &mut next_uuid);
    lines.push("\t\t<Properties>".to_string());
    let kind = match kind {
        CreatableKind::Typed(kind) => kind,
        CreatableKind::Declared(_) => {
            let template = kind.template().ok_or_else(|| {
                format!("metadata kind `{object_type}` declares no creation template")
            })?;
            emit_meta_base_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym);
            if template.requires_type {
                let metadata_type = creation_type
                    .ok_or_else(|| format!("metadata kind {object_type} needs a creation type"))?;
                crate::xml_model::emit_meta_typed_value_type(&mut lines, "\t\t\t", metadata_type);
            }
            if kind.requires_creation_namespace() {
                let namespace = creation_namespace.ok_or_else(|| {
                    format!("metadata kind {object_type} needs a creation namespace")
                })?;
                emit_meta_optional_text(&mut lines, "			", "Namespace", Some(namespace));
            }
            for property in template.properties {
                lines.push(format!("\t\t\t{property}"));
            }
            if template.numbered_language_code.is_some() {
                let code = context.new_language_code.as_deref().ok_or_else(|| {
                    format!(
                        "metadata kind `{object_type}` needs the language codes of the source set"
                    )
                })?;
                lines.push(format!(
                    "\t\t\t<LanguageCode>{}</LanguageCode>",
                    unica_xml_format::text::escape_xml(code)
                ));
            }
            return Ok(close_minimal_object(
                lines,
                object_type,
                format_version,
                creatable_layout(kind).requires_child_objects,
                obj_uuid,
            ));
        }
    };
    match kind {
        unica_metadata::MetadataKind::Catalog => unreachable!(),
        unica_metadata::MetadataKind::Document => {
            emit_meta_document_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::Enum => {
            emit_meta_enum_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::Constant => {
            emit_meta_constant_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::InformationRegister => {
            emit_meta_information_register_properties(
                &mut lines, "\t\t\t", &defn, obj_name, &synonym,
            )
        }
        unica_metadata::MetadataKind::AccumulationRegister => {
            emit_meta_accumulation_register_properties(
                &mut lines, "\t\t\t", &defn, obj_name, &synonym,
            )
        }
        unica_metadata::MetadataKind::AccountingRegister => {
            emit_meta_accounting_register_properties(
                &mut lines, "\t\t\t", &defn, obj_name, &synonym,
            )
        }
        unica_metadata::MetadataKind::CalculationRegister => {
            emit_meta_calculation_register_properties(
                &mut lines, "\t\t\t", &defn, obj_name, &synonym,
            )
        }
        unica_metadata::MetadataKind::ChartOfAccounts => {
            emit_meta_chart_of_accounts_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::ChartOfCharacteristicTypes => {
            emit_meta_chart_of_characteristic_types_properties(
                &mut lines, "\t\t\t", &defn, obj_name, &synonym,
            )
        }
        unica_metadata::MetadataKind::ChartOfCalculationTypes => {
            emit_meta_chart_of_calculation_types_properties(
                &mut lines, "\t\t\t", &defn, obj_name, &synonym,
            )
        }
        unica_metadata::MetadataKind::BusinessProcess => {
            emit_meta_business_process_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::Task => {
            emit_meta_task_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::ExchangePlan => {
            emit_meta_exchange_plan_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::DocumentJournal => {
            emit_meta_document_journal_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::Report => {
            emit_meta_report_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::DataProcessor => {
            emit_meta_data_processor_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::CommonModule => {
            emit_meta_common_module_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::ScheduledJob => {
            emit_meta_scheduled_job_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::EventSubscription => {
            emit_meta_event_subscription_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::HTTPService => {
            emit_meta_http_service_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::WebService => {
            emit_meta_web_service_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::DefinedType => {
            emit_meta_defined_type_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
        unica_metadata::MetadataKind::CommandGroup => {
            emit_meta_command_group_properties(&mut lines, "\t\t\t", &defn, obj_name, &synonym)
        }
    }
    Ok(close_minimal_object(
        lines,
        object_type,
        format_version,
        crate::format_contract::kind_declares_child_objects(kind),
        obj_uuid,
    ))
}

/// Closes the properties of a new object and the object itself.
fn close_minimal_object(
    mut lines: Vec<String>,
    object_type: &str,
    format_version: &str,
    child_objects: bool,
    obj_uuid: String,
) -> (String, String) {
    lines.push("\t\t</Properties>".to_string());
    // Содержимое объекта задаёт вызывающий через `operations`: инструмент не
    // придумывает ресурсы, измерения и значения свойств за него.
    if child_objects {
        lines.push("\t\t<ChildObjects/>".to_string());
    }
    lines.push(format!("\t</{object_type}>"));
    lines.push("</MetaDataObject>".to_string());
    insert_format_object_properties(&mut lines, object_type, format_version);
    (lines.join("\r\n"), obj_uuid)
}

/// Writes after their 2.20 neighbours the properties the export format of
/// a new object adds (INV.SOURCE.WRITABLE-PROFILE).
fn insert_format_object_properties(lines: &mut Vec<String>, kind: &str, format_version: &str) {
    let dialect = crate::dialect::for_version(Some(format_version));
    for (after, property) in (dialect.added_object_properties)(kind) {
        let open = format!("<{after}>");
        let empty = format!("<{after}/>");
        let close = format!("</{after}>");
        let Some(at) = lines.iter().position(|line| {
            let line = line.trim_start();
            line == empty || line == close || (line.starts_with(&open) && line.ends_with(&close))
        }) else {
            continue;
        };
        let indent = lines[at][..lines[at].len() - lines[at].trim_start().len()].to_owned();
        lines.insert(at + 1, format!("{indent}{property}"));
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn minimal_metadata_xml_for_tests(
    kind: MetadataKind,
    name: &str,
) -> Result<(String, String), String> {
    minimal_metadata_xml(
        CreatableKind::Typed(kind),
        name,
        crate::dialect::root_version::writable(),
        &MinimalTemplateContext::<()> {
            chart_of_accounts: None,
            chart_of_calculation_types: None,
            task: None,
            registered_documents: Vec::new(),
            method_name: None,
            event_source: None,
            event_handler: None,
            event: Some("BeforeWrite"),
            dependencies: Vec::new(),
            language: "ru".to_string(),
            new_language_code: None,
        },
        metadata_fixture_uuid,
    )
}

/// The namespace declarations of an MDClasses root in `format_version`.
pub fn meta_xmlns_decl(format_version: &str) -> String {
    unica_source_designer::layout::full_md_namespace_declarations(format_version)
}

pub fn metadata_generated_types_8_3_27(
    object_type: &str,
) -> Option<&'static [(&'static str, &'static str)]> {
    unica_address::kinds::declared(object_type)
        .and_then(|(_, declaration)| declaration.generated_types)
}

pub fn emit_meta_internal_info<F>(
    lines: &mut Vec<String>,
    indent: &str,
    object_type: &str,
    object_name: &str,
    next_uuid: &mut F,
) where
    F: FnMut() -> String,
{
    let Some(generated) = metadata_generated_types_8_3_27(object_type) else {
        return;
    };
    if generated.is_empty() {
        return;
    }
    lines.push(format!("{indent}<InternalInfo>"));
    if object_type == "ExchangePlan" {
        lines.push(format!(
            "{indent}\t<xr:ThisNode>{}</xr:ThisNode>",
            next_uuid()
        ));
    }
    for (prefix, category) in generated {
        let generated_name = unica_xml_format::text::escape_xml(&format!("{prefix}.{object_name}"));
        lines.push(format!(
            "{indent}\t<xr:GeneratedType name=\"{generated_name}\" category=\"{}\">",
            unica_xml_format::text::escape_xml(category)
        ));
        lines.push(format!(
            "{indent}\t\t<xr:TypeId>{}</xr:TypeId>",
            next_uuid()
        ));
        lines.push(format!(
            "{indent}\t\t<xr:ValueId>{}</xr:ValueId>",
            next_uuid()
        ));
        lines.push(format!("{indent}\t</xr:GeneratedType>"));
    }
    lines.push(format!("{indent}</InternalInfo>"));
}

pub fn emit_meta_catalog_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    let hierarchical = false;
    lines.push(format!(
        "{indent}<Hierarchical>{hierarchical}</Hierarchical>"
    ));
    lines.push(format!(
        "{indent}<HierarchyType>{}</HierarchyType>",
        unica_xml_format::text::escape_xml("HierarchyFoldersAndItems")
    ));
    let limit_level_count = false;
    let level_count = 2;
    let folders_on_top = true;
    lines.push(format!(
        "{indent}<LimitLevelCount>{limit_level_count}</LimitLevelCount>"
    ));
    lines.push(format!("{indent}<LevelCount>{level_count}</LevelCount>"));
    lines.push(format!(
        "{indent}<FoldersOnTop>{folders_on_top}</FoldersOnTop>"
    ));
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    lines.push(format!("{indent}<Owners/>"));
    lines.push(format!(
        "{indent}<SubordinationUse>{}</SubordinationUse>",
        unica_xml_format::text::escape_xml("ToItems")
    ));
    let code_length = 9;
    let description_length = 25;
    lines.push(format!("{indent}<CodeLength>{code_length}</CodeLength>"));
    lines.push(format!(
        "{indent}<DescriptionLength>{description_length}</DescriptionLength>"
    ));
    lines.push(format!(
        "{indent}<CodeType>{}</CodeType>",
        unica_xml_format::text::escape_xml("String")
    ));
    lines.push(format!(
        "{indent}<CodeAllowedLength>{}</CodeAllowedLength>",
        unica_xml_format::text::escape_xml("Variable")
    ));
    lines.push(format!(
        "{indent}<CodeSeries>{}</CodeSeries>",
        unica_xml_format::text::escape_xml("WholeCatalog")
    ));
    let check_unique = false;
    let autonumbering = true;
    lines.push(format!("{indent}<CheckUnique>{check_unique}</CheckUnique>"));
    lines.push(format!(
        "{indent}<Autonumbering>{autonumbering}</Autonumbering>"
    ));
    lines.push(format!(
        "{indent}<DefaultPresentation>{}</DefaultPresentation>",
        unica_xml_format::text::escape_xml("AsDescription")
    ));
    emit_meta_standard_attributes(lines, indent, "Catalog");
    lines.push(format!("{indent}<Characteristics/>"));
    lines.push(format!(
        "{indent}<PredefinedDataUpdate>Auto</PredefinedDataUpdate>"
    ));
    lines.push(format!("{indent}<EditType>InDialog</EditType>"));
    let quick_choice = false;
    lines.push(format!("{indent}<QuickChoice>{quick_choice}</QuickChoice>"));
    lines.push(format!(
        "{indent}<ChoiceMode>{}</ChoiceMode>",
        unica_xml_format::text::escape_xml("BothWays")
    ));
    lines.push(format!("{indent}<InputByString>"));
    lines.push(format!(
        "{indent}\t<xr:Field>{}</xr:Field>",
        unica_xml_format::text::escape_xml(&format!(
            "Catalog.{obj_name}.StandardAttribute.Description"
        ))
    ));
    lines.push(format!(
        "{indent}\t<xr:Field>{}</xr:Field>",
        unica_xml_format::text::escape_xml(&format!("Catalog.{obj_name}.StandardAttribute.Code"))
    ));
    lines.push(format!("{indent}</InputByString>"));
    lines.push(format!(
        "{indent}<SearchStringModeOnInputByString>Begin</SearchStringModeOnInputByString>"
    ));
    lines.push(format!(
        "{indent}<FullTextSearchOnInputByString>DontUse</FullTextSearchOnInputByString>"
    ));
    lines.push(format!(
        "{indent}<ChoiceDataGetModeOnInputByString>Directly</ChoiceDataGetModeOnInputByString>"
    ));
    for tag in [
        "DefaultObjectForm",
        "DefaultFolderForm",
        "DefaultListForm",
        "DefaultChoiceForm",
        "DefaultFolderChoiceForm",
        "AuxiliaryObjectForm",
        "AuxiliaryFolderForm",
        "AuxiliaryListForm",
        "AuxiliaryChoiceForm",
        "AuxiliaryFolderChoiceForm",
    ] {
        lines.push(format!("{indent}<{tag}/>"));
    }
    lines.push(format!(
        "{indent}<IncludeHelpInContents>false</IncludeHelpInContents>"
    ));
    for line in [
        "<BasedOn/>",
        "<DataLockFields/>",
        "<DataLockControlMode>Automatic</DataLockControlMode>",
        "<FullTextSearch>Use</FullTextSearch>",
        "<ObjectPresentation/>",
        "<ExtendedObjectPresentation/>",
        "<ListPresentation/>",
        "<ExtendedListPresentation/>",
        "<Explanation/>",
        "<CreateOnInput>DontUse</CreateOnInput>",
        "<ChoiceHistoryOnInput>Auto</ChoiceHistoryOnInput>",
        "<DataHistory>DontUse</DataHistory>",
        "<UpdateDataHistoryImmediatelyAfterWrite>false</UpdateDataHistoryImmediatelyAfterWrite>",
        "<ExecuteAfterWriteDataHistoryVersionProcessing>false</ExecuteAfterWriteDataHistoryVersionProcessing>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
}

pub fn emit_meta_base_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    lines.push(format!(
        "{indent}<Name>{}</Name>",
        unica_xml_format::text::escape_xml(obj_name)
    ));
    crate::xml_model::emit_meta_mltext(lines, indent, "Synonym", &defn.language, synonym);
    lines.push(format!("{indent}<Comment/>"));
}

pub fn emit_meta_enum_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>false</UseStandardCommands>"
    ));
    emit_meta_standard_attributes(lines, indent, "Enum");
    lines.push(format!("{indent}<Characteristics/>"));
    lines.push(format!("{indent}<QuickChoice>true</QuickChoice>"));
    lines.push(format!("{indent}<ChoiceMode>BothWays</ChoiceMode>"));
    for tag in [
        "DefaultListForm",
        "DefaultChoiceForm",
        "AuxiliaryListForm",
        "AuxiliaryChoiceForm",
    ] {
        lines.push(format!("{indent}<{tag}/>"));
    }
    lines.push(format!("{indent}<ListPresentation/>"));
    lines.push(format!("{indent}<ExtendedListPresentation/>"));
    lines.push(format!("{indent}<Explanation/>"));
    lines.push(format!(
        "{indent}<ChoiceHistoryOnInput>Auto</ChoiceHistoryOnInput>"
    ));
}

pub fn emit_meta_constant_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    crate::xml_model::emit_metadata_xml_value_type(
        lines,
        indent,
        &[crate::xml_model::MetadataXmlType::String { length: 10 }],
    );
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    for tag in ["DefaultForm", "ExtendedPresentation", "Explanation"] {
        lines.push(format!("{indent}<{tag}/>"));
    }
    for line in [
        "<PasswordMode>false</PasswordMode>",
        "<Format/>",
        "<EditFormat/>",
        "<ToolTip/>",
        "<MarkNegatives>false</MarkNegatives>",
        "<Mask/>",
        "<MultiLine>false</MultiLine>",
        "<ExtendedEdit>false</ExtendedEdit>",
        "<MinValue xsi:nil=\"true\"/>",
        "<MaxValue xsi:nil=\"true\"/>",
        "<FillChecking>DontCheck</FillChecking>",
        "<ChoiceFoldersAndItems>Items</ChoiceFoldersAndItems>",
        "<ChoiceParameterLinks/>",
        "<ChoiceParameters/>",
        "<QuickChoice>Auto</QuickChoice>",
        "<ChoiceForm/>",
        "<LinkByType/>",
        "<ChoiceHistoryOnInput>Auto</ChoiceHistoryOnInput>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
    lines.push(format!(
        "{indent}<DataLockControlMode>{}</DataLockControlMode>",
        unica_xml_format::text::escape_xml("Automatic")
    ));
    for line in [
        "<DataHistory>DontUse</DataHistory>",
        "<UpdateDataHistoryImmediatelyAfterWrite>false</UpdateDataHistoryImmediatelyAfterWrite>",
        "<ExecuteAfterWriteDataHistoryVersionProcessing>false</ExecuteAfterWriteDataHistoryVersionProcessing>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
}

pub fn emit_meta_document_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    lines.push(format!("{indent}<Numerator/>"));
    lines.push(format!(
        "{indent}<NumberType>{}</NumberType>",
        unica_xml_format::text::escape_xml("String")
    ));
    let number_length = 11;
    lines.push(format!(
        "{indent}<NumberLength>{number_length}</NumberLength>"
    ));
    lines.push(format!(
        "{indent}<NumberAllowedLength>{}</NumberAllowedLength>",
        unica_xml_format::text::escape_xml("Variable")
    ));
    lines.push(format!(
        "{indent}<NumberPeriodicity>{}</NumberPeriodicity>",
        unica_xml_format::text::escape_xml("Year")
    ));
    let check_unique = true;
    let autonumbering = true;
    lines.push(format!("{indent}<CheckUnique>{check_unique}</CheckUnique>"));
    lines.push(format!(
        "{indent}<Autonumbering>{autonumbering}</Autonumbering>"
    ));
    emit_meta_standard_attributes(lines, indent, "Document");
    lines.push(format!("{indent}<Characteristics/>"));
    lines.push(format!("{indent}<BasedOn/>"));
    lines.push(format!("{indent}<InputByString>"));
    lines.push(format!(
        "{indent}\t<xr:Field>{}</xr:Field>",
        unica_xml_format::text::escape_xml(&format!(
            "Document.{obj_name}.StandardAttribute.Number"
        ))
    ));
    lines.push(format!("{indent}</InputByString>"));
    for line in [
        "<CreateOnInput>DontUse</CreateOnInput>",
        "<SearchStringModeOnInputByString>Begin</SearchStringModeOnInputByString>",
        "<FullTextSearchOnInputByString>DontUse</FullTextSearchOnInputByString>",
        "<ChoiceDataGetModeOnInputByString>Directly</ChoiceDataGetModeOnInputByString>",
        "<DefaultObjectForm/>",
        "<DefaultListForm/>",
        "<DefaultChoiceForm/>",
        "<AuxiliaryObjectForm/>",
        "<AuxiliaryListForm/>",
        "<AuxiliaryChoiceForm/>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
    lines.push(format!(
        "{indent}<Posting>{}</Posting>",
        unica_xml_format::text::escape_xml("Allow")
    ));
    lines.push(format!(
        "{indent}<RealTimePosting>{}</RealTimePosting>",
        unica_xml_format::text::escape_xml("Deny")
    ));
    lines.push(format!(
        "{indent}<RegisterRecordsDeletion>{}</RegisterRecordsDeletion>",
        unica_xml_format::text::escape_xml("AutoDelete")
    ));
    lines.push(format!(
        "{indent}<RegisterRecordsWritingOnPost>{}</RegisterRecordsWritingOnPost>",
        unica_xml_format::text::escape_xml("WriteModified")
    ));
    lines.push(format!(
        "{indent}<SequenceFilling>{}</SequenceFilling>",
        unica_xml_format::text::escape_xml("AutoFill")
    ));
    emit_empty_meta_object_refs(lines, indent, "RegisterRecords");
    let post_in_privileged = true;
    let unpost_in_privileged = true;
    lines.push(format!(
        "{indent}<PostInPrivilegedMode>{post_in_privileged}</PostInPrivilegedMode>"
    ));
    lines.push(format!(
        "{indent}<UnpostInPrivilegedMode>{unpost_in_privileged}</UnpostInPrivilegedMode>"
    ));
    emit_meta_lock_search_presentation_tail(lines, indent, "Use");
}

pub fn emit_meta_information_register_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    let _ = obj_name;
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    lines.push(format!("{indent}<EditType>InDialog</EditType>"));
    for tag in [
        "DefaultRecordForm",
        "DefaultListForm",
        "AuxiliaryRecordForm",
        "AuxiliaryListForm",
    ] {
        lines.push(format!("{indent}<{tag}/>"));
    }
    emit_meta_standard_attributes(lines, indent, "InformationRegister");
    let periodicity = unica_xml_format::text::escape_xml("Nonperiodical");
    let write_mode = unica_xml_format::text::escape_xml("Independent");
    let main_filter_on_period = periodicity != "Nonperiodical";
    lines.push(format!(
        "{indent}<InformationRegisterPeriodicity>{periodicity}</InformationRegisterPeriodicity>"
    ));
    lines.push(format!("{indent}<WriteMode>{write_mode}</WriteMode>"));
    lines.push(format!(
        "{indent}<MainFilterOnPeriod>{main_filter_on_period}</MainFilterOnPeriod>"
    ));
    lines.push(format!(
        "{indent}<IncludeHelpInContents>false</IncludeHelpInContents>"
    ));
    lines.push(format!(
        "{indent}<DataLockControlMode>{}</DataLockControlMode>",
        unica_xml_format::text::escape_xml("Automatic")
    ));
    lines.push(format!(
        "{indent}<FullTextSearch>{}</FullTextSearch>",
        unica_xml_format::text::escape_xml("Use")
    ));
    for line in [
        "<EnableTotalsSliceFirst>false</EnableTotalsSliceFirst>",
        "<EnableTotalsSliceLast>false</EnableTotalsSliceLast>",
        "<RecordPresentation/>",
        "<ExtendedRecordPresentation/>",
        "<ListPresentation/>",
        "<ExtendedListPresentation/>",
        "<Explanation/>",
        "<DataHistory>DontUse</DataHistory>",
        "<UpdateDataHistoryImmediatelyAfterWrite>false</UpdateDataHistoryImmediatelyAfterWrite>",
        "<ExecuteAfterWriteDataHistoryVersionProcessing>false</ExecuteAfterWriteDataHistoryVersionProcessing>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
}

pub fn emit_meta_accumulation_register_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    lines.push(format!("{indent}<DefaultListForm/>"));
    lines.push(format!("{indent}<AuxiliaryListForm/>"));
    lines.push(format!(
        "{indent}<RegisterType>{}</RegisterType>",
        unica_xml_format::text::escape_xml("Balance")
    ));
    lines.push(format!(
        "{indent}<IncludeHelpInContents>false</IncludeHelpInContents>"
    ));
    emit_meta_standard_attributes(lines, indent, "AccumulationRegister");
    emit_meta_register_tail(lines, indent, defn);
    let enable_totals_splitting = true;
    lines.push(format!(
        "{indent}<EnableTotalsSplitting>{enable_totals_splitting}</EnableTotalsSplitting>"
    ));
    lines.push(format!("{indent}<ListPresentation/>"));
    lines.push(format!("{indent}<ExtendedListPresentation/>"));
    lines.push(format!("{indent}<Explanation/>"));
}

pub fn emit_meta_accounting_register_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    lines.push(format!(
        "{indent}<IncludeHelpInContents>false</IncludeHelpInContents>"
    ));
    emit_meta_optional_text(
        lines,
        indent,
        "ChartOfAccounts",
        defn.chart_of_accounts.as_deref(),
    );
    let correspondence = false;
    let period_adjustment_length = 0;
    lines.push(format!(
        "{indent}<Correspondence>{correspondence}</Correspondence>"
    ));
    lines.push(format!(
        "{indent}<PeriodAdjustmentLength>{period_adjustment_length}</PeriodAdjustmentLength>"
    ));
    lines.push(format!("{indent}<DefaultListForm/>"));
    lines.push(format!("{indent}<AuxiliaryListForm/>"));
    emit_meta_standard_attributes(lines, indent, "AccountingRegister");
    lines.push(format!(
        "{indent}<DataLockControlMode>{}</DataLockControlMode>",
        unica_xml_format::text::escape_xml("Automatic")
    ));
    lines.push(format!(
        "{indent}<EnableTotalsSplitting>false</EnableTotalsSplitting>"
    ));
    lines.push(format!(
        "{indent}<FullTextSearch>{}</FullTextSearch>",
        unica_xml_format::text::escape_xml("Use")
    ));
    lines.push(format!("{indent}<ListPresentation/>"));
    lines.push(format!("{indent}<ExtendedListPresentation/>"));
    lines.push(format!("{indent}<Explanation/>"));
}

pub fn emit_meta_calculation_register_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    lines.push(format!("{indent}<DefaultListForm/>"));
    lines.push(format!("{indent}<AuxiliaryListForm/>"));
    lines.push(format!(
        "{indent}<Periodicity>{}</Periodicity>",
        unica_xml_format::text::escape_xml("Month")
    ));
    let action_period = false;
    let base_period = false;
    lines.push(format!(
        "{indent}<ActionPeriod>{action_period}</ActionPeriod>"
    ));
    lines.push(format!("{indent}<BasePeriod>{base_period}</BasePeriod>"));
    emit_meta_optional_text(lines, indent, "Schedule", None);
    emit_meta_optional_text(lines, indent, "ScheduleValue", None);
    emit_meta_optional_text(lines, indent, "ScheduleDate", None);
    emit_meta_optional_text(
        lines,
        indent,
        "ChartOfCalculationTypes",
        defn.chart_of_calculation_types.as_deref(),
    );
    lines.push(format!(
        "{indent}<IncludeHelpInContents>false</IncludeHelpInContents>"
    ));
    emit_meta_standard_attributes(lines, indent, "CalculationRegister");
    emit_meta_register_tail(lines, indent, defn);
    lines.push(format!("{indent}<ListPresentation/>"));
    lines.push(format!("{indent}<ExtendedListPresentation/>"));
    lines.push(format!("{indent}<Explanation/>"));
}

pub fn emit_meta_chart_of_accounts_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    lines.push(format!(
        "{indent}<IncludeHelpInContents>false</IncludeHelpInContents>"
    ));
    lines.push(format!("{indent}<BasedOn/>"));
    let ext_dimension_types = None;
    emit_meta_optional_text(lines, indent, "ExtDimensionTypes", ext_dimension_types);
    let max_ext_dimension_count = 0;
    lines.push(format!(
        "{indent}<MaxExtDimensionCount>{max_ext_dimension_count}</MaxExtDimensionCount>"
    ));
    emit_meta_optional_text(lines, indent, "CodeMask", None);
    let code_length = 8;
    let description_length = 120;
    lines.push(format!("{indent}<CodeLength>{code_length}</CodeLength>"));
    lines.push(format!(
        "{indent}<DescriptionLength>{description_length}</DescriptionLength>"
    ));
    lines.push(format!(
        "{indent}<CodeSeries>{}</CodeSeries>",
        unica_xml_format::text::escape_xml("WholeChartOfAccounts")
    ));
    let check_unique = false;
    lines.push(format!("{indent}<CheckUnique>{check_unique}</CheckUnique>"));
    lines.push(format!(
        "{indent}<DefaultPresentation>{}</DefaultPresentation>",
        unica_xml_format::text::escape_xml("AsDescription")
    ));
    emit_meta_standard_attributes(lines, indent, "ChartOfAccounts");
    lines.push(format!("{indent}<Characteristics/>"));
    lines.push(format!("{indent}<StandardTabularSections>"));
    lines.push(format!(
        "{indent}\t<xr:StandardTabularSection name=\"ExtDimensionTypes\">"
    ));
    lines.push(format!("{indent}\t\t<xr:Synonym>"));
    lines.push(format!("{indent}\t\t\t<v8:item>"));
    lines.push(format!("{indent}\t\t\t\t<v8:lang/>"));
    lines.push(format!(
        "{indent}\t\t\t\t<v8:content>Extra dimension types</v8:content>"
    ));
    lines.push(format!("{indent}\t\t\t</v8:item>"));
    lines.push(format!("{indent}\t\t</xr:Synonym>"));
    lines.push(format!("{indent}\t\t<xr:Comment/>"));
    lines.push(format!("{indent}\t\t<xr:ToolTip/>"));
    lines.push(format!(
        "{indent}\t\t<xr:FillChecking>DontCheck</xr:FillChecking>"
    ));
    lines.push(format!("{indent}\t\t<xr:StandardAttributes>"));
    for attr in [
        "TurnoversOnly",
        "Predefined",
        "ExtDimensionType",
        "LineNumber",
    ] {
        emit_meta_standard_attribute(
            lines,
            &format!("{indent}\t\t\t"),
            "ChartOfAccounts.ExtDimensionTypes",
            attr,
        );
    }
    lines.push(format!("{indent}\t\t</xr:StandardAttributes>"));
    lines.push(format!("{indent}\t</xr:StandardTabularSection>"));
    lines.push(format!("{indent}</StandardTabularSections>"));
    lines.push(format!(
        "{indent}<PredefinedDataUpdate>Auto</PredefinedDataUpdate>"
    ));
    lines.push(format!("{indent}<EditType>InDialog</EditType>"));
    lines.push(format!("{indent}<QuickChoice>false</QuickChoice>"));
    lines.push(format!("{indent}<ChoiceMode>BothWays</ChoiceMode>"));
    lines.push(format!("{indent}<InputByString>"));
    lines.push(format!(
        "{indent}\t<xr:Field>{}</xr:Field>",
        unica_xml_format::text::escape_xml(&format!(
            "ChartOfAccounts.{obj_name}.StandardAttribute.Description"
        ))
    ));
    lines.push(format!(
        "{indent}\t<xr:Field>{}</xr:Field>",
        unica_xml_format::text::escape_xml(&format!(
            "ChartOfAccounts.{obj_name}.StandardAttribute.Code"
        ))
    ));
    lines.push(format!("{indent}</InputByString>"));
    for line in [
        "<SearchStringModeOnInputByString>Begin</SearchStringModeOnInputByString>",
        "<FullTextSearchOnInputByString>DontUse</FullTextSearchOnInputByString>",
        "<ChoiceDataGetModeOnInputByString>Directly</ChoiceDataGetModeOnInputByString>",
        "<CreateOnInput>DontUse</CreateOnInput>",
        "<ChoiceHistoryOnInput>Auto</ChoiceHistoryOnInput>",
        "<DefaultObjectForm/>",
        "<DefaultListForm/>",
        "<DefaultChoiceForm/>",
        "<AuxiliaryObjectForm/>",
        "<AuxiliaryListForm/>",
        "<AuxiliaryChoiceForm/>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
    let auto_order_by_code = true;
    let order_length = 5;
    lines.push(format!(
        "{indent}<AutoOrderByCode>{auto_order_by_code}</AutoOrderByCode>"
    ));
    lines.push(format!("{indent}<OrderLength>{order_length}</OrderLength>"));
    lines.push(format!("{indent}<DataLockFields/>"));
    lines.push(format!(
        "{indent}<DataLockControlMode>{}</DataLockControlMode>",
        unica_xml_format::text::escape_xml("Automatic")
    ));
    lines.push(format!(
        "{indent}<FullTextSearch>{}</FullTextSearch>",
        unica_xml_format::text::escape_xml("Use")
    ));
    for line in [
        "<DataHistory>DontUse</DataHistory>",
        "<UpdateDataHistoryImmediatelyAfterWrite>false</UpdateDataHistoryImmediatelyAfterWrite>",
        "<ExecuteAfterWriteDataHistoryVersionProcessing>false</ExecuteAfterWriteDataHistoryVersionProcessing>",
        "<ObjectPresentation/>",
        "<ExtendedObjectPresentation/>",
        "<ListPresentation/>",
        "<ExtendedListPresentation/>",
        "<Explanation/>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
}

pub fn emit_meta_chart_of_characteristic_types_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    lines.push(format!(
        "{indent}<IncludeHelpInContents>false</IncludeHelpInContents>"
    ));
    emit_meta_optional_text(lines, indent, "CharacteristicExtValues", None);
    crate::xml_model::emit_metadata_xml_value_type(
        lines,
        indent,
        &[
            crate::xml_model::MetadataXmlType::Boolean,
            crate::xml_model::MetadataXmlType::String { length: 100 },
            crate::xml_model::MetadataXmlType::DateTime,
            crate::xml_model::MetadataXmlType::Number {
                digits: 15,
                fraction: 2,
            },
        ],
    );
    let hierarchical = false;
    lines.push(format!(
        "{indent}<Hierarchical>{hierarchical}</Hierarchical>"
    ));
    let folders_on_top = true;
    lines.push(format!(
        "{indent}<FoldersOnTop>{folders_on_top}</FoldersOnTop>"
    ));
    let code_length = 9;
    let description_length = 25;
    lines.push(format!("{indent}<CodeLength>{code_length}</CodeLength>"));
    lines.push(format!(
        "{indent}<CodeAllowedLength>{}</CodeAllowedLength>",
        unica_xml_format::text::escape_xml("Variable")
    ));
    lines.push(format!(
        "{indent}<DescriptionLength>{description_length}</DescriptionLength>"
    ));
    lines.push(format!(
        "{indent}<CodeSeries>{}</CodeSeries>",
        unica_xml_format::text::escape_xml("WholeCharacteristicKind")
    ));
    let check_unique = false;
    let autonumbering = true;
    lines.push(format!("{indent}<CheckUnique>{check_unique}</CheckUnique>"));
    lines.push(format!(
        "{indent}<Autonumbering>{autonumbering}</Autonumbering>"
    ));
    lines.push(format!(
        "{indent}<DefaultPresentation>{}</DefaultPresentation>",
        unica_xml_format::text::escape_xml("AsDescription")
    ));
    emit_meta_standard_attributes(lines, indent, "ChartOfCharacteristicTypes");
    lines.push(format!("{indent}<Characteristics/>"));
    lines.push(format!(
        "{indent}<PredefinedDataUpdate>{}</PredefinedDataUpdate>",
        unica_xml_format::text::escape_xml("Auto")
    ));
    lines.push(format!(
        "{indent}<EditType>{}</EditType>",
        unica_xml_format::text::escape_xml("InDialog")
    ));
    let quick_choice = false;
    lines.push(format!("{indent}<QuickChoice>{quick_choice}</QuickChoice>"));
    lines.push(format!(
        "{indent}<ChoiceMode>{}</ChoiceMode>",
        unica_xml_format::text::escape_xml("BothWays")
    ));
    lines.push(format!("{indent}<InputByString>"));
    lines.push(format!(
        "{indent}\t<xr:Field>{}</xr:Field>",
        unica_xml_format::text::escape_xml(&format!(
            "ChartOfCharacteristicTypes.{obj_name}.StandardAttribute.Description"
        ))
    ));
    lines.push(format!(
        "{indent}\t<xr:Field>{}</xr:Field>",
        unica_xml_format::text::escape_xml(&format!(
            "ChartOfCharacteristicTypes.{obj_name}.StandardAttribute.Code"
        ))
    ));
    lines.push(format!("{indent}</InputByString>"));
    for line in [
        "<CreateOnInput>DontUse</CreateOnInput>",
        "<SearchStringModeOnInputByString>Begin</SearchStringModeOnInputByString>",
        "<ChoiceDataGetModeOnInputByString>Directly</ChoiceDataGetModeOnInputByString>",
        "<FullTextSearchOnInputByString>DontUse</FullTextSearchOnInputByString>",
        "<ChoiceHistoryOnInput>Auto</ChoiceHistoryOnInput>",
        "<DefaultObjectForm/>",
        "<DefaultFolderForm/>",
        "<DefaultListForm/>",
        "<DefaultChoiceForm/>",
        "<DefaultFolderChoiceForm/>",
        "<AuxiliaryObjectForm/>",
        "<AuxiliaryFolderForm/>",
        "<AuxiliaryListForm/>",
        "<AuxiliaryChoiceForm/>",
        "<AuxiliaryFolderChoiceForm/>",
        "<BasedOn/>",
        "<DataLockFields/>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
    lines.push(format!(
        "{indent}<DataLockControlMode>{}</DataLockControlMode>",
        unica_xml_format::text::escape_xml("Automatic")
    ));
    lines.push(format!(
        "{indent}<FullTextSearch>{}</FullTextSearch>",
        unica_xml_format::text::escape_xml("Use")
    ));
    for line in [
        "<ObjectPresentation/>",
        "<ExtendedObjectPresentation/>",
        "<ListPresentation/>",
        "<ExtendedListPresentation/>",
        "<Explanation/>",
        "<DataHistory>DontUse</DataHistory>",
        "<UpdateDataHistoryImmediatelyAfterWrite>false</UpdateDataHistoryImmediatelyAfterWrite>",
        "<ExecuteAfterWriteDataHistoryVersionProcessing>false</ExecuteAfterWriteDataHistoryVersionProcessing>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
}

pub fn emit_meta_chart_of_calculation_types_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    let code_length = 9;
    let description_length = 25;
    lines.push(format!("{indent}<CodeLength>{code_length}</CodeLength>"));
    lines.push(format!(
        "{indent}<DescriptionLength>{description_length}</DescriptionLength>"
    ));
    lines.push(format!(
        "{indent}<CodeType>{}</CodeType>",
        unica_xml_format::text::escape_xml("String")
    ));
    lines.push(format!(
        "{indent}<CodeAllowedLength>{}</CodeAllowedLength>",
        unica_xml_format::text::escape_xml("Variable")
    ));
    lines.push(format!(
        "{indent}<DefaultPresentation>{}</DefaultPresentation>",
        unica_xml_format::text::escape_xml("AsDescription")
    ));
    lines.push(format!("{indent}<EditType>InDialog</EditType>"));
    lines.push(format!("{indent}<QuickChoice>false</QuickChoice>"));
    lines.push(format!("{indent}<ChoiceMode>BothWays</ChoiceMode>"));
    lines.push(format!("{indent}<InputByString>"));
    lines.push(format!(
        "{indent}\t<xr:Field>{}</xr:Field>",
        unica_xml_format::text::escape_xml(&format!(
            "ChartOfCalculationTypes.{obj_name}.StandardAttribute.Description"
        ))
    ));
    lines.push(format!(
        "{indent}\t<xr:Field>{}</xr:Field>",
        unica_xml_format::text::escape_xml(&format!(
            "ChartOfCalculationTypes.{obj_name}.StandardAttribute.Code"
        ))
    ));
    lines.push(format!("{indent}</InputByString>"));
    for line in [
        "<SearchStringModeOnInputByString>Begin</SearchStringModeOnInputByString>",
        "<FullTextSearchOnInputByString>DontUse</FullTextSearchOnInputByString>",
        "<ChoiceDataGetModeOnInputByString>Directly</ChoiceDataGetModeOnInputByString>",
        "<CreateOnInput>DontUse</CreateOnInput>",
        "<ChoiceHistoryOnInput>Auto</ChoiceHistoryOnInput>",
        "<DefaultObjectForm/>",
        "<DefaultListForm/>",
        "<DefaultChoiceForm/>",
        "<AuxiliaryObjectForm/>",
        "<AuxiliaryListForm/>",
        "<AuxiliaryChoiceForm/>",
        "<BasedOn/>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
    lines.push(format!(
        "{indent}<DependenceOnCalculationTypes>{}</DependenceOnCalculationTypes>",
        unica_xml_format::text::escape_xml("DontUse")
    ));
    emit_empty_meta_object_refs(lines, indent, "BaseCalculationTypes");
    let action_period_use = false;
    lines.push(format!(
        "{indent}<ActionPeriodUse>{action_period_use}</ActionPeriodUse>"
    ));
    emit_meta_standard_attributes(lines, indent, "ChartOfCalculationTypes");
    lines.push(format!("{indent}<Characteristics/>"));
    lines.push(format!(
        "{indent}<PredefinedDataUpdate>Auto</PredefinedDataUpdate>"
    ));
    lines.push(format!(
        "{indent}<IncludeHelpInContents>false</IncludeHelpInContents>"
    ));
    lines.push(format!("{indent}<DataLockFields/>"));
    lines.push(format!(
        "{indent}<DataLockControlMode>{}</DataLockControlMode>",
        unica_xml_format::text::escape_xml("Automatic")
    ));
    lines.push(format!(
        "{indent}<FullTextSearch>{}</FullTextSearch>",
        unica_xml_format::text::escape_xml("Use")
    ));
    for line in [
        "<ObjectPresentation/>",
        "<ExtendedObjectPresentation/>",
        "<ListPresentation/>",
        "<ExtendedListPresentation/>",
        "<Explanation/>",
        "<DataHistory>DontUse</DataHistory>",
        "<UpdateDataHistoryImmediatelyAfterWrite>false</UpdateDataHistoryImmediatelyAfterWrite>",
        "<ExecuteAfterWriteDataHistoryVersionProcessing>false</ExecuteAfterWriteDataHistoryVersionProcessing>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
}

pub fn emit_meta_business_process_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    lines.push(format!(
        "{indent}<EditType>{}</EditType>",
        unica_xml_format::text::escape_xml("InDialog")
    ));
    lines.push(format!("{indent}<InputByString>"));
    lines.push(format!(
        "{indent}\t<xr:Field>{}</xr:Field>",
        unica_xml_format::text::escape_xml(&format!(
            "BusinessProcess.{obj_name}.StandardAttribute.Number"
        ))
    ));
    lines.push(format!("{indent}</InputByString>"));
    for line in [
        "<CreateOnInput>DontUse</CreateOnInput>",
        "<SearchStringModeOnInputByString>Begin</SearchStringModeOnInputByString>",
        "<ChoiceDataGetModeOnInputByString>Directly</ChoiceDataGetModeOnInputByString>",
        "<FullTextSearchOnInputByString>DontUse</FullTextSearchOnInputByString>",
        "<DefaultObjectForm/>",
        "<DefaultListForm/>",
        "<DefaultChoiceForm/>",
        "<AuxiliaryObjectForm/>",
        "<AuxiliaryListForm/>",
        "<AuxiliaryChoiceForm/>",
        "<ChoiceHistoryOnInput>Auto</ChoiceHistoryOnInput>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
    lines.push(format!(
        "{indent}<NumberType>{}</NumberType>",
        unica_xml_format::text::escape_xml("String")
    ));
    let number_length = 11;
    lines.push(format!(
        "{indent}<NumberLength>{number_length}</NumberLength>"
    ));
    lines.push(format!(
        "{indent}<NumberAllowedLength>{}</NumberAllowedLength>",
        unica_xml_format::text::escape_xml("Variable")
    ));
    let check_unique = true;
    lines.push(format!("{indent}<CheckUnique>{check_unique}</CheckUnique>"));
    emit_meta_standard_attributes(lines, indent, "BusinessProcess");
    lines.push(format!("{indent}<Characteristics/>"));
    let autonumbering = true;
    lines.push(format!(
        "{indent}<Autonumbering>{autonumbering}</Autonumbering>"
    ));
    lines.push(format!("{indent}<BasedOn/>"));
    lines.push(format!(
        "{indent}<NumberPeriodicity>{}</NumberPeriodicity>",
        unica_xml_format::text::escape_xml("Nonperiodical")
    ));
    emit_meta_optional_text(lines, indent, "Task", defn.task.as_deref());
    let privileged = true;
    lines.push(format!(
        "{indent}<CreateTaskInPrivilegedMode>{privileged}</CreateTaskInPrivilegedMode>"
    ));
    lines.push(format!("{indent}<DataLockFields/>"));
    lines.push(format!(
        "{indent}<DataLockControlMode>{}</DataLockControlMode>",
        unica_xml_format::text::escape_xml("Automatic")
    ));
    lines.push(format!(
        "{indent}<IncludeHelpInContents>false</IncludeHelpInContents>"
    ));
    lines.push(format!(
        "{indent}<FullTextSearch>{}</FullTextSearch>",
        unica_xml_format::text::escape_xml("Use")
    ));
    for line in [
        "<ObjectPresentation/>",
        "<ExtendedObjectPresentation/>",
        "<ListPresentation/>",
        "<ExtendedListPresentation/>",
        "<Explanation/>",
        "<DataHistory>DontUse</DataHistory>",
        "<UpdateDataHistoryImmediatelyAfterWrite>false</UpdateDataHistoryImmediatelyAfterWrite>",
        "<ExecuteAfterWriteDataHistoryVersionProcessing>false</ExecuteAfterWriteDataHistoryVersionProcessing>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
}

pub fn emit_meta_task_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    emit_meta_number_properties(lines, indent, defn, 14);
    lines.push(format!(
        "{indent}<TaskNumberAutoPrefix>{}</TaskNumberAutoPrefix>",
        unica_xml_format::text::escape_xml("BusinessProcessNumber")
    ));
    let description_length = 150;
    lines.push(format!(
        "{indent}<DescriptionLength>{description_length}</DescriptionLength>"
    ));
    emit_meta_optional_text(lines, indent, "Addressing", None);
    emit_meta_optional_text(lines, indent, "MainAddressingAttribute", None);
    emit_meta_optional_text(lines, indent, "CurrentPerformer", None);
    lines.push(format!("{indent}<BasedOn/>"));
    emit_meta_standard_attributes(lines, indent, "Task");
    lines.push(format!("{indent}<Characteristics/>"));
    lines.push(format!(
        "{indent}<DefaultPresentation>{}</DefaultPresentation>",
        unica_xml_format::text::escape_xml("AsDescription")
    ));
    lines.push(format!(
        "{indent}<EditType>{}</EditType>",
        unica_xml_format::text::escape_xml("InDialog")
    ));
    lines.push(format!("{indent}<InputByString>"));
    lines.push(format!(
        "{indent}\t<xr:Field>{}</xr:Field>",
        unica_xml_format::text::escape_xml(&format!("Task.{obj_name}.StandardAttribute.Number"))
    ));
    lines.push(format!("{indent}</InputByString>"));
    for line in [
        "<SearchStringModeOnInputByString>Begin</SearchStringModeOnInputByString>",
        "<FullTextSearchOnInputByString>DontUse</FullTextSearchOnInputByString>",
        "<ChoiceDataGetModeOnInputByString>Directly</ChoiceDataGetModeOnInputByString>",
        "<CreateOnInput>DontUse</CreateOnInput>",
        "<DefaultObjectForm/>",
        "<DefaultListForm/>",
        "<DefaultChoiceForm/>",
        "<AuxiliaryObjectForm/>",
        "<AuxiliaryListForm/>",
        "<AuxiliaryChoiceForm/>",
        "<ChoiceHistoryOnInput>Auto</ChoiceHistoryOnInput>",
        "<IncludeHelpInContents>false</IncludeHelpInContents>",
        "<DataLockFields/>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
    lines.push(format!(
        "{indent}<DataLockControlMode>{}</DataLockControlMode>",
        unica_xml_format::text::escape_xml("Automatic")
    ));
    lines.push(format!(
        "{indent}<FullTextSearch>{}</FullTextSearch>",
        unica_xml_format::text::escape_xml("Use")
    ));
    for line in [
        "<ObjectPresentation/>",
        "<ExtendedObjectPresentation/>",
        "<ListPresentation/>",
        "<ExtendedListPresentation/>",
        "<Explanation/>",
        "<DataHistory>DontUse</DataHistory>",
        "<UpdateDataHistoryImmediatelyAfterWrite>false</UpdateDataHistoryImmediatelyAfterWrite>",
        "<ExecuteAfterWriteDataHistoryVersionProcessing>false</ExecuteAfterWriteDataHistoryVersionProcessing>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
}

pub fn emit_meta_exchange_plan_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    let code_length = 9;
    let description_length = 100;
    lines.push(format!("{indent}<CodeLength>{code_length}</CodeLength>"));
    lines.push(format!(
        "{indent}<CodeAllowedLength>{}</CodeAllowedLength>",
        unica_xml_format::text::escape_xml("Variable")
    ));
    lines.push(format!(
        "{indent}<DescriptionLength>{description_length}</DescriptionLength>"
    ));
    lines.push(format!(
        "{indent}<DefaultPresentation>{}</DefaultPresentation>",
        unica_xml_format::text::escape_xml("AsDescription")
    ));
    lines.push(format!(
        "{indent}<EditType>{}</EditType>",
        unica_xml_format::text::escape_xml("InDialog")
    ));
    let quick_choice = false;
    lines.push(format!("{indent}<QuickChoice>{quick_choice}</QuickChoice>"));
    lines.push(format!(
        "{indent}<ChoiceMode>{}</ChoiceMode>",
        unica_xml_format::text::escape_xml("BothWays")
    ));
    lines.push(format!("{indent}<InputByString>"));
    lines.push(format!(
        "{indent}\t<xr:Field>{}</xr:Field>",
        unica_xml_format::text::escape_xml(&format!(
            "ExchangePlan.{obj_name}.StandardAttribute.Description"
        ))
    ));
    lines.push(format!(
        "{indent}\t<xr:Field>{}</xr:Field>",
        unica_xml_format::text::escape_xml(&format!(
            "ExchangePlan.{obj_name}.StandardAttribute.Code"
        ))
    ));
    lines.push(format!("{indent}</InputByString>"));
    for line in [
        "<SearchStringModeOnInputByString>Begin</SearchStringModeOnInputByString>",
        "<FullTextSearchOnInputByString>DontUse</FullTextSearchOnInputByString>",
        "<ChoiceDataGetModeOnInputByString>Directly</ChoiceDataGetModeOnInputByString>",
        "<DefaultObjectForm/>",
        "<DefaultListForm/>",
        "<DefaultChoiceForm/>",
        "<AuxiliaryObjectForm/>",
        "<AuxiliaryListForm/>",
        "<AuxiliaryChoiceForm/>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
    emit_meta_standard_attributes(lines, indent, "ExchangePlan");
    lines.push(format!("{indent}<Characteristics/>"));
    lines.push(format!("{indent}<BasedOn/>"));
    let distributed = false;
    let include_ext = false;
    lines.push(format!(
        "{indent}<DistributedInfoBase>{distributed}</DistributedInfoBase>"
    ));
    lines.push(format!(
        "{indent}<IncludeConfigurationExtensions>{include_ext}</IncludeConfigurationExtensions>"
    ));
    for line in [
        "<CreateOnInput>DontUse</CreateOnInput>",
        "<ChoiceHistoryOnInput>Auto</ChoiceHistoryOnInput>",
        "<IncludeHelpInContents>false</IncludeHelpInContents>",
        "<DataLockFields/>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
    lines.push(format!(
        "{indent}<DataLockControlMode>{}</DataLockControlMode>",
        unica_xml_format::text::escape_xml("Automatic")
    ));
    lines.push(format!(
        "{indent}<FullTextSearch>{}</FullTextSearch>",
        unica_xml_format::text::escape_xml("Use")
    ));
    for line in [
        "<ObjectPresentation/>",
        "<ExtendedObjectPresentation/>",
        "<ListPresentation/>",
        "<ExtendedListPresentation/>",
        "<Explanation/>",
        "<DataHistory>DontUse</DataHistory>",
        "<UpdateDataHistoryImmediatelyAfterWrite>false</UpdateDataHistoryImmediatelyAfterWrite>",
        "<ExecuteAfterWriteDataHistoryVersionProcessing>false</ExecuteAfterWriteDataHistoryVersionProcessing>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
}

pub fn emit_meta_document_journal_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    for tag in ["DefaultForm", "AuxiliaryForm"] {
        emit_meta_optional_text(lines, indent, tag, None);
    }
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    if defn.registered_documents.is_empty() {
        emit_empty_meta_object_refs(lines, indent, "RegisteredDocuments");
    } else {
        lines.push(format!("{indent}<RegisteredDocuments>"));
        for document in &defn.registered_documents {
            lines.push(format!(
                "{indent}\t<xr:Item xsi:type=\"xr:MDObjectRef\">{}</xr:Item>",
                unica_xml_format::text::escape_xml(document)
            ));
        }
        lines.push(format!("{indent}</RegisteredDocuments>"));
    }
    lines.push(format!(
        "{indent}<IncludeHelpInContents>false</IncludeHelpInContents>"
    ));
    emit_meta_standard_attributes(lines, indent, "DocumentJournal");
    lines.push(format!("{indent}<ListPresentation/>"));
    lines.push(format!("{indent}<ExtendedListPresentation/>"));
    lines.push(format!("{indent}<Explanation/>"));
}

pub fn emit_meta_report_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>true</UseStandardCommands>"
    ));
    for tag in [
        "DefaultForm",
        "AuxiliaryForm",
        "MainDataCompositionSchema",
        "DefaultSettingsForm",
        "AuxiliarySettingsForm",
        "DefaultVariantForm",
    ] {
        emit_meta_optional_text(lines, indent, tag, None);
    }
    for line in [
        "<VariantsStorage/>",
        "<SettingsStorage/>",
        "<IncludeHelpInContents>false</IncludeHelpInContents>",
        "<ExtendedPresentation/>",
        "<Explanation/>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
}

pub fn emit_meta_data_processor_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!(
        "{indent}<UseStandardCommands>false</UseStandardCommands>"
    ));
    emit_meta_optional_text(lines, indent, "DefaultForm", None);
    emit_meta_optional_text(lines, indent, "AuxiliaryForm", None);
    lines.push(format!(
        "{indent}<IncludeHelpInContents>false</IncludeHelpInContents>"
    ));
    lines.push(format!("{indent}<ExtendedPresentation/>"));
    lines.push(format!("{indent}<Explanation/>"));
}

pub fn emit_meta_scheduled_job_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    let method_name =
        canonical_common_module_method(defn.method_name.as_deref().unwrap_or_default());
    lines.push(format!(
        "{indent}<MethodName>{}</MethodName>",
        unica_xml_format::text::escape_xml(&method_name)
    ));
    lines.push(format!(
        "{indent}<Description>{}</Description>",
        unica_xml_format::text::escape_xml(synonym)
    ));
    emit_meta_optional_text(lines, indent, "Key", None);
    let use_job = false;
    let predefined = false;
    let restart_count = 3;
    let restart_interval = 10;
    lines.push(format!("{indent}<Use>{use_job}</Use>"));
    lines.push(format!("{indent}<Predefined>{predefined}</Predefined>"));
    lines.push(format!(
        "{indent}<RestartCountOnFailure>{restart_count}</RestartCountOnFailure>"
    ));
    lines.push(format!(
        "{indent}<RestartIntervalOnFailure>{restart_interval}</RestartIntervalOnFailure>"
    ));
}

pub fn emit_meta_event_subscription_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    let sources = defn.sources.clone();
    if sources.is_empty() {
        lines.push(format!("{indent}<Source/>"));
    } else {
        lines.push(format!("{indent}<Source>"));
        let source_types = sources
            .iter()
            .map(|source| crate::xml_model::MetadataXmlType::Configuration(source))
            .collect::<Vec<_>>();
        crate::xml_model::emit_metadata_xml_type_contents(
            lines,
            &format!("{indent}\t"),
            &source_types,
        );
        lines.push(format!("{indent}</Source>"));
    }
    emit_meta_optional_text(lines, indent, "Event", defn.event);
    let handler = canonical_common_module_method(defn.handler.as_deref().unwrap_or_default());
    lines.push(format!(
        "{indent}<Handler>{}</Handler>",
        unica_xml_format::text::escape_xml(&handler)
    ));
}

pub fn emit_meta_http_service_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    let root_url = obj_name.to_lowercase();
    lines.push(format!(
        "{indent}<RootURL>{}</RootURL>",
        unica_xml_format::text::escape_xml(&root_url)
    ));
    lines.push(format!(
        "{indent}<ReuseSessions>{}</ReuseSessions>",
        unica_xml_format::text::escape_xml("DontUse")
    ));
    let session_max_age = 20;
    lines.push(format!(
        "{indent}<SessionMaxAge>{session_max_age}</SessionMaxAge>"
    ));
}

pub fn emit_meta_web_service_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    emit_meta_optional_text(lines, indent, "Namespace", None);
    emit_meta_optional_text(lines, indent, "XDTOPackages", None);
    lines.push(format!(
        "{indent}<DescriptorFileName>{}</DescriptorFileName>",
        unica_xml_format::text::escape_xml("ws1.1cws")
    ));
    lines.push(format!(
        "{indent}<ReuseSessions>{}</ReuseSessions>",
        unica_xml_format::text::escape_xml("DontUse")
    ));
    let session_max_age = 20;
    lines.push(format!(
        "{indent}<SessionMaxAge>{session_max_age}</SessionMaxAge>"
    ));
}

pub fn emit_meta_common_module_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    // A newly added common module must have at least one execution context;
    // otherwise the typed object is structurally valid but cannot be borrowed
    // into an extension or used by code tooling. The typed minimal template
    // uses the server as its conservative executable default.
    let server = true;
    let server_call = false;
    let client_managed = false;
    lines.push(format!("{indent}<Global>{}</Global>", false));
    lines.push(format!(
        "{indent}<ClientManagedApplication>{client_managed}</ClientManagedApplication>"
    ));
    lines.push(format!("{indent}<Server>{server}</Server>"));
    lines.push(format!(
        "{indent}<ExternalConnection>{}</ExternalConnection>",
        false
    ));
    lines.push(format!(
        "{indent}<ClientOrdinaryApplication>{}</ClientOrdinaryApplication>",
        false
    ));
    lines.push(format!("{indent}<ServerCall>{server_call}</ServerCall>"));
    lines.push(format!("{indent}<Privileged>{}</Privileged>", false));
    lines.push(format!(
        "{indent}<ReturnValuesReuse>{}</ReturnValuesReuse>",
        unica_xml_format::text::escape_xml("DontUse")
    ));
}

/// Группа команд, как её создаёт Конфигуратор 8.3.27: представление `Auto`,
/// пустые подсказка и картинка, категория панели навигации.
pub fn emit_meta_command_group_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!("{indent}<Representation>Auto</Representation>"));
    lines.push(format!("{indent}<ToolTip/>"));
    lines.push(format!("{indent}<Picture/>"));
    lines.push(format!("{indent}<Category>NavigationPanel</Category>"));
}

pub fn emit_meta_defined_type_properties(
    lines: &mut Vec<String>,
    indent: &str,
    defn: &MetaTemplateDefinition,
    obj_name: &str,
    synonym: &str,
) {
    emit_meta_base_properties(lines, indent, defn, obj_name, synonym);
    lines.push(format!("{indent}<Type/>"));
}

pub fn emit_meta_optional_text(
    lines: &mut Vec<String>,
    indent: &str,
    tag: &str,
    value: Option<&str>,
) {
    match value.filter(|value| !value.is_empty()) {
        Some(value) => lines.push(format!(
            "{indent}<{tag}>{}</{tag}>",
            unica_xml_format::text::escape_xml(value)
        )),
        None => lines.push(format!("{indent}<{tag}/>")),
    }
}

pub fn emit_empty_meta_object_refs(lines: &mut Vec<String>, indent: &str, tag: &str) {
    lines.push(format!("{indent}<{tag}/>"));
}

pub fn canonical_common_module_method(value: &str) -> String {
    if value.is_empty() || value.starts_with("CommonModule.") {
        value.to_string()
    } else {
        format!("CommonModule.{value}")
    }
}

pub fn emit_meta_lock_search_presentation_tail(
    lines: &mut Vec<String>,
    indent: &str,
    full_text_search_default: &str,
) {
    lines.push(format!(
        "{indent}<IncludeHelpInContents>false</IncludeHelpInContents>"
    ));
    lines.push(format!("{indent}<DataLockFields/>"));
    lines.push(format!(
        "{indent}<DataLockControlMode>Automatic</DataLockControlMode>"
    ));
    lines.push(format!(
        "{indent}<FullTextSearch>{}</FullTextSearch>",
        unica_xml_format::text::escape_xml(full_text_search_default)
    ));
    for line in [
        "<ObjectPresentation/>",
        "<ExtendedObjectPresentation/>",
        "<ListPresentation/>",
        "<ExtendedListPresentation/>",
        "<Explanation/>",
        "<ChoiceHistoryOnInput>Auto</ChoiceHistoryOnInput>",
        "<DataHistory>DontUse</DataHistory>",
        "<UpdateDataHistoryImmediatelyAfterWrite>false</UpdateDataHistoryImmediatelyAfterWrite>",
        "<ExecuteAfterWriteDataHistoryVersionProcessing>false</ExecuteAfterWriteDataHistoryVersionProcessing>",
    ] {
        lines.push(format!("{indent}{line}"));
    }
}

pub fn emit_meta_register_tail(
    lines: &mut Vec<String>,
    indent: &str,
    _defn: &MetaTemplateDefinition,
) {
    lines.push(format!(
        "{indent}<DataLockControlMode>{}</DataLockControlMode>",
        unica_xml_format::text::escape_xml("Automatic")
    ));
    lines.push(format!(
        "{indent}<FullTextSearch>{}</FullTextSearch>",
        unica_xml_format::text::escape_xml("Use")
    ));
}

pub fn emit_meta_number_properties(
    lines: &mut Vec<String>,
    indent: &str,
    _defn: &MetaTemplateDefinition,
    default_number_length: i64,
) {
    lines.push(format!(
        "{indent}<NumberType>{}</NumberType>",
        unica_xml_format::text::escape_xml("String")
    ));
    let number_length = default_number_length;
    lines.push(format!(
        "{indent}<NumberLength>{number_length}</NumberLength>"
    ));
    lines.push(format!(
        "{indent}<NumberAllowedLength>{}</NumberAllowedLength>",
        unica_xml_format::text::escape_xml("Variable")
    ));
    let check_unique = true;
    let autonumbering = true;
    lines.push(format!("{indent}<CheckUnique>{check_unique}</CheckUnique>"));
    lines.push(format!(
        "{indent}<Autonumbering>{autonumbering}</Autonumbering>"
    ));
}

pub struct MetadataEnumValueTemplate {
    pub name: String,
    pub synonym: String,
    pub comment: String,
}

pub fn emit_meta_enum_value<F>(
    lines: &mut Vec<String>,
    indent: &str,
    value: &MetadataEnumValueTemplate,
    lang: &str,
    next_uuid: &mut F,
) where
    F: FnMut() -> String,
{
    lines.push(format!("{indent}<EnumValue uuid=\"{}\">", next_uuid()));
    lines.push(format!("{indent}\t<Properties>"));
    lines.push(format!(
        "{indent}\t\t<Name>{}</Name>",
        unica_xml_format::text::escape_xml(&value.name)
    ));
    crate::xml_model::emit_meta_mltext(
        lines,
        &format!("{indent}\t\t"),
        "Synonym",
        lang,
        &value.synonym,
    );
    if value.comment.is_empty() {
        lines.push(format!("{indent}\t\t<Comment/>"));
    } else {
        lines.push(format!(
            "{indent}\t\t<Comment>{}</Comment>",
            unica_xml_format::text::escape_xml(&value.comment)
        ));
    }
    lines.push(format!("{indent}\t</Properties>"));
    lines.push(format!("{indent}</EnumValue>"));
}

pub fn emit_meta_register_field<F>(
    lines: &mut Vec<String>,
    indent: &str,
    field_tag: &str,
    attr: &MetadataAttributeTemplate,
    register_type: &str,
    lang: &str,
    next_uuid: &mut F,
) where
    F: FnMut() -> String,
{
    lines.push(format!("{indent}<{field_tag} uuid=\"{}\">", next_uuid()));
    lines.push(format!("{indent}\t<Properties>"));
    lines.push(format!(
        "{indent}\t\t<Name>{}</Name>",
        unica_xml_format::text::escape_xml(&attr.name)
    ));
    crate::xml_model::emit_meta_mltext(
        lines,
        &format!("{indent}\t\t"),
        "Synonym",
        lang,
        &attr.synonym,
    );
    lines.push(format!("{indent}\t\t<Comment/>"));
    let type_indent = format!("{indent}\t\t");
    lines.push(format!("{type_indent}<Type>"));
    if field_tag == "Resource" {
        lines.push(format!("{type_indent}\t<v8:Type>xs:decimal</v8:Type>"));
        lines.push(format!("{type_indent}\t<v8:NumberQualifiers>"));
        lines.push(format!("{type_indent}\t\t<v8:Digits>15</v8:Digits>"));
        lines.push(format!(
            "{type_indent}\t\t<v8:FractionDigits>2</v8:FractionDigits>"
        ));
        lines.push(format!(
            "{type_indent}\t\t<v8:AllowedSign>Any</v8:AllowedSign>"
        ));
        lines.push(format!("{type_indent}\t</v8:NumberQualifiers>"));
    } else {
        lines.push(format!("{type_indent}\t<v8:Type>xs:string</v8:Type>"));
        lines.push(format!("{type_indent}\t<v8:StringQualifiers>"));
        lines.push(format!("{type_indent}\t\t<v8:Length>10</v8:Length>"));
        lines.push(format!(
            "{type_indent}\t\t<v8:AllowedLength>Variable</v8:AllowedLength>"
        ));
        lines.push(format!("{type_indent}\t</v8:StringQualifiers>"));
    }
    lines.push(format!("{type_indent}</Type>"));
    for line in [
        "<PasswordMode>false</PasswordMode>",
        "<Format/>",
        "<EditFormat/>",
        "<ToolTip/>",
        "<MarkNegatives>false</MarkNegatives>",
        "<Mask/>",
    ] {
        lines.push(format!("{indent}\t\t{line}"));
    }
    lines.push(format!("{indent}\t\t<MultiLine>false</MultiLine>"));
    lines.push(format!("{indent}\t\t<ExtendedEdit>false</ExtendedEdit>"));
    lines.push(format!("{indent}\t\t<MinValue xsi:nil=\"true\"/>"));
    lines.push(format!("{indent}\t\t<MaxValue xsi:nil=\"true\"/>"));
    if register_type == "InformationRegister" {
        lines.push(format!(
            "{indent}\t\t<FillFromFillingValue>false</FillFromFillingValue>"
        ));
        lines.push(format!("{indent}\t\t<FillValue xsi:nil=\"true\"/>"));
    }
    let fill_checking = if attr.required {
        "ShowError"
    } else {
        "DontCheck"
    };
    lines.push(format!(
        "{indent}\t\t<FillChecking>{}</FillChecking>",
        unica_xml_format::text::escape_xml(fill_checking)
    ));
    for line in [
        "<ChoiceFoldersAndItems>Items</ChoiceFoldersAndItems>",
        "<ChoiceParameterLinks/>",
        "<ChoiceParameters/>",
        "<QuickChoice>Auto</QuickChoice>",
        "<CreateOnInput>Auto</CreateOnInput>",
        "<ChoiceForm/>",
        "<LinkByType/>",
        "<ChoiceHistoryOnInput>Auto</ChoiceHistoryOnInput>",
    ] {
        lines.push(format!("{indent}\t\t{line}"));
    }
    if register_type == "AccountingRegister" {
        lines.push(format!("{indent}\t\t<Balance>true</Balance>"));
        lines.push(format!("{indent}\t\t<AccountingFlag/>"));
        if field_tag == "Resource" {
            lines.push(format!("{indent}\t\t<ExtDimensionAccountingFlag/>"));
        }
    }
    if field_tag == "Dimension" {
        if register_type == "InformationRegister" {
            lines.push(format!("{indent}\t\t<Master>false</Master>"));
            lines.push(format!("{indent}\t\t<MainFilter>false</MainFilter>"));
        }
        if matches!(
            register_type,
            "InformationRegister"
                | "AccumulationRegister"
                | "AccountingRegister"
                | "CalculationRegister"
        ) {
            lines.push(format!(
                "{indent}\t\t<DenyIncompleteValues>false</DenyIncompleteValues>"
            ));
        }
        if register_type == "CalculationRegister" {
            lines.push(format!("{indent}\t\t<BaseDimension>false</BaseDimension>"));
            lines.push(format!("{indent}\t\t<ScheduleLink/>"));
        }
    }
    if field_tag == "Dimension" || register_type == "InformationRegister" {
        lines.push(format!("{indent}\t\t<Indexing>DontIndex</Indexing>"));
    }
    lines.push(format!("{indent}\t\t<FullTextSearch>Use</FullTextSearch>"));
    if field_tag == "Dimension" && register_type == "AccumulationRegister" {
        lines.push(format!("{indent}\t\t<UseInTotals>true</UseInTotals>"));
    }
    if register_type == "InformationRegister" {
        lines.push(format!("{indent}\t\t<DataHistory>Use</DataHistory>"));
        if field_tag == "Dimension" {
            lines.push(format!(
                "{indent}\t\t<TypeReductionMode>TransformValues</TypeReductionMode>"
            ));
        }
    }
    lines.push(format!("{indent}\t</Properties>"));
    lines.push(format!("{indent}</{field_tag}>"));
}

pub fn emit_meta_standard_attributes(lines: &mut Vec<String>, indent: &str, object_type: &str) {
    let attrs = metadata_standard_attribute_names(object_type);
    if attrs.is_empty() {
        return;
    }
    lines.push(format!("{indent}<StandardAttributes>"));
    for attr in attrs {
        emit_meta_standard_attribute(lines, &format!("{indent}\t"), object_type, attr);
    }
    lines.push(format!("{indent}</StandardAttributes>"));
}

pub fn metadata_standard_attribute_names(object_type: &str) -> &'static [&'static str] {
    match object_type {
        "Catalog" => &[
            "PredefinedDataName",
            "Predefined",
            "Ref",
            "DeletionMark",
            "IsFolder",
            "Owner",
            "Parent",
            "Description",
            "Code",
        ],
        "Document" => &["Posted", "Ref", "DeletionMark", "Date", "Number"],
        "Enum" => &["Order", "Ref"],
        "InformationRegister" => &["Active", "LineNumber", "Recorder", "Period"],
        "AccumulationRegister" => &["RecordType", "Active", "LineNumber", "Recorder", "Period"],
        "AccountingRegister" => &[
            "Account",
            "RecordType",
            "Active",
            "LineNumber",
            "Recorder",
            "Period",
        ],
        "CalculationRegister" => &[
            "RegistrationPeriod",
            "ReversingEntry",
            "Active",
            "EndOfBasePeriod",
            "BegOfBasePeriod",
            "EndOfActionPeriod",
            "BegOfActionPeriod",
            "ActionPeriod",
            "CalculationType",
            "LineNumber",
            "Recorder",
        ],
        "ChartOfAccounts" => &[
            "PredefinedDataName",
            "Order",
            "OffBalance",
            "Type",
            "Description",
            "Code",
            "Parent",
            "Predefined",
            "DeletionMark",
            "Ref",
        ],
        "ChartOfCharacteristicTypes" => &[
            "PredefinedDataName",
            "ValueType",
            "Description",
            "Code",
            "IsFolder",
            "Parent",
            "Predefined",
            "DeletionMark",
            "Ref",
        ],
        "ChartOfCalculationTypes" => &[
            "PredefinedDataName",
            "Predefined",
            "Ref",
            "DeletionMark",
            "ActionPeriodIsBasic",
            "Description",
            "Code",
        ],
        "BusinessProcess" => &[
            "Started",
            "HeadTask",
            "Completed",
            "Ref",
            "DeletionMark",
            "Date",
            "Number",
        ],
        "Task" => &[
            "Executed",
            "Description",
            "RoutePoint",
            "BusinessProcess",
            "Ref",
            "DeletionMark",
            "Date",
            "Number",
        ],
        "ExchangePlan" => &[
            "ExchangeDate",
            "ThisNode",
            "ReceivedNo",
            "SentNo",
            "Ref",
            "DeletionMark",
            "Description",
            "Code",
        ],
        "DocumentJournal" => &["Type", "Ref", "Date", "Posted", "DeletionMark", "Number"],
        "TabularSection" => &["LineNumber"],
        _ => &[],
    }
}

pub fn meta_standard_attribute_type_reduction_mode(
    object_type: &str,
    attr_name: &str,
) -> Option<&'static str> {
    if object_type == "Catalog" && attr_name == "Owner" {
        Some("Deny")
    } else {
        Some("TransformValues")
    }
}

pub fn emit_meta_standard_attribute(
    lines: &mut Vec<String>,
    indent: &str,
    object_type: &str,
    attr_name: &str,
) {
    emit_meta_standard_attribute_with_checking(lines, indent, object_type, attr_name, "DontCheck");
}

pub(crate) fn emit_meta_standard_attribute_with_checking(
    lines: &mut Vec<String>,
    indent: &str,
    object_type: &str,
    attr_name: &str,
    checking: &str,
) {
    lines.push(format!(
        "{indent}<xr:StandardAttribute name=\"{}\">",
        unica_xml_format::text::escape_xml(attr_name)
    ));
    lines.push(format!("{indent}\t<xr:LinkByType/>"));
    lines.push(format!(
        "{indent}\t<xr:FillChecking>{checking}</xr:FillChecking>"
    ));
    for line in [
        "<xr:MultiLine>false</xr:MultiLine>",
        "<xr:FillFromFillingValue>false</xr:FillFromFillingValue>",
        "<xr:CreateOnInput>Auto</xr:CreateOnInput>",
    ] {
        lines.push(format!("{indent}\t{line}"));
    }
    if let Some(mode) = meta_standard_attribute_type_reduction_mode(object_type, attr_name) {
        lines.push(format!(
            "{indent}\t<xr:TypeReductionMode>{}</xr:TypeReductionMode>",
            unica_xml_format::text::escape_xml(mode)
        ));
    }
    for line in [
        "<xr:MaxValue xsi:nil=\"true\"/>",
        "<xr:ToolTip/>",
        "<xr:ExtendedEdit>false</xr:ExtendedEdit>",
        "<xr:Format/>",
        "<xr:ChoiceForm/>",
        "<xr:QuickChoice>Auto</xr:QuickChoice>",
        "<xr:ChoiceHistoryOnInput>Auto</xr:ChoiceHistoryOnInput>",
        "<xr:EditFormat/>",
        "<xr:PasswordMode>false</xr:PasswordMode>",
        "<xr:DataHistory>Use</xr:DataHistory>",
        "<xr:MarkNegatives>false</xr:MarkNegatives>",
        "<xr:MinValue xsi:nil=\"true\"/>",
        "<xr:Synonym/>",
        "<xr:Comment/>",
        "<xr:FullTextSearch>Use</xr:FullTextSearch>",
        "<xr:ChoiceParameterLinks/>",
        "<xr:FillValue xsi:nil=\"true\"/>",
        "<xr:Mask/>",
        "<xr:ChoiceParameters/>",
    ] {
        lines.push(format!("{indent}\t{line}"));
    }
    lines.push(format!("{indent}</xr:StandardAttribute>"));
}

#[derive(Clone)]
pub struct MetadataAttributeTemplate {
    pub name: String,
    pub synonym: String,
    pub required: bool,
}

pub struct MetadataTabularSectionTemplate {
    pub name: String,
    pub columns: Vec<MetadataAttributeTemplate>,
}

pub fn emit_meta_attribute<F>(
    lines: &mut Vec<String>,
    indent: &str,
    attr: &MetadataAttributeTemplate,
    context: &str,
    lang: &str,
    next_uuid: &mut F,
) where
    F: FnMut() -> String,
{
    lines.push(format!("{indent}<Attribute uuid=\"{}\">", next_uuid()));
    lines.push(format!("{indent}\t<Properties>"));
    lines.push(format!(
        "{indent}\t\t<Name>{}</Name>",
        unica_xml_format::text::escape_xml(&attr.name)
    ));
    crate::xml_model::emit_meta_mltext(
        lines,
        &format!("{indent}\t\t"),
        "Synonym",
        lang,
        &attr.synonym,
    );
    lines.push(format!("{indent}\t\t<Comment/>"));
    crate::xml_model::emit_meta_typed_value_type(
        lines,
        &format!("{indent}\t\t"),
        &unica_metadata::MetadataType {
            variants: vec![unica_metadata::MetadataTypeVariant::String {
                length: 0,
                allowed_length: unica_metadata::StringLengthMode::Variable,
            }],
        },
    );
    lines.push(format!("{indent}\t\t<PasswordMode>false</PasswordMode>"));
    lines.push(format!("{indent}\t\t<Format/>"));
    lines.push(format!("{indent}\t\t<EditFormat/>"));
    lines.push(format!("{indent}\t\t<ToolTip/>"));
    lines.push(format!("{indent}\t\t<MarkNegatives>false</MarkNegatives>"));
    lines.push(format!("{indent}\t\t<Mask/>"));
    lines.push(format!("{indent}\t\t<MultiLine>false</MultiLine>"));
    lines.push(format!("{indent}\t\t<ExtendedEdit>false</ExtendedEdit>"));
    lines.push(format!("{indent}\t\t<MinValue xsi:nil=\"true\"/>"));
    lines.push(format!("{indent}\t\t<MaxValue xsi:nil=\"true\"/>"));
    if !matches!(context, "tabular" | "processor" | "register-other") {
        lines.push(format!(
            "{indent}\t\t<FillFromFillingValue>false</FillFromFillingValue>"
        ));
    }
    if !matches!(context, "tabular" | "processor" | "register-other") {
        lines.push(format!("{indent}\t\t<FillValue xsi:nil=\"true\"/>"));
    }
    let fill_checking = if attr.required {
        "ShowError"
    } else {
        "DontCheck"
    };
    lines.push(format!(
        "{indent}\t\t<FillChecking>{}</FillChecking>",
        unica_xml_format::text::escape_xml(fill_checking)
    ));
    for line in [
        "<ChoiceFoldersAndItems>Items</ChoiceFoldersAndItems>",
        "<ChoiceParameterLinks/>",
        "<ChoiceParameters/>",
        "<QuickChoice>Auto</QuickChoice>",
        "<CreateOnInput>Auto</CreateOnInput>",
        "<ChoiceForm/>",
        "<LinkByType/>",
    ] {
        lines.push(format!("{indent}\t\t{line}"));
    }
    lines.push(format!(
        "{indent}\t\t<ChoiceHistoryOnInput>Auto</ChoiceHistoryOnInput>"
    ));
    // 8.3.27 writes `Use` for the header attributes of hierarchical kinds
    // that distinguish folders from items: a catalog before `Indexing`,
    // characteristic types after it.
    let use_line = format!("{indent}\t\t<Use>ForItem</Use>");
    if context == "catalog" {
        lines.push(use_line.clone());
    }
    if !matches!(context, "processor" | "processor-tabular") {
        lines.push(format!("{indent}\t\t<Indexing>DontIndex</Indexing>"));
        if context == "chart-characteristic" {
            lines.push(use_line);
        }
        lines.push(format!("{indent}\t\t<FullTextSearch>Use</FullTextSearch>"));
        if context != "register-other" {
            lines.push(format!("{indent}\t\t<DataHistory>Use</DataHistory>"));
        }
    }
    lines.push(format!("{indent}\t</Properties>"));
    lines.push(format!("{indent}</Attribute>"));
}

pub fn meta_attribute_context(object_type: &str) -> &'static str {
    match object_type {
        "Catalog" => "catalog",
        "Document" => "document",
        "Report" | "DataProcessor" | "ExternalReport" | "ExternalDataProcessor" => "processor",
        // A chart header attribute has the full field profile of an object
        // attribute in the 8.3.27 export; characteristic types add `Use`.
        "ChartOfAccounts" | "ChartOfCalculationTypes" => "chart",
        "ChartOfCharacteristicTypes" => "chart-characteristic",
        "InformationRegister" => "register-info",
        "AccumulationRegister" | "AccountingRegister" | "CalculationRegister" => "register-other",
        _ => "object",
    }
}

/// Profile of an attribute nested in a tabular section of `object_type`.
///
/// Both writers of tabular-section attributes — a section created with its
/// columns and a column added to an existing section — take it from here, so
/// they cannot drift apart.
pub fn meta_tabular_attribute_context(object_type: &str) -> &'static str {
    if matches!(object_type, "DataProcessor" | "Report") {
        "processor-tabular"
    } else {
        "tabular"
    }
}

pub fn emit_meta_tabular_section<F>(
    lines: &mut Vec<String>,
    indent: &str,
    section: &MetadataTabularSectionTemplate,
    object_type: &str,
    object_name: &str,
    lang: &str,
    next_uuid: &mut F,
) where
    F: FnMut() -> String,
{
    lines.push(format!("{indent}<TabularSection uuid=\"{}\">", next_uuid()));
    let type_prefix = format!("{object_type}TabularSection");
    let row_prefix = format!("{object_type}TabularSectionRow");
    let generated_type_name = unica_xml_format::text::escape_xml(&format!(
        "{type_prefix}.{object_name}.{}",
        section.name
    ));
    let generated_row_name =
        unica_xml_format::text::escape_xml(&format!("{row_prefix}.{object_name}.{}", section.name));
    lines.push(format!("{indent}\t<InternalInfo>"));
    lines.push(format!(
        "{indent}\t\t<xr:GeneratedType name=\"{generated_type_name}\" category=\"TabularSection\">"
    ));
    lines.push(format!(
        "{indent}\t\t\t<xr:TypeId>{}</xr:TypeId>",
        next_uuid()
    ));
    lines.push(format!(
        "{indent}\t\t\t<xr:ValueId>{}</xr:ValueId>",
        next_uuid()
    ));
    lines.push(format!("{indent}\t\t</xr:GeneratedType>"));
    lines.push(format!(
        "{indent}\t\t<xr:GeneratedType name=\"{generated_row_name}\" category=\"TabularSectionRow\">"
    ));
    lines.push(format!(
        "{indent}\t\t\t<xr:TypeId>{}</xr:TypeId>",
        next_uuid()
    ));
    lines.push(format!(
        "{indent}\t\t\t<xr:ValueId>{}</xr:ValueId>",
        next_uuid()
    ));
    lines.push(format!("{indent}\t\t</xr:GeneratedType>"));
    lines.push(format!("{indent}\t</InternalInfo>"));
    lines.push(format!("{indent}\t<Properties>"));
    lines.push(format!(
        "{indent}\t\t<Name>{}</Name>",
        unica_xml_format::text::escape_xml(&section.name)
    ));
    crate::xml_model::emit_meta_mltext(
        lines,
        &format!("{indent}\t\t"),
        "Synonym",
        lang,
        &split_meta_camel_case(&section.name),
    );
    lines.push(format!("{indent}\t\t<Comment/>"));
    lines.push(format!("{indent}\t\t<ToolTip/>"));
    lines.push(format!(
        "{indent}\t\t<FillChecking>DontCheck</FillChecking>"
    ));
    emit_meta_standard_attributes(lines, &format!("{indent}\t\t"), "TabularSection");
    // The 8.3.27 export writes `Use` (hierarchical owners only) before
    // `LineNumberLength` (#1385).
    if matches!(object_type, "Catalog" | "ChartOfCharacteristicTypes") {
        lines.push(format!("{indent}\t\t<Use>ForItem</Use>"));
    }
    if meta_line_number_length_is_applicable(object_type) {
        lines.push(format!(
            "{indent}\t\t<LineNumberLength>9</LineNumberLength>"
        ));
    }
    lines.push(format!("{indent}\t</Properties>"));
    if section.columns.is_empty() {
        lines.push(format!("{indent}\t<ChildObjects/>"));
        lines.push(format!("{indent}</TabularSection>"));
        return;
    }
    lines.push(format!("{indent}\t<ChildObjects>"));
    for column in &section.columns {
        emit_meta_attribute(
            lines,
            &format!("{indent}\t\t"),
            column,
            meta_tabular_attribute_context(object_type),
            lang,
            next_uuid,
        );
    }
    lines.push(format!("{indent}\t</ChildObjects>"));
    lines.push(format!("{indent}</TabularSection>"));
}

pub fn meta_line_number_length_is_applicable(object_type: &str) -> bool {
    !matches!(
        object_type,
        "Report" | "DataProcessor" | "ExternalReport" | "ExternalDataProcessor"
    )
}

pub fn split_meta_camel_case(name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    let mut result = String::new();
    let mut previous: Option<char> = None;
    for ch in name.chars() {
        if previous.is_some_and(|previous| meta_synonym_word_boundary(previous, ch)) {
            result.push(' ');
        }
        result.push(ch);
        previous = Some(ch);
    }
    let mut chars = result.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first, chars.as_str().to_lowercase()),
        None => result,
    }
}

/// A generated synonym breaks a word where the platform name itself changes
/// class: after a lowercase letter before an uppercase one, and on both sides of
/// a digit run. A digit is neither uppercase nor lowercase, so without the
/// second rule `SumFor30Days` would keep its digits glued to the words around
/// them once the tail is lowercased.
pub fn meta_synonym_word_boundary(previous: char, current: char) -> bool {
    if previous.is_lowercase() && current.is_uppercase() {
        return true;
    }
    (previous.is_alphabetic() && current.is_ascii_digit())
        || (previous.is_ascii_digit() && current.is_alphabetic())
}

pub fn minimal_object<G>(
    source: &MetadataTemplateSource<'_, G>,
    kind: CreatableKind,
    name: &str,
    overrides: MetadataTemplateOperationOverrides,
    source_set: &str,
    language: &str,
) -> Result<MetadataPostImage<G>, unica_metadata::request::MetaFailure> {
    if !unica_metadata::identifier::is_1c_identifier(name) {
        return Err(MetaDiagnostic::error(
            MetaDiagnosticCode::InvalidArguments,
            format!("metadata name `{name}` is not a valid 1C identifier"),
        )
        .with_field("name")
        .into());
    }
    let metadata_path = MetadataAddress::parse_logical(&format!("{}.{name}", kind.as_str()))
        .map_err(|_| {
            unica_metadata::request::MetaFailure::from(
                MetaDiagnostic::error(
                    MetaDiagnosticCode::InvalidArguments,
                    "metadata creation target is not a canonical logical address",
                )
                .with_field("name"),
            )
        })?;
    let context = match kind {
        CreatableKind::Typed(typed) => MinimalTemplateContext::from_source(
            source,
            typed,
            name,
            overrides.clone(),
            source_set,
            language,
        )?,
        CreatableKind::Declared(_) => {
            let mut context = MinimalTemplateContext::without_dependencies(language);
            if let Some(prefix) = kind
                .template()
                .and_then(|template| template.numbered_language_code)
            {
                let mut codes = Vec::new();
                for language in registered_names(source.owner_preimage, "Language") {
                    let file = read_dependency(
                        source,
                        "Language",
                        &language,
                        MetadataTemplateFileMode::Guard,
                        None,
                    )?;
                    let code = crate::language_code::read_code(&file.bytes).map_err(|message| {
                        template_failure(
                            &metadata_path,
                            format!(
                                "language `{language}` has no readable LanguageCode: {message}"
                            ),
                        )
                    })?;
                    codes.push(code);
                    context.dependencies.push(file);
                }
                let codes = overrides.language_codes.clone().unwrap_or(codes);
                context.new_language_code = Some(first_free_language_code(prefix, &codes));
            }
            context
        }
    };
    let (xml, _) = minimal_metadata_xml_with_inputs(
        kind,
        name,
        source.format_version,
        &context,
        overrides.creation_type.as_ref(),
        overrides.creation_namespace.as_deref(),
        source.fresh_uuid,
    )
    .map_err(|message| template_failure(&metadata_path, message))?;
    let layout = creatable_layout(kind);
    let mut files = vec![MetadataTemplateFile {
        role: MetadataTemplateFileRole::Descriptor,
        mode: MetadataTemplateFileMode::Create,
        relative_path: PathBuf::from(layout.directory).join(format!("{name}.xml")),
        bytes: with_utf8_bom(xml.as_bytes()),
        preimage: None,
        guard_handle: None,
        edit: None,
    }];
    let ext = PathBuf::from(layout.directory).join(name).join("Ext");
    for module in kind.typed().map_or(&[][..], minimal_module_files) {
        files.push(MetadataTemplateFile {
            role: MetadataTemplateFileRole::Module,
            mode: MetadataTemplateFileMode::Create,
            relative_path: ext.join(module),
            bytes: with_utf8_bom(&[]),
            preimage: None,
            guard_handle: None,
            edit: None,
        });
    }
    if let Some(module) = kind.template().and_then(|template| template.module) {
        let variant = match overrides.script_variant {
            Some(variant) => variant,
            None => unica_source_designer::language::script_variant(source.owner_preimage)
                .map_err(|message| template_failure(&metadata_path, message))?,
        };
        let text = match variant {
            unica_source_contract::ScriptVariant::English => module.english,
            unica_source_contract::ScriptVariant::Russian => module.russian,
        };
        files.push(MetadataTemplateFile {
            role: MetadataTemplateFileRole::Module,
            mode: MetadataTemplateFileMode::Create,
            relative_path: ext.join(module.file),
            bytes: with_utf8_bom(text.as_bytes()),
            preimage: None,
            guard_handle: None,
            edit: None,
        });
    }
    let auxiliary = kind.typed().map_or_else(Vec::new, |kind| {
        minimal_auxiliary_files(kind, source.format_version)
    });
    for (file_name, auxiliary_kind, content) in auxiliary {
        files.push(MetadataTemplateFile {
            role: MetadataTemplateFileRole::AuxiliaryXml(auxiliary_kind),
            mode: MetadataTemplateFileMode::Create,
            relative_path: ext.join(file_name),
            bytes: with_utf8_bom(content.as_bytes()),
            preimage: None,
            guard_handle: None,
            edit: None,
        });
    }
    files.extend(context.dependencies);
    Ok(MetadataPostImage {
        metadata_path,
        files,
    })
}

#[cfg(any(test, feature = "test-support"))]
fn metadata_fixture_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod typed_template_tests {
    use super::*;

    fn context() -> MinimalTemplateContext {
        MinimalTemplateContext {
            chart_of_accounts: Some("ChartOfAccounts.MetaAddAccounts".to_string()),
            chart_of_calculation_types: Some(
                "ChartOfCalculationTypes.MetaAddCalculationTypes".to_string(),
            ),
            task: Some("Task.MetaAddTask".to_string()),
            registered_documents: vec!["Document.MetaAddDocument".to_string()],
            method_name: Some("CommonModule.MetaAddHandlers.Run".to_string()),
            event_source: Some("CatalogRef.MetaAddSource".to_string()),
            event_handler: Some("CommonModule.MetaAddHandlers.Handle".to_string()),
            event: Some("BeforeWrite"),
            dependencies: Vec::new(),
            language: "ru".to_string(),
            new_language_code: Some("ru1".to_string()),
        }
    }

    /// The Configurator 8.3.27 gives new languages «ru1», then «ru2»,
    /// whatever the languages of the configuration: the first free number.
    #[test]
    fn new_language_takes_the_first_free_numbered_code() {
        let codes = |codes: &[&str]| {
            codes
                .iter()
                .map(|code| code.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(first_free_language_code("ru", &codes(&["ru", "en"])), "ru1");
        assert_eq!(
            first_free_language_code("ru", &codes(&["ru", "ru1"])),
            "ru2"
        );
        assert_eq!(
            first_free_language_code("ru", &codes(&["en", "ru2"])),
            "ru1"
        );
        assert_eq!(first_free_language_code("ru", &codes(&["RU1"])), "ru2");
    }

    #[test]
    fn document_register_record_accepts_both_self_closing_spellings() {
        for empty in ["<RegisterRecords/>", "<RegisterRecords />"] {
            let source = format!("<Properties>{empty}</Properties>");
            let updated =
                add_document_register_record(source.as_bytes(), "AccountingRegister.Ledger")
                    .expect("both platform self-closing spellings must be accepted");
            let updated = String::from_utf8(updated).unwrap();
            assert!(updated.contains(
                "<RegisterRecords><xr:Item xsi:type=\"xr:MDObjectRef\">AccountingRegister.Ledger</xr:Item></RegisterRecords>"
            ));
        }
    }

    #[test]
    fn typed_minimal_catalog_emits_parseable_platform_xml_for_every_creatable_kind() {
        let context = context();
        for kind in CreatableKind::all() {
            let name = format!("Typed{}", kind.as_str());
            let metadata_type = unica_metadata::MetadataType {
                variants: vec![unica_metadata::MetadataTypeVariant::Boolean],
            };
            let (xml, uuid) = minimal_metadata_xml_with_inputs(
                kind,
                &name,
                "2.20",
                &context,
                kind.requires_creation_type().then_some(&metadata_type),
                kind.requires_creation_namespace()
                    .then_some("urn:unica:test"),
                metadata_fixture_uuid,
            )
            .unwrap_or_else(|error| panic!("{}: {error}", kind.as_str()));
            let document =
                Document::parse(&xml).unwrap_or_else(|error| panic!("{}: {error}", kind.as_str()));
            let object = document
                .root_element()
                .children()
                .find(|node| node.is_element())
                .expect("metadata object");
            assert_eq!(object.tag_name().name(), kind.as_str());
            assert_eq!(object.attribute("uuid"), Some(uuid.as_str()));
            assert!(object.descendants().any(|node| {
                node.is_element()
                    && node.tag_name().name() == "Name"
                    && node.text() == Some(name.as_str())
            }));
            let generated_types = metadata_generated_types_8_3_27(kind.as_str()).unwrap();
            assert_eq!(
                object
                    .children()
                    .any(|node| node.is_element() && node.tag_name().name() == "InternalInfo"),
                !generated_types.is_empty(),
                "{}",
                kind.as_str()
            );
        }
    }

    #[test]
    fn external_data_source_creation_has_platform_identity_and_empty_child_objects() {
        let kind = CreatableKind::parse("ExternalDataSource").unwrap();
        for version in ["2.20", "2.21", "2.22"] {
            let (xml, _) = minimal_metadata_xml(
                kind,
                "Warehouse",
                version,
                &context(),
                metadata_fixture_uuid,
            )
            .unwrap();
            let document = Document::parse(&xml).unwrap();
            let root = document.root_element();
            assert_eq!(root.attribute("version"), Some(version));
            let source = root.children().find(roxmltree::Node::is_element).unwrap();
            assert_eq!(source.tag_name().name(), "ExternalDataSource");
            let child = |name| {
                source
                    .children()
                    .find(|node| node.has_tag_name(name))
                    .unwrap()
            };
            assert_eq!(
                child("ChildObjects")
                    .children()
                    .filter(roxmltree::Node::is_element)
                    .count(),
                0
            );
            assert!(child("Properties").children().any(|node| {
                node.has_tag_name("DataLockControlMode") && node.text() == Some("Automatic")
            }));
            let generated = child("InternalInfo")
                .children()
                .filter_map(|node| node.attribute("name"))
                .collect::<Vec<_>>();
            assert_eq!(
                generated,
                [
                    "ExternalDataSourceManager.Warehouse",
                    "ExternalDataSourceTablesManager.Warehouse",
                    "ExternalDataSourceCubesManager.Warehouse",
                ]
            );
        }
    }

    #[test]
    fn typed_minimal_catalog_declares_mandatory_modules_and_auxiliary_resources() {
        assert_eq!(
            minimal_module_files(MetadataKind::Catalog),
            &["ObjectModule.bsl"]
        );
        assert_eq!(
            minimal_module_files(MetadataKind::Constant),
            &["ManagerModule.bsl", "ValueManagerModule.bsl"]
        );
        assert_eq!(
            minimal_auxiliary_files(MetadataKind::ExchangePlan, "2.20")[0].0,
            "Content.xml"
        );
        assert_eq!(
            minimal_auxiliary_files(MetadataKind::BusinessProcess, "2.20")[0].0,
            "Flowchart.xml"
        );
    }

    #[test]
    fn scheduled_job_selects_procedure_callable_without_arguments() {
        let module = "Процедура Синхронизировать(Профиль = Неопределено, РучнойЗапуск = Ложь) Экспорт\nКонецПроцедуры\n";
        assert_eq!(
            first_exported_bsl_procedure(module, BslProcedureRequirement::CallableWithoutArguments)
                .unwrap()
                .as_deref(),
            Some("Синхронизировать")
        );
    }

    #[test]
    fn typed_minimal_catalog_selects_only_exported_procedures_with_required_arity() {
        let module = concat!(
            "// Procedure Shadow() Export\n",
            "Function Ignore() Export\nEndFunction\n",
            "PROCEDURE Run() EXPORT\nEndProcedure\n",
            "Процедура Обработать(Источник, Отказ) Экспорт\nКонецПроцедуры\n",
            "Procedure Private(One, Two)\nEndProcedure\n",
        );

        assert_eq!(
            first_exported_bsl_procedure(module, BslProcedureRequirement::ExactArity(0))
                .unwrap()
                .as_deref(),
            Some("Run")
        );
        assert_eq!(
            first_exported_bsl_procedure(module, BslProcedureRequirement::ExactArity(2))
                .unwrap()
                .as_deref(),
            Some("Обработать")
        );
        assert_eq!(
            first_exported_bsl_procedure(module, BslProcedureRequirement::ExactArity(1)).unwrap(),
            None
        );
    }
}

#[cfg(test)]
#[path = "../tests/platform/template_catalog.rs"]
mod minimal_template_tests;
