//! Canonical metadata descriptor/resource planning over an issued proposal and read observations.
mod catalog_rename;
mod document_copy;
mod executable_bindings;
mod external_templates;
mod predefined_code_type_plan;
mod unreferenced;
pub use executable_bindings::validate_final_executable_creates;
pub use predefined_code_type_plan::PredefinedCodeTypePlan;

use crate::decode::*;
use crate::dialect::root_version;
use crate::edit::apply_typed_operations_to_image_with_seed;
use crate::layout::creatable_layout;
use crate::template_catalog::MetadataTemplateSource;
use serde_json::{json, Map, Value};
use sha2::Digest;
use std::path::{Path, PathBuf};
use unica_address::address::NodeKind;
use unica_address::source_target::MetadataAddress;
use unica_metadata::descriptor_operations::DescriptorProperty;
use unica_metadata::property_input::DescriptorPropertyValue;
use unica_metadata::{
    MetaCollection, MetaDiagnosticCode, MetaEditOperation, MetadataKind, MetadataType,
    MetadataTypeVariant,
};
use unica_source_contract::discovery::ProjectDiscoveryRead;
use unica_source_contract::events::{DomainEvent, DomainEventKind};
use unica_source_contract::portable_path::PortablePathExt;
use unica_source_contract::proposal::{
    empty_apply_family_batch, ApplyPlanError, ApplyPlanErrorKind, ApplyProposal,
    ApplySourceAuthority, IndexedPlanOperation, ProvisionalApplyEffect, StagedFileState,
};
use unica_source_contract::SourceSetKind;
use unica_source_designer::layout::{metadata_descriptor_relative, metadata_kind_by_directory};
use unica_xml_format::text::{LineEnding, LineEndingProfile, SourceTextSnapshot};

/// Source selection remains a trusted, lazy read binding at the original resource phase.
/// The callback borrows the existing template-source view; it cannot issue write authority.
/// Required representation emitter bound by trusted composition. No fallback is provided.
#[derive(Clone, Copy)]
pub struct TemplateSeedEmitter(pub fn() -> String);
type CreationSourceConsumer<'a, G> =
    &'a mut (dyn FnMut(&MetadataTemplateSource<'_, G>) -> Result<(), ApplyPlanError> + 'a);

pub trait MetadataPlanningRead {
    type Guard;
    fn fresh_uuid(&self) -> String;
    fn check_copy_xml_profile(
        &self,
        relative: &Path,
        bytes: &[u8],
        at: &str,
    ) -> Result<(), ApplyPlanError>;
    fn with_creation_source(
        &self,
        op_index: usize,
        consume: CreationSourceConsumer<'_, Self::Guard>,
    ) -> Result<(), ApplyPlanError>;
    fn ordinary_read(&self) -> &dyn ProjectDiscoveryRead;
    fn check_rename_support(
        &self,
        staged: &mut ApplyProposal<'_>,
        at: &unica_address::address::QualifiedAddress,
        include_owned_nodes: bool,
    ) -> Result<Option<Value>, ApplyPlanError>;
    fn removal_observations(&self) -> crate::remove::RemoveObservationHooks {
        crate::remove::RemoveObservationHooks::NONE
    }
    fn removal_candidates(&self) -> Option<&[PathBuf]> {
        None
    }
    fn report_removal_scan(&self, _done: usize, _total: usize) {}
    fn external_write_descriptor(
        &self,
        _staged: &mut ApplyProposal<'_>,
        _target: &MetadataAddress,
        at: &str,
    ) -> Result<PathBuf, ApplyPlanError> {
        Err(ApplyPlanError::new(
            ApplyPlanErrorKind::ProviderUnavailable,
            "external metadata descriptor has no write owner",
        )
        .at_path(at))
    }
}
/// The `LanguageCode` of every language the staged configuration registers.
fn staged_language_codes(
    staged: &mut ApplyProposal<'_>,
    owner_relative: &Path,
    op_index: usize,
) -> Result<Vec<String>, ApplyPlanError> {
    let at_path = format!("ops[{op_index}].args.values.kind");
    let owner = staged
        .read(owner_relative)
        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
        .unwrap_or_default();
    let mut codes = Vec::new();
    for language in crate::template_catalog::registered_names(&owner, "Language") {
        let relative = Path::new("Languages").join(format!("{language}.xml"));
        let Some(bytes) = staged
            .read(&relative)
            .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
        else {
            continue;
        };
        let code = crate::language_code::read_code(&bytes).map_err(|message| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                format!("language `{language}` has no readable LanguageCode: {message}"),
            )
            .at_path(at_path.clone())
        })?;
        codes.push(code);
    }
    Ok(codes)
}

/// Local composition belongs to the final descriptor, after every operation
/// family has contributed its image. A borrowed descriptor contains only the
/// extension's contribution and cannot establish the parent's composition.
pub fn validate_final_object_integrity(
    staged: &mut ApplyProposal<'_>,
    source_set_name: &str,
    source_kind: SourceSetKind,
) -> Result<(), ApplyPlanError> {
    crate::language_code::validate_final(staged, source_kind)?;
    for change in staged.planned_changes() {
        let StagedFileState::Bytes(bytes) = &change.current else {
            continue;
        };
        let relative = &change.relative_path;
        let Some(directory) = relative
            .parent()
            .filter(|parent| parent.components().count() == 1)
            .and_then(Path::to_str)
            .and_then(metadata_kind_by_directory)
        else {
            continue;
        };
        let Ok(kind) = MetadataKind::parse(directory.tag) else {
            continue;
        };
        if kind == MetadataKind::EventSubscription
            && relative
                .extension()
                .and_then(|extension| extension.to_str())
                == Some("xml")
        {
            if let Some(name) = relative.file_stem().and_then(|name| name.to_str()) {
                let at = format!("{source_set_name}:EventSubscription.{name}");
                validate_final_event_subscription(staged, relative, bytes, &at, source_kind)?;
            }
        }
        if unica_metadata::meta_object_integrity_rules(kind)
            .next()
            .is_none()
            || relative
                .extension()
                .and_then(|extension| extension.to_str())
                != Some("xml")
        {
            continue;
        }
        let Some(name) = relative.file_stem().and_then(|name| name.to_str()) else {
            continue;
        };
        let at = format!("{}:{}.{}", source_set_name, kind.as_str(), name);
        staged
            .checkpoint("final metadata object integrity")
            .map_err(|error| ApplyPlanError::staging(error, at.clone()))?;
        if source_kind == SourceSetKind::Extension && final_object_inherits_composition(kind, bytes)
        {
            continue;
        }
        crate::integrity_check::check_meta_object_integrity(kind, bytes).map_err(|diagnostic| {
            ApplyPlanError::new(ApplyPlanErrorKind::BadValue, diagnostic.message).at_path(at)
        })?;
    }
    Ok(())
}

/// All addressed numerator edits are checked after every family has staged
/// its contribution, including equivalent edits that stage no changed file.
pub fn validate_final_numerators<'a>(
    staged: &mut ApplyProposal<'_>,
    operations: impl IntoIterator<Item = (usize, &'a MetadataPlanOperation)>,
) -> Result<(), ApplyPlanError> {
    let mut targets = std::collections::BTreeMap::new();
    for (index, operation) in operations {
        if let MetadataPlanKind::DescriptorProperties {
            relative,
            name,
            changes: DescriptorPropertyChanges::DocumentNumerator(_),
        } = &operation.kind
        {
            targets.insert(relative, (name, index));
        }
    }
    for (relative, (name, index)) in targets {
        let path = format!("ops[{index}].args.values");
        let bytes = staged
            .read(relative)
            .map_err(|error| ApplyPlanError::staging(error, path.clone()))?
            .ok_or_else(|| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::NotFound,
                    "DocumentNumerator descriptor was not found",
                )
                .at_path(path.clone())
            })?;
        crate::numerator_write::validate(&bytes, name).map_err(|message| {
            ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message).at_path(path)
        })?;
    }
    Ok(())
}

/// The source classes and the event a subscription descriptor binds.
fn event_subscription_binding(
    bytes: &[u8],
) -> Result<(Vec<unica_metadata::MetaEventSource>, String), (&'static str, String)> {
    let (_, document) = unica_xml_format::read::parse_metadata_image(bytes)
        .map_err(|message| ("resources", message))?;
    let source = crate::xml_model::meta_event_subscription_source_node(&document)
        .map_err(|message| ("relations.source", message))?;
    let sources = crate::xml_model::parse_meta_event_subscription_source(source)
        .map_err(|message| ("relations.source", message))?
        .sources;
    let event = source
        .parent_element()
        .and_then(|properties| unica_xml_format::read::child_direct_text(properties, "Event"))
        .unwrap_or_default();
    Ok((sources, event))
}

/// INV.SOURCE.EVENT-DEFINED-TYPE: a changed source or event is checked against
/// the classes it names, with every defined type expanded down to its event
/// classes, nested ones included. A cycle or an unfit member refuses the plan.
/// Defined types are read through the proposal: their descriptors become
/// inputs of the plan, so changing one after planning makes the token stale.
/// The handler contract stays with `check` (#931).
fn validate_final_event_subscription(
    staged: &mut ApplyProposal<'_>,
    relative: &Path,
    bytes: &[u8],
    at: &str,
    source_kind: SourceSetKind,
) -> Result<(), ApplyPlanError> {
    let refuse = |field: &str, message: String| {
        ApplyPlanError::new(ApplyPlanErrorKind::BadValue, format!("{field}: {message}")).at_path(at)
    };
    // A borrowed subscription carries no source of its own: the parent's
    // applies, and the extension only adds to it.
    if final_object_inherits_composition(MetadataKind::EventSubscription, bytes) {
        return Ok(());
    }
    let binding = event_subscription_binding(bytes);
    // Only a changed source or event is checked; an edit of another property
    // keeps whatever the descriptor held, including a source this reader
    // cannot parse.
    if staged
        .original_image(relative)
        .is_some_and(|original| event_subscription_binding(original) == binding)
    {
        return Ok(());
    }
    let (sources, event) = binding.map_err(|(field, message)| refuse(field, message))?;
    if sources.is_empty() || event.is_empty() {
        return Ok(());
    }
    let mut classes = Vec::new();
    let mut visiting = std::collections::HashSet::new();
    for (index, source) in sources.iter().enumerate() {
        expand_staged_event_source(
            staged,
            source_kind,
            source,
            &mut classes,
            &mut visiting,
            None,
        )
        .map_err(|message| refuse(&format!("relations.source[{index}]"), message))?;
    }
    unica_metadata::validate_event_subscription_sources(&classes, &event).map_err(|error| {
        let (field, message) = crate::validation::event_binding_error_message(error);
        refuse(field, message)
    })?;
    Ok(())
}

fn expand_staged_event_source(
    staged: &mut ApplyProposal<'_>,
    source_kind: SourceSetKind,
    source: &unica_metadata::MetaEventSource,
    classes: &mut Vec<unica_metadata::EventSourceClass>,
    visiting: &mut std::collections::HashSet<MetadataAddress>,
    registration: Option<&[u8]>,
) -> Result<(), String> {
    let target = source.metadata_path();
    let descriptor = match (registration, target) {
        (Some(registration), Some(target)) => {
            use crate::validation_context::{
                event_source_dependency_contract, validate_event_source_dependency_descriptor,
                validate_event_source_registration,
            };

            let (reg_kind, reg_name, descriptor_kind, descriptor_name, generated_name) =
                event_source_dependency_contract(target)?;
            validate_event_source_registration(registration, reg_kind, reg_name)?;
            let bytes = read_staged_event_source(staged, source_kind, target)?;
            let prefix = crate::xml_model::event_source_generated_prefix(source)?;
            validate_event_source_dependency_descriptor(
                &bytes,
                descriptor_kind,
                descriptor_name,
                generated_name.as_deref(),
                &[prefix.to_string()],
            )?;
            Some(bytes)
        }
        _ => None,
    };
    if let Some(class) = source.event_source_class()? {
        classes.push(class);
        return Ok(());
    }

    let target = target.ok_or_else(|| "event source class is unavailable".to_string())?;
    if !visiting.insert(target.clone()) {
        return Err(format!(
            "DefinedType event source cycle contains `{target}`"
        ));
    }
    let descriptor = match descriptor {
        Some(bytes) => bytes,
        None => read_staged_event_source(staged, source_kind, target)?,
    };
    for member in crate::xml_model::parse_defined_type_event_sources(&descriptor)? {
        expand_staged_event_source(
            staged,
            source_kind,
            &member,
            classes,
            visiting,
            registration,
        )?;
    }
    visiting.remove(target);
    Ok(())
}

fn read_staged_event_source(
    staged: &mut ApplyProposal<'_>,
    source_kind: SourceSetKind,
    target: &MetadataAddress,
) -> Result<Vec<u8>, String> {
    let relative = metadata_descriptor_relative(target, source_kind)?;
    staged
        .read(&relative)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| {
            format!(
                "{} event source `{target}` was not found",
                target.segments().next().unwrap_or_default()
            )
        })
}

fn final_object_inherits_composition(kind: MetadataKind, bytes: &[u8]) -> bool {
    const MD: &str = "http://v8.1c.ru/8.3/MDClasses";
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let Ok(document) = roxmltree::Document::parse(text.trim_start_matches('\u{feff}')) else {
        return false;
    };
    let root = document.root_element();
    if !root.has_tag_name((MD, "MetaDataObject")) {
        return false;
    }
    root.children()
        .find(|node| node.has_tag_name((MD, kind.as_str())))
        .and_then(|object| {
            object
                .children()
                .find(|node| node.has_tag_name((MD, "Properties")))
        })
        .and_then(|properties| {
            properties
                .children()
                .find(|node| node.has_tag_name((MD, "ExtendedConfigurationObject")))
        })
        .and_then(|marker| marker.text())
        .is_some_and(|id| uuid::Uuid::parse_str(id.trim()).is_ok())
}

pub fn plan_metadata_batch<R: MetadataPlanningRead>(
    reader: &R,
    template_seed: crate::child_resources::TemplateSeedEmitters,
    staged: &mut ApplyProposal<'_>,
    authority: &dyn ApplySourceAuthority,
    operations: &[IndexedPlanOperation<MetadataPlanOperation>],
    code_type_plan: &PredefinedCodeTypePlan,
) -> Result<Vec<ProvisionalApplyEffect>, ApplyPlanError> {
    if operations.is_empty() {
        return Err(empty_apply_family_batch());
    }
    if !authority.owns_staged_state(staged) {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidState,
            "metadata planner authority does not own the staged state",
        )
        .at_path("ops"));
    }
    let mut provisional = Vec::new();
    for operation in operations {
        let op_index = operation.index();
        let (target, edit, addressed) = match &operation.operation().kind {
            MetadataPlanKind::ExchangeContent { owner, items } => {
                stage_exchange_content(
                    staged,
                    authority,
                    owner,
                    items,
                    op_index,
                    &mut provisional,
                )?;
                continue;
            }
            MetadataPlanKind::Edit {
                target,
                operation: edit,
                addressed,
            } => (target, edit, *addressed),
            MetadataPlanKind::Predefined {
                owner,
                kind,
                change,
            } => {
                stage_predefined(
                    staged,
                    authority,
                    owner,
                    *kind,
                    change,
                    op_index,
                    code_type_plan.render_type(op_index),
                    &mut provisional,
                )?;
                continue;
            }
            MetadataPlanKind::Create {
                kind,
                name,
                metadata_type,
                creation_namespace,
                creation_method,
            } => {
                stage_object_create(
                    reader,
                    staged,
                    authority.source_kind(),
                    authority.source_set_name(),
                    authority.source_root(),
                    *kind,
                    name,
                    metadata_type.as_ref(),
                    creation_namespace.as_deref(),
                    creation_method.as_deref(),
                    op_index,
                    &mut provisional,
                )?;
                continue;
            }
            MetadataPlanKind::ObjectCopy { kind, from, name } => {
                provisional.push(document_copy::stage(
                    reader, staged, authority, *kind, from, name, op_index,
                )?);
                continue;
            }
            MetadataPlanKind::CatalogRename { old_name, new_name } => {
                provisional.extend(catalog_rename::stage(
                    reader, staged, authority, old_name, new_name, op_index,
                )?);
                continue;
            }
            MetadataPlanKind::Remove {
                target,
                layout,
                name,
            } => {
                stage_object_remove(
                    reader,
                    staged,
                    authority,
                    target,
                    layout,
                    name,
                    op_index,
                    &mut provisional,
                )?;
                continue;
            }
            MetadataPlanKind::ExternalDataSourceAdd { at, items } => {
                provisional.extend(crate::external_data_source_plan::add_items(
                    staged, at, items, op_index,
                )?);
                continue;
            }
            MetadataPlanKind::ExternalDataSourceProperties { at, changes } => {
                if let Some(effect) =
                    crate::external_data_source_plan::set(staged, at, changes, op_index)?
                {
                    provisional.push(effect);
                }
                continue;
            }
            MetadataPlanKind::TemplateAdd { owner, items } => {
                stage_template_add(
                    TemplateSource { reader, authority },
                    template_seed,
                    staged,
                    owner,
                    items,
                    op_index,
                    &mut provisional,
                )?;
                continue;
            }
            MetadataPlanKind::TemplateSet {
                owner,
                name,
                values,
            } => {
                stage_template_set(
                    TemplateSource { reader, authority },
                    staged,
                    owner,
                    name,
                    values,
                    op_index,
                    &mut provisional,
                )?;
                continue;
            }
            MetadataPlanKind::TemplateRemove { owner, name } => {
                stage_template_remove(
                    TemplateSource { reader, authority },
                    staged,
                    owner,
                    name,
                    op_index,
                    &mut provisional,
                )?;
                continue;
            }
            MetadataPlanKind::DescriptorProperties {
                name,
                relative,
                changes,
            } => {
                stage_descriptor_properties(
                    staged,
                    authority,
                    name,
                    relative,
                    changes,
                    op_index,
                    &mut provisional,
                )?;
                continue;
            }
            MetadataPlanKind::HelpCreate { target, name, lang } => {
                stage_help_create(
                    reader,
                    staged,
                    authority,
                    target,
                    HelpPage {
                        name,
                        language: lang,
                    },
                    op_index,
                    &mut provisional,
                )?;
                continue;
            }
        };
        let path = format!("ops[{op_index}].args.at");
        let relative = if authority.source_kind().is_external() {
            reader.external_write_descriptor(staged, target, &path)?
        } else {
            metadata_descriptor_relative(target, authority.source_kind()).map_err(|message| {
                ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message).at_path(&path)
            })?
        };
        let preimage = staged
            .read(&relative)
            .map_err(|error| ApplyPlanError::staging(error, format!("ops[{op_index}].args.at")))?
            .ok_or_else(|| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::NotFound,
                    "metadata descriptor was not found",
                )
                .at_path(format!("ops[{op_index}].args.at"))
            })?;
        // The typed image transform addresses byte offsets of the parsed
        // document, so the byte-order mark stays outside the text it edits
        // and is restored on the way out.
        let (bom, body) = match preimage.strip_prefix(b"\xef\xbb\xbf") {
            Some(body) => (&b"\xef\xbb\xbf"[..], body),
            None => (&b""[..], preimage.as_slice()),
        };
        let source = std::str::from_utf8(body).map_err(|_| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                "metadata descriptor is not UTF-8",
            )
            .at_path(format!("ops[{op_index}].args.at"))
        })?;
        if let MetaEditOperation::Add { collection, .. } = edit {
            if authority.source_kind() == SourceSetKind::Extension
                && unica_source_designer::extension_mode::descriptor_is_borrowed(&preimage)
            {
                use unica_source_contract::compatibility::ExtensionOperation;
                let operation = match collection {
                    MetaCollection::Attributes => ExtensionOperation::AddAttributeToBorrowed,
                    MetaCollection::TabularSections => {
                        ExtensionOperation::AddTabularSectionToBorrowed
                    }
                    _ => ExtensionOperation::AddChildToBorrowed,
                };
                unica_source_designer::extension_mode::admit_extension_operation(
                    staged,
                    authority.source_kind(),
                    operation,
                    &format!("ops[{op_index}]"),
                )?;
            }
        }
        prove_command_group_picture_reference(staged, authority.source_kind(), edit, op_index)?;
        crate::edit_type::guard(
            staged,
            authority.source_kind(),
            target,
            &preimage,
            edit,
            op_index,
        )?;
        let mut postimage = source.to_string();
        let (actual_kind, actual_name) = crate::edit::meta_edit_object_identity(&postimage)
            .map_err(|message| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                    .at_path(format!("ops[{op_index}].args.at"))
            })?;
        let expected = target.as_str().split('.').collect::<Vec<_>>();
        if expected.as_slice() != [actual_kind.as_str(), actual_name.as_str()] {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                "metadata descriptor identity does not match its logical target",
            )
            .at_path(format!("ops[{op_index}].args.at")));
        }
        let uuid_seed = format!(
            "{}\0{}\0{}\0{:?}\0{:x}",
            authority.source_set_name(),
            target.as_str(),
            op_index,
            edit,
            sha2::Sha256::digest(&preimage)
        );
        let lang =
            if crate::edit::typed_operations_write_multilingual_text(std::slice::from_ref(edit)) {
                unica_source_designer::language::staged_text_language(
                    staged,
                    authority.source_kind(),
                    op_index,
                )?
            } else {
                String::new()
            };
        apply_typed_operations_to_image_with_seed(
            &mut postimage,
            std::slice::from_ref(edit),
            &lang,
            uuid_seed.as_bytes(),
        )
        .map_err(|failure| {
            let diagnostic = failure
                .diagnostics
                .into_iter()
                .next()
                .expect("typed metadata failures contain a diagnostic");
            let kind = match diagnostic.code {
                MetaDiagnosticCode::InvalidArguments
                | MetaDiagnosticCode::UnsupportedKind
                | MetaDiagnosticCode::CapabilityUnavailable => ApplyPlanErrorKind::BadValue,
                MetaDiagnosticCode::TargetNotFound => ApplyPlanErrorKind::NotFound,
                MetaDiagnosticCode::ValidationFailed => ApplyPlanErrorKind::Postcondition,
                MetaDiagnosticCode::AlreadyExists => ApplyPlanErrorKind::BadValue,
                MetaDiagnosticCode::SupportLocked
                | MetaDiagnosticCode::ValidationWarning
                | MetaDiagnosticCode::RedundantListPresentation
                | MetaDiagnosticCode::CommandTextRecommendedLimit
                | MetaDiagnosticCode::CommandTextUpperLimit
                | MetaDiagnosticCode::ConcurrentModification
                | MetaDiagnosticCode::ProviderUnavailable
                | MetaDiagnosticCode::RollbackFailed => ApplyPlanErrorKind::ProviderUnavailable,
            };
            // The member named by the address is the operation's own node:
            // when the writer cannot find it, the refusal points at `at`. Other
            // fields map back to where the caller wrote them.
            let path = match (addressed, diagnostic.field) {
                (Some(fields), field) => {
                    let field = field.map(|field| {
                        field
                            .strip_prefix("operations[0].")
                            .map(str::to_string)
                            .unwrap_or(field)
                    });
                    match field.as_deref().map(|field| fields.caller_field(field)) {
                        None | Some(None) if kind == ApplyPlanErrorKind::NotFound => {
                            format!("ops[{op_index}].args.at")
                        }
                        Some(Some(field)) => format!("ops[{op_index}].args.{field}"),
                        _ => format!("ops[{op_index}].args"),
                    }
                }
                (None, None) => format!("ops[{op_index}].args"),
                (None, Some(field)) => format!("ops[{op_index}].args.{field}"),
            };
            ApplyPlanError::new(kind, diagnostic.message).at_path(path)
        })?;
        stage_command_module_lifecycle(
            staged,
            authority,
            target,
            &relative,
            source,
            edit,
            op_index,
            &mut provisional,
        )?;
        // The typed writer inserts `\n`-separated lines. A descriptor with one
        // observed line ending keeps it (a platform export writes CRLF); a
        // mixed or line-free one is left as written, never normalized
        // (INV.SOURCE.OBSERVED-BYTES).
        let postimage = match SourceTextSnapshot::from_bytes(&preimage)
            .map(|snapshot| snapshot.line_endings())
        {
            Ok(LineEndingProfile::Uniform(LineEnding::CrLf)) => {
                postimage.replace("\r\n", "\n").replace('\n', "\r\n")
            }
            Ok(LineEndingProfile::Uniform(LineEnding::Cr)) => postimage.replace('\n', "\r"),
            _ => postimage,
        };
        let mut postimage = {
            let mut bytes = Vec::with_capacity(bom.len() + postimage.len());
            bytes.extend_from_slice(bom);
            bytes.extend_from_slice(postimage.as_bytes());
            bytes
        };
        postimage.shrink_to_fit();
        if postimage != preimage {
            staged
                .replace(&relative, &preimage, postimage)
                .map_err(|error| {
                    ApplyPlanError::staging(error, format!("ops[{op_index}].args.at"))
                })?;
            provisional.push(ProvisionalApplyEffect::single(
                relative,
                DomainEvent::new(
                    DomainEventKind::MetadataChanged,
                    target.as_str().to_string(),
                ),
                op_index,
            ));
        }
    }
    Ok(provisional)
}

#[allow(clippy::too_many_arguments)]
fn stage_command_module_lifecycle(
    staged: &mut ApplyProposal<'_>,
    authority: &dyn ApplySourceAuthority,
    owner: &MetadataAddress,
    descriptor_relative: &Path,
    owner_preimage: &str,
    edit: &MetaEditOperation,
    op_index: usize,
    provisional: &mut Vec<ProvisionalApplyEffect>,
) -> Result<(), ApplyPlanError> {
    let canonical_name = |name: &str| {
        crate::edit::canonical_typed_command_name(owner_preimage, name)
            .map_err(|failure| meta_failure_to_plan_error(failure, op_index))
    };
    let changes = match edit {
        MetaEditOperation::Update {
            collection: MetaCollection::Commands,
            elements,
            ..
        } => elements
            .iter()
            .filter_map(|element| {
                element.new_name.as_ref().map(|new_name| {
                    canonical_name(&element.name).map(|old_name| (old_name, Some(new_name.clone())))
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        MetaEditOperation::Remove {
            collection: MetaCollection::Commands,
            names,
            ..
        } => names
            .iter()
            .map(|name| canonical_name(name).map(|name| (name, None)))
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Ok(()),
    };
    let module_event = |name: &str| {
        DomainEvent::new(
            DomainEventKind::ModuleChanged,
            format!(
                "{}:{}.Command.{name}.Module.Command",
                authority.source_set_name(),
                owner.as_str()
            ),
        )
    };
    for (old_name, new_name) in changes {
        if new_name.as_deref() == Some(old_name.as_str()) {
            continue;
        }
        let at_path = format!("ops[{op_index}].args.at");
        let old_relative = crate::edit::typed_command_module_path(descriptor_relative, &old_name);
        let module = staged
            .read(&old_relative)
            .map_err(|error| ApplyPlanError::staging(error, &at_path))?;
        if let Some(bytes) = &module {
            let effect_path = staged
                .retained_relative_path(&old_relative)
                .map_err(|error| ApplyPlanError::staging(error, &at_path))?;
            staged
                .remove(&old_relative, bytes)
                .map_err(|error| ApplyPlanError::staging(error, &at_path))?;
            provisional.push(ProvisionalApplyEffect::single(
                effect_path,
                module_event(&old_name),
                op_index,
            ));
        }
        if let Some(new_name) = new_name {
            let new_relative =
                crate::edit::typed_command_module_path(descriptor_relative, &new_name);
            let new_name_path = format!("ops[{op_index}].args.values.newName");
            // Probe after the staged removal: aliases under the retained
            // filesystem's name policy share that absent overlay entry.
            // A distinct orphan module must still refuse even when this
            // command had no module to move.
            if staged
                .read(&new_relative)
                .map_err(|error| ApplyPlanError::staging(error, &new_name_path))?
                .is_some()
            {
                return Err(ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidState,
                    format!(
                        "the command module destination already exists: {}",
                        new_relative.to_string_lossy().replace('\\', "/")
                    ),
                )
                .at_path(new_name_path));
            }
            if let Some(bytes) = module {
                staged
                    .create(&new_relative, bytes)
                    .map_err(|error| ApplyPlanError::staging(error, &new_name_path))?;
                staged
                    .require_exact_path_spelling(&new_relative)
                    .map_err(|error| ApplyPlanError::staging(error, &new_name_path))?;
                let effect_path = staged
                    .retained_relative_path(&new_relative)
                    .map_err(|error| ApplyPlanError::staging(error, new_name_path))?;
                provisional.push(ProvisionalApplyEffect::single(
                    effect_path,
                    module_event(&new_name),
                    op_index,
                ));
                if staged
                    .read(&old_relative)
                    .map_err(|error| ApplyPlanError::staging(error, &at_path))?
                    .is_some()
                {
                    // A case alias can change the logical module address
                    // without moving bytes on this filesystem. The owner's
                    // final delta still invalidates the BSL index.
                    provisional.push(ProvisionalApplyEffect::single(
                        descriptor_relative,
                        module_event(&new_name),
                        op_index,
                    ));
                }
            }
        }
    }
    Ok(())
}

pub fn meta_failure_to_plan_error(
    failure: unica_metadata::request::MetaFailure,
    op_index: usize,
) -> ApplyPlanError {
    let diagnostic = failure
        .diagnostics
        .into_iter()
        .next()
        .expect("typed metadata failures contain a diagnostic");
    let kind = match diagnostic.code {
        MetaDiagnosticCode::InvalidArguments
        | MetaDiagnosticCode::UnsupportedKind
        | MetaDiagnosticCode::CapabilityUnavailable => ApplyPlanErrorKind::BadValue,
        MetaDiagnosticCode::TargetNotFound => ApplyPlanErrorKind::NotFound,
        MetaDiagnosticCode::ValidationFailed => ApplyPlanErrorKind::Postcondition,
        MetaDiagnosticCode::AlreadyExists | MetaDiagnosticCode::SupportLocked => {
            ApplyPlanErrorKind::InvalidState
        }
        MetaDiagnosticCode::ValidationWarning
        | MetaDiagnosticCode::RedundantListPresentation
        | MetaDiagnosticCode::CommandTextRecommendedLimit
        | MetaDiagnosticCode::CommandTextUpperLimit
        | MetaDiagnosticCode::ConcurrentModification
        | MetaDiagnosticCode::ProviderUnavailable
        | MetaDiagnosticCode::RollbackFailed => ApplyPlanErrorKind::ProviderUnavailable,
    };
    let path = diagnostic.field.map_or_else(
        || format!("ops[{op_index}].args"),
        |field| format!("ops[{op_index}].args.values.{field}"),
    );
    ApplyPlanError::new(kind, diagnostic.message).at_path(path)
}

pub fn staged_relative(
    root: &std::path::Path,
    absolute: &std::path::Path,
    op_index: usize,
) -> Result<PathBuf, ApplyPlanError> {
    absolute
        .strip_prefix(root)
        .map(std::path::Path::to_path_buf)
        .map_err(|_| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::ProviderUnavailable,
                "planned metadata file lies outside the admitted source root",
            )
            .at_path(format!("ops[{op_index}].args.at"))
        })
}

/// Stages a new top-level object from the platform template catalog: its
/// descriptor, modules and auxiliary files plus the owner registration.
/// Shared by the metadata family (`object.create`) and the families whose
/// creation operations are the same template (`role.create`,
/// `subsystem.create`).
#[allow(clippy::too_many_arguments)]
pub fn stage_object_create<R: MetadataPlanningRead>(
    reader: &R,
    staged: &mut ApplyProposal<'_>,
    source_kind: SourceSetKind,
    source_set_name: &str,
    root: &std::path::Path,
    kind: unica_metadata::CreatableKind,
    name: &str,
    metadata_type: Option<&MetadataType>,
    creation_namespace: Option<&str>,
    creation_method: Option<&str>,
    op_index: usize,
    provisional: &mut Vec<ProvisionalApplyEffect>,
) -> Result<(), ApplyPlanError> {
    let own = match kind.typed() {
        Some(MetadataKind::Catalog) => {
            Some(unica_source_contract::compatibility::ExtensionOperation::AddOwnCatalog)
        }
        Some(MetadataKind::InformationRegister) => Some(
            unica_source_contract::compatibility::ExtensionOperation::AddOwnInformationRegister,
        ),
        _ => None,
    };
    if let Some(operation) = own {
        unica_source_designer::extension_mode::admit_extension_operation(
            staged,
            source_kind,
            operation,
            &format!("ops[{op_index}]"),
        )?;
    }
    if source_kind == SourceSetKind::Extension && !kind.created_in_extension() {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::BadValue,
            format!(
                "an extension borrows `{}` from the main configuration instead of creating it",
                kind.as_str()
            ),
        )
        .at_path(format!("ops[{op_index}].args.values.kind")));
    }
    reader.with_creation_source(op_index, &mut |source| {
        let descriptor_relative =
            PathBuf::from(creatable_layout(kind).directory).join(format!("{name}.xml"));
        unica_source_designer::registration::require_new_metadata_descriptor(
            staged,
            &descriptor_relative,
            kind.as_str(),
            name,
            &format!("ops[{op_index}].args.values.name"),
        )?;
        if let Some(metadata_type) = metadata_type {
            prove_creation_type_references(
                staged,
                source_kind,
                source_set_name,
                source.format_version,
                metadata_type,
                op_index,
            )?;
        }
        let language = unica_source_designer::language::staged_object_creation_language(
            staged,
            source_kind,
            op_index,
        )?;
        // A new language skips the codes of the staged image, which holds
        // the languages an earlier operation of this batch created.
        let language_codes = match kind
            .template()
            .and_then(|template| template.numbered_language_code)
        {
            Some(_) => Some(staged_language_codes(
                staged,
                &staged_relative(root, source.owner_path, op_index)?,
                op_index,
            )?),
            None => None,
        };
        let script_variant = kind
            .template()
            .and_then(|template| template.module)
            .map(|_| {
                unica_source_designer::language::staged_script_variant(
                    staged,
                    source_kind,
                    &format!("ops[{op_index}].args.values.kind"),
                )
            })
            .transpose()?;
        let post_image = crate::template_catalog::minimal_object(
            source,
            kind,
            name,
            crate::template_catalog::MetadataTemplateOperationOverrides {
                source: false,
                handler: false,
                creation_method: creation_method.map(str::to_owned),
                explicit_subscription_binding: kind.typed()
                    == Some(MetadataKind::EventSubscription),
                language_codes,
                script_variant,
                creation_type: metadata_type.cloned(),
                creation_namespace: creation_namespace.map(str::to_owned),
            },
            source_set_name,
            &language,
        )
        .map_err(|failure| meta_failure_to_plan_error(failure, op_index))?;
        let owner_relative = staged_relative(root, source.owner_path, op_index)?;
        let mut touched = Vec::new();
        for file in &post_image.files {
            let relative = file.relative_path.clone();
            let at_path = format!("ops[{op_index}].args.values.name");
            match file.mode {
                crate::template_catalog::MetadataTemplateFileMode::Create => {
                    staged
                        .create(&relative, file.bytes.clone())
                        .map_err(|error| ApplyPlanError::staging(error, at_path))?;
                    touched.push(relative);
                }
                crate::template_catalog::MetadataTemplateFileMode::Guard => {
                    let current = staged
                        .read(&relative)
                        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
                    let expected = file.preimage.as_deref().unwrap_or(&file.bytes);
                    // An earlier operation of this batch may have staged its own
                    // change of the guarded prerequisite (a register adds itself
                    // to the registrar a journal then guards). The guard binds the
                    // on-disk image the template read, so it holds while that
                    // image is still the one this plan retained (#1332).
                    let unchanged_on_disk =
                        current.is_some() && staged.original_image(&relative) == Some(expected);
                    if current.as_deref() != Some(expected) && !unchanged_on_disk {
                        return Err(ApplyPlanError::new(
                            ApplyPlanErrorKind::InvalidState,
                            format!(
                                "prerequisite `{}` changed while planning the new object",
                                relative.portable()
                            ),
                        )
                        .at_path(at_path));
                    }
                }
                crate::template_catalog::MetadataTemplateFileMode::Replace => {
                    let preimage = file.preimage.as_deref().unwrap_or(&file.bytes);
                    let current = staged
                        .read(&relative)
                        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
                    // The template derived its replacement from the file on disk.
                    // An earlier operation of this batch may already have staged
                    // its own change of the same prerequisite (#1332): two new
                    // registers share one registrar document. Re-derive the edit
                    // from that staged image, but only while the on-disk image the
                    // template read is still the one this plan retained.
                    let replacement = match (current.as_deref(), &file.edit) {
                        (Some(current), _) if current == preimage => file.bytes.clone(),
                        (Some(current), Some(edit))
                            if staged.original_image(&relative) == Some(preimage) =>
                        {
                            edit.apply(current).map_err(|_| {
                                ApplyPlanError::new(
                                    ApplyPlanErrorKind::InvalidState,
                                    format!(
                                    "prerequisite `{}` cannot accept the change of the new object",
                                    relative.portable()
                                ),
                                )
                                .at_path(at_path.clone())
                            })?
                        }
                        _ => {
                            return Err(ApplyPlanError::new(
                                ApplyPlanErrorKind::InvalidState,
                                format!(
                                    "prerequisite `{}` changed while planning the new object",
                                    relative.portable()
                                ),
                            )
                            .at_path(at_path));
                        }
                    };
                    let current = current.expect("a matched prerequisite image is present");
                    staged
                        .replace(&relative, &current, replacement)
                        .map_err(|error| ApplyPlanError::staging(error, at_path))?;
                    touched.push(relative);
                }
            }
        }
        if kind.as_str() == "CommonForm" {
            touched.extend(stage_common_form_files(
                staged,
                &post_image.metadata_path,
                source_kind,
                source.format_version,
                op_index,
            )?);
        }
        if let Some(namespace) = creation_namespace {
            let at = format!("ops[{op_index}].args.values.name");
            let package = unica_source_designer::layout::attached_resource_relative(
                &post_image.metadata_path,
                "Package.bin",
                source_kind,
            )
            .map_err(|error| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, error).at_path(at.clone())
            })?;
            staged
                .create(
                    &package,
                    crate::template_catalog::empty_xdto_package(namespace),
                )
                .map_err(|error| ApplyPlanError::staging(error, at))?;
            touched.push(package);
        }
        // 8.3.27 lists a registrar's records in the order of the registers'
        // UUIDs; the new record moves to its place once every file of the new
        // register is staged and its UUID can be read.
        for file in &post_image.files {
            let Some(crate::template_catalog::MetadataDependencyEdit::AddRegisterRecord(register)) =
                &file.edit
            else {
                continue;
            };
            let relative = file.relative_path.clone();
            let Some(current) = staged.read(&relative).map_err(|error| {
                ApplyPlanError::staging(error, format!("ops[{op_index}].args.at"))
            })?
            else {
                continue;
            };
            let mut uuid_of = |reference: &str| -> Option<String> {
                let (kind, name) = reference.split_once('.')?;
                let layout = unica_source_designer::layout::metadata_kind(kind)?;
                let descriptor = PathBuf::from(layout.directory).join(format!("{name}.xml"));
                let bytes = staged.read(&descriptor).ok()??;
                crate::template_catalog::descriptor_object_uuid(&bytes)
            };
            if let Some(ordered) =
                crate::template_catalog::place_register_record(&current, register, &mut uuid_of)
            {
                staged
                    .replace(&relative, &current, ordered)
                    .map_err(|error| {
                        ApplyPlanError::staging(error, format!("ops[{op_index}].args.at"))
                    })?;
            }
        }
        let owner_preimage = staged
            .read(&owner_relative)
            .map_err(|error| ApplyPlanError::staging(error, format!("ops[{op_index}].args.at")))?
            .ok_or_else(|| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::NotFound,
                    "the configuration descriptor was not found",
                )
                .at_path(format!("ops[{op_index}].args.at"))
            })?;
        let Some(owner_postimage) = unica_source_designer::registration::owner_registration_image(
            &owner_preimage,
            kind.as_str(),
            name,
            true,
            op_index,
        )?
        else {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidState,
                format!(
                    "the configuration already registers `{}.{name}`",
                    kind.as_str()
                ),
            )
            .at_path(format!("ops[{op_index}].args.values.name")));
        };
        staged
            .replace(&owner_relative, &owner_preimage, owner_postimage)
            .map_err(|error| ApplyPlanError::staging(error, format!("ops[{op_index}].args.at")))?;
        touched.push(owner_relative);
        provisional.push(ProvisionalApplyEffect::spanning(
            touched,
            DomainEvent::new(
                DomainEventKind::MetadataChanged,
                post_image.metadata_path.as_str().to_string(),
            ),
            op_index,
        ));
        Ok(())
    })
}

fn stage_common_form_files(
    staged: &mut ApplyProposal<'_>,
    target: &MetadataAddress,
    source_kind: SourceSetKind,
    format_version: &str,
    op_index: usize,
) -> Result<[PathBuf; 2], ApplyPlanError> {
    use unica_source_designer::layout::{attached_resource_relative, empty_managed_form_xml};
    use unica_source_designer::module_layout::{form_module_target, platform_xml_module_relative};
    use unica_xml_format::text::utf8_bom_bytes;

    let at = format!("ops[{op_index}].args.values.name");
    let script_variant =
        unica_source_designer::language::staged_script_variant(staged, source_kind, &at)?;
    let layout_error = |message| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(at.clone())
    };
    let body = attached_resource_relative(target, "Form.xml", source_kind).map_err(layout_error)?;
    let module = form_module_target(target)
        .and_then(|address| platform_xml_module_relative(&address))
        .map_err(layout_error)?;
    for (path, content) in [
        (
            &body,
            empty_managed_form_xml(format_version, script_variant),
        ),
        (&module, String::new()),
    ] {
        staged
            .create(path, utf8_bom_bytes(&content))
            .map_err(|error| ApplyPlanError::staging(error, at.clone()))?;
    }
    Ok([body, module])
}

#[allow(clippy::too_many_arguments)]
fn stage_object_remove<R: MetadataPlanningRead>(
    reader: &R,
    staged: &mut ApplyProposal<'_>,
    authority: &dyn ApplySourceAuthority,
    target: &MetadataAddress,
    layout: &'static unica_source_designer::layout::MetadataLayout,
    name: &str,
    op_index: usize,
    provisional: &mut Vec<ProvisionalApplyEffect>,
) -> Result<(), ApplyPlanError> {
    use crate::remove::{
        meta_remove_composition, meta_remove_composition_image, meta_remove_is_form,
        meta_remove_references, meta_remove_referrer, meta_remove_searches,
        meta_remove_should_skip_file, plan_meta_remove_subsystem_replacements,
        remove_composition_entries, remove_form_command_group_entries, MetaRemoveReference,
    };
    let at_path = format!("ops[{op_index}].args.at");
    unica_source_designer::registration::require_untouched_staged_state(
        staged,
        "object.remove",
        &at_path,
    )?;
    let root = authority.source_root();
    let kind = layout.tag;
    let descriptor_relative = PathBuf::from(layout.directory).join(format!("{name}.xml"));
    let descriptor_preimage = staged
        .read(&descriptor_relative)
        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
        .ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                "metadata descriptor was not found",
            )
            .at_path(at_path.clone())
        })?;
    let qualified = format!("{kind}.{name}");
    let descriptor_owner = || {
        let invalid = |message| {
            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(&at_path)
        };
        let owner = unica_source_designer::owner::prove_already_read_metadata_owner(
            &descriptor_relative,
            &descriptor_preimage,
        )
        .map_err(|error| invalid(error.message))?;
        if owner.artifact_kind() != kind || owner.artifact_name() != Some(name) {
            return Err(invalid(format!(
                "the descriptor does not identify {qualified}"
            )));
        }
        Ok(owner)
    };
    let strict = NodeKind::parse(kind)
        .is_ok_and(unica_metadata::applicability::requires_unreferenced_removal);
    if kind == "WSReference" || strict {
        descriptor_owner()?;
    }
    let descriptor_absolute = root.join(&descriptor_relative);
    let object_relative = Path::new(layout.directory).join(name);
    let object_dir = root.join(&object_relative);
    let candidates = reader.removal_candidates();
    let files = match candidates {
        Some(_) if !strict => staged
            .enumerate_tree_with_root_absence(&object_relative)
            .map(|(files, _)| files),
        _ => staged.enumerate_tree(Path::new("")),
    }
    .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
    let (mut metadata_search, code_search) =
        meta_remove_searches(kind, name, layout.directory, &descriptor_preimage).map_err(
            |message| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(&at_path)
            },
        )?;
    if NodeKind::parse(kind).is_ok_and(unica_metadata::applicability::tracks_removal_reference_ids)
    {
        metadata_search.owned_references =
            crate::remove::OwnedRemovalReferences::read(kind, name, &descriptor_preimage, |form| {
                let path = PathBuf::from(layout.directory)
                    .join(name)
                    .join("Forms")
                    .join(format!("{form}.xml"));
                staged
                    .read(&path)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| {
                        format!("the descriptor for {qualified}.Form.{form} was not found")
                    })
            })
            .map_err(|error| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, error).at_path(&at_path)
            })?;
    }
    let source_set = authority.source_set_name();
    let removed = format!("{source_set}:{}", target.as_str());
    let mut metadata_references = Vec::new();
    let mut removed_uuid = None;
    if let Ok(node_kind) = NodeKind::parse(kind) {
        use unica_metadata::descriptor_operations::{
            DescriptorPropertyKind, CONFIGURATION_REFERENCES, CONFIGURATION_REFERENCE_LISTS,
        };
        // The dedicated checks also recognize UUID references.
        let dedicated_slots = crate::configuration_references::removal_slots(node_kind);
        let properties = CONFIGURATION_REFERENCE_LISTS
            .iter()
            .chain(CONFIGURATION_REFERENCES)
            .copied()
            .filter(|property| {
                property.reference_kinds().contains(&node_kind)
                    && !dedicated_slots.contains(&property.names()[0])
            })
            .collect::<Vec<_>>();
        let check_slots = !dedicated_slots.is_empty();
        if check_slots || !properties.is_empty() || !metadata_search.owned_references.is_empty() {
            let root = staged
                .read(Path::new("Configuration.xml"))
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
            if let Some(bytes) = root {
                let (_, document) =
                    unica_xml_format::read::parse_metadata_image(&bytes).map_err(|message| {
                        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                            .at_path(&at_path)
                    })?;
                let configuration = crate::configuration_reference_lists::properties(&document)
                    .map_err(|message| {
                        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                            .at_path(&at_path)
                    })?;
                if configuration
                    .parent_element()
                    .is_some_and(|node| metadata_search.owned_references.duplicate_owner(node))
                {
                    return Err(ApplyPlanError::new(
                        ApplyPlanErrorKind::InvalidSource,
                        format!("a metadata UUID of {qualified} is also declared by Configuration"),
                    )
                    .at_path(&at_path));
                }
                if check_slots {
                    let invalid = |message| {
                        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                            .at_path(&at_path)
                    };
                    let owner = descriptor_owner()?;
                    let uuid = owner
                        .artifact_uuid()
                        .filter(|id| {
                            unica_metadata::configuration::cf_validate_guid(id)
                                && *id != "00000000-0000-0000-0000-000000000000"
                        })
                        .ok_or_else(|| {
                            invalid(format!("{qualified} has no valid descriptor UUID"))
                        })?;
                    let slots = crate::configuration_references::blocking_removal_slots(
                        configuration,
                        node_kind,
                        &qualified,
                        uuid,
                    )
                    .map_err(invalid)?;
                    removed_uuid = Some(uuid.to_owned());
                    metadata_references.extend(
                        slots
                            .into_iter()
                            .map(|slot| format!("`{source_set}:Configuration` → {slot}")),
                    );
                }
                let folded = qualified.to_lowercase();
                for (form, uuid) in metadata_search.owned_references.forms() {
                    let slots = crate::configuration_references::blocking_removal_slots(
                        configuration,
                        NodeKind::CommonForm,
                        form,
                        &uuid.to_string(),
                    )
                    .map_err(|error| {
                        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, error)
                            .at_path(&at_path)
                    })?;
                    metadata_references.extend(
                        slots
                            .into_iter()
                            .map(|slot| format!("`{source_set}:Configuration` → {slot}")),
                    );
                }
                let names_target = |reference: &String| reference.to_lowercase() == folded;
                for property in properties {
                    let referenced = if property.kind() == DescriptorPropertyKind::Reference {
                        crate::configuration_references::read(configuration, property)
                            .map_err(|error| {
                                format!(
                                    "{} is an invalid metadata reference: {error:?}",
                                    property.names()[0]
                                )
                            })
                            .map(|reference| reference.as_ref().is_some_and(names_target))
                    } else {
                        crate::configuration_reference_lists::read(configuration, property)
                            .map(|refs| refs.iter().flatten().any(names_target))
                    }
                    .map_err(|message| {
                        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                            .at_path(&at_path)
                    })?;
                    if referenced {
                        metadata_references.push(format!(
                            "`{source_set}:Configuration` → {}",
                            property.names()[0]
                        ));
                    }
                }
            }
        }
    }
    let mut code_references = Vec::new();
    // Compositions that list the object — role rights, command interfaces,
    // exchange plan and functional option content — lose its entries with it.
    let mut cleaned = Vec::new();
    let mut cleaned_files = Vec::new();
    // The strict kinds reject every reference in the original snapshot.
    // Only the other kinds may rewrite compositions or warn about code.
    let cleanup_inputs = if strict {
        metadata_references.extend(unreferenced::blocking_references(
            reader,
            staged,
            source_set,
            layout,
            name,
            &descriptor_preimage,
            &files,
            &at_path,
        )?);
        &[][..]
    } else {
        candidates.unwrap_or(&files)
    };
    let reference_inputs = cleanup_inputs
        .iter()
        .filter_map(|relative| {
            let extension = relative
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("");
            let search = if extension.eq_ignore_ascii_case("xml") {
                &metadata_search
            } else if extension.eq_ignore_ascii_case("bsl") {
                &code_search
            } else {
                return None;
            };
            let absolute = root.join(relative);
            let skipped = meta_remove_should_skip_file(
                &absolute,
                root,
                &descriptor_absolute,
                &object_dir,
                true,
                true,
            );
            // A form's command interface places commands into command groups.
            let form_groups = kind == "CommandGroup" && meta_remove_is_form(relative);
            let subsystem_parents =
                candidates.and_then(|_| crate::remove::subsystem_parent_descriptors(relative));
            let composition = if subsystem_parents.is_some() {
                Some((crate::remove::SUBSYSTEM_CONTENT, "Content"))
            } else {
                meta_remove_composition(relative)
            }
            .filter(|_| !form_groups && !absolute.starts_with(&object_dir));
            (!skipped || composition.is_some() || form_groups).then_some((
                relative,
                search,
                skipped,
                composition,
                form_groups,
                subsystem_parents,
            ))
        })
        .collect::<Vec<_>>();
    let total = reference_inputs.len();
    if total > 0 {
        reader.report_removal_scan(0, total);
    }
    // Keep work observations bounded on large configurations. The final
    // count records completion of the scan, before any other planning work.
    let report_interval = total.div_ceil(100).max(1);
    for (index, (relative, search, skipped, composition, form_groups, subsystem_parents)) in
        reference_inputs.into_iter().enumerate()
    {
        let bytes = staged
            // #1119: every XML and BSL file of the reference scan is read
            // whole; a large module must not refuse the removal.
            .read_guarded_bounded(relative, usize::MAX)
            .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
            .ok_or_else(|| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidState,
                    "reference input disappeared",
                )
            })?;
        let text = std::str::from_utf8(&bytes).map_err(|error| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                format!("reference input is not UTF-8: {error}"),
            )
        })?;
        let mut text = text.trim_start_matches('\u{feff}').to_string();
        let mut reachable = true;
        for parent in subsystem_parents.into_iter().flatten() {
            if staged
                .read(&parent)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
                .is_none()
            {
                reachable = false;
                break;
            }
        }
        if let Some((rules, property)) = composition.filter(|_| reachable) {
            if kind == "SessionParameter" && property == "Rights" {
                let (role, _) = meta_remove_referrer(relative);
                let referenced = crate::remove::role_restrictions_use_session_parameter(
                    &text, name,
                )
                .map_err(|error| {
                    ApplyPlanError::new(
                        ApplyPlanErrorKind::InvalidSource,
                        format!(
                            "cannot inspect access restrictions in `{source_set}:{role}`: {error}"
                        ),
                    )
                    .at_path(&at_path)
                })?;
                if referenced {
                    metadata_references.push(format!("`{source_set}:{role}` → {property}"));
                }
            }
            let result = match (property, kind, removed_uuid.as_deref()) {
                ("HomePageWorkArea", "CommonForm" | "Role", Some(uuid)) => {
                    crate::remove::remove_home_page_assignments(&text, &qualified, Some(uuid))
                }
                _ => remove_composition_entries(
                    &text,
                    rules,
                    &qualified,
                    &metadata_search.owned_references,
                ),
            };
            let (updated, removed_entries) = result.map_err(|error| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, error).at_path(&at_path)
            })?;
            if removed_entries > 0 {
                let (referrer, _) = meta_remove_referrer(relative);
                cleaned.push((format!("{source_set}:{referrer}"), property));
                cleaned_files.push((
                    relative.clone(),
                    bytes.clone(),
                    meta_remove_composition_image(&bytes, updated.clone()),
                ));
                text = updated;
            }
        }
        if form_groups {
            let (updated, removed_entries) = remove_form_command_group_entries(&text, &qualified)
                .map_err(|error| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, error)
                    .at_path(at_path.clone())
            })?;
            if removed_entries > 0 {
                let (referrer, _) = meta_remove_referrer(relative);
                cleaned.push((format!("{source_set}:{referrer}"), "CommandInterface"));
                cleaned_files.push((
                    relative.clone(),
                    bytes.clone(),
                    meta_remove_composition_image(&bytes, updated.clone()),
                ));
                text = updated;
            }
        }
        if !skipped {
            let references = if relative
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("bsl"))
            {
                crate::remove::reference_query::module_references(
                    source_set,
                    relative,
                    &text,
                    search,
                    (kind == "FunctionalOption").then_some(name),
                )
            } else {
                meta_remove_references(source_set, relative, &text, search)
            };
            for reference in references {
                match reference {
                    MetaRemoveReference::Metadata { at, property } => {
                        metadata_references.push(format!("`{at}` → {property}"));
                    }
                    MetaRemoveReference::Code { at, line } => code_references.push((at, line)),
                }
            }
        }
        let done = index + 1;
        if done == total || done.is_multiple_of(report_interval) {
            reader.report_removal_scan(done, total);
        }
    }
    let subsystems_dir = root.join("Subsystems");
    if !strict
        && candidates.is_none()
        && unica_source_designer::read::path_is_dir(reader.ordinary_read(), &subsystems_dir)
    {
        let mut replacements = Vec::new();
        let mut reads = Vec::new();
        plan_meta_remove_subsystem_replacements(
            reader.ordinary_read(),
            reader.removal_observations(),
            &subsystems_dir,
            target.as_str(),
            &metadata_search.owned_references,
            &mut replacements,
            &mut reads,
        )
        .map_err(|error| {
            ApplyPlanError::new(ApplyPlanErrorKind::ProviderUnavailable, error)
                .at_path(at_path.clone())
        })?;
        for read in reads {
            let relative = staged_relative(root, &read.path, op_index)?;
            let observed = staged
                .read(&relative)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
            if observed.as_deref() != Some(read.raw.as_slice()) {
                return Err(ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidState,
                    "subsystem input changed while planning",
                ));
            }
        }
        for replacement in replacements {
            let relative = staged_relative(root, &replacement.path, op_index)?;
            let (referrer, _) = meta_remove_referrer(&relative);
            cleaned.push((format!("{source_set}:{referrer}"), "Content"));
            cleaned_files.push((relative, replacement.original, replacement.replacement));
        }
    }
    if !metadata_references.is_empty() {
        let diagnostics = std::iter::once(serde_json::json!({
            "code": "blocking_references",
            "references": metadata_references,
        }))
        .chain(cleaned.iter().map(|(at, property)| {
            serde_json::json!({
                "code": "composition_cleanup_pending",
                "at": at,
                "property": property,
            })
        }))
        .chain(code_references.iter().map(|(at, line)| {
            serde_json::json!({
                "code": "code_reference",
                "at": at,
                "line": line,
            })
        }))
        .collect();
        let mut shown = metadata_references
            .iter()
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if metadata_references.len() > 10 {
            shown.push_str(&format!(" and {} more", metadata_references.len() - 10));
        }
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidState,
            format!(
                "`{removed}` is referenced by other metadata: {shown}; remove these references first"
            ),
        )
        .at_path(at_path)
        .with_diagnostics(diagnostics));
    }
    // References only in module code or query-language text do not block
    // the removal: the plan names them, and executing its token confirms it.
    let code_warning = (!code_references.is_empty()).then(|| {
        let places = code_references
            .iter()
            .map(|(at, line)| serde_json::json!({"at": at, "line": line}))
            .collect::<Vec<_>>();
        let mut shown = code_references
            .iter()
            .take(5)
            .map(|(at, line)| format!("`{at}` line {line}"))
            .collect::<Vec<_>>()
            .join(", ");
        if code_references.len() > 5 {
            shown.push_str(&format!(" and {} more", code_references.len() - 5));
        }
        serde_json::json!({
            "code": "code_references",
            "at": at_path,
            "count": code_references.len(),
            "references": places,
            "message": format!(
                "module code or query text still refers to `{removed}`: {shown}; the removal leaves this text as it is"
            ),
        })
    });
    let mut touched = Vec::new();
    for relative in files
        .iter()
        .filter(|path| root.join(path).starts_with(&object_dir))
    {
        let preimage = staged
            .read(relative)
            .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
            .ok_or_else(|| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidState,
                    "payload input disappeared",
                )
            })?;
        staged
            .remove(relative, &preimage)
            .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
        touched.push(relative.clone());
    }
    for (relative, original, replacement) in cleaned_files {
        staged
            .replace(&relative, &original, replacement)
            .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
        touched.push(relative);
    }
    let owner_relative = PathBuf::from("Configuration.xml");
    let owner_preimage = staged
        .read(&owner_relative)
        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
        .ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                "the configuration descriptor was not found",
            )
            .at_path(at_path.clone())
        })?;
    let Some(owner_postimage) = unica_source_designer::registration::owner_registration_image(
        &owner_preimage,
        kind,
        name,
        false,
        op_index,
    )?
    else {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidSource,
            "metadata object is not registered by its owner",
        )
        .at_path(at_path));
    };
    staged
        .replace(&owner_relative, &owner_preimage, owner_postimage)
        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
    touched.push(owner_relative);
    staged
        .remove(&descriptor_relative, &descriptor_preimage)
        .map_err(|error| ApplyPlanError::staging(error, at_path))?;
    staged
        .remove_owned_directories(
            &PathBuf::from(layout.directory).join(name),
            &descriptor_relative,
            Path::new(layout.directory),
        )
        .map_err(|error| ApplyPlanError::staging(error, format!("ops[{op_index}].args.at")))?;
    touched.push(descriptor_relative);
    let effect = ProvisionalApplyEffect::spanning(
        touched,
        DomainEvent::new(
            DomainEventKind::MetadataChanged,
            target.as_str().to_string(),
        ),
        op_index,
    );
    let mut effect = match code_warning {
        Some(warning) => effect.with_warning(warning),
        None => effect,
    };
    if !cleaned.is_empty() {
        let mut shown = cleaned
            .iter()
            .take(10)
            .map(|(at, property)| format!("`{at}` → {property}"))
            .collect::<Vec<_>>()
            .join(", ");
        if cleaned.len() > 10 {
            shown.push_str(&format!(" and {} more", cleaned.len() - 10));
        }
        effect = effect.with_warning(serde_json::json!({
            "code": "composition_cleaned",
            "at": format!("ops[{op_index}].args.at"),
            "count": cleaned.len(),
            "entries": cleaned
                .iter()
                .map(|(at, property)| serde_json::json!({"at": at, "property": property}))
                .collect::<Vec<_>>(),
            "message": if kind == "CommandGroup" {
                format!(
                    "the removal also takes `{removed}` out of {shown}; the commands placed in it return to their default groups"
                )
            } else {
                format!("the removal also takes `{removed}` out of {shown}")
            },
        }));
    }
    provisional.push(effect);
    Ok(())
}

/// Sets the `lang` item of a multilingual property of the descriptor's own
/// `<Properties>`, keeping the other languages byte for byte; an empty
/// element becomes a one-item block. `None` when the descriptor is not XML
/// or has no such property.
pub fn set_ml_property(
    text: &str,
    tag: &str,
    indent: &str,
    lang: &str,
    value: &str,
) -> Option<String> {
    edit_descriptor_property(text, tag, |source, property| {
        unica_xml_format::localized::replace_language_value(source, property, indent, lang, value)
    })
}

/// Writes a multilingual property of the descriptor's own `<Properties>` as
/// exactly the given languages (#2163).
fn set_localized_property(
    text: &str,
    tag: &str,
    indent: &str,
    items: &[unica_metadata::LocalizedItem],
) -> Option<String> {
    let values = items
        .iter()
        .map(|item| (item.language.clone(), item.content.clone()))
        .collect::<Vec<_>>();
    edit_descriptor_property(text, tag, |source, property| {
        unica_xml_format::localized::replace_language_values(source, property, indent, &values)
    })
}

/// Sets a plain-text property of the descriptor's own `<Properties>`,
/// spelled with the element name the source uses.
fn set_plain_property(text: &str, tag: &str, value: &str) -> Option<String> {
    edit_descriptor_property(text, tag, |source, property| {
        let open = &source[property.range().start + 1..];
        let name = &open[..open
            .find(|ch: char| ch.is_whitespace() || ch == '>' || ch == '/')
            .unwrap_or(open.len())];
        if value.is_empty() {
            format!("<{name}/>")
        } else {
            format!(
                "<{name}>{}</{name}>",
                value
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
            )
        }
    })
}

fn set_configuration_name(source: &str, value: &str) -> Result<String, String> {
    use unica_source_designer::owner::{validate_source_set_owner, MD_CLASSES_NS};
    use unica_xml_format::read::{child_element_in_namespace, child_elements_in_namespace};

    let doc = roxmltree::Document::parse(source).map_err(|error| error.to_string())?;
    let root = doc.root_element();
    validate_source_set_owner(
        root,
        SourceSetKind::Configuration,
        Path::new("Configuration.xml"),
    )
    .map_err(|error| error.message)?;
    let artifact = child_element_in_namespace(root, "Configuration", MD_CLASSES_NS)
        .expect("validated configuration owner");
    let properties = child_elements_in_namespace(artifact, "Properties", MD_CLASSES_NS);
    let [properties] = properties.as_slice() else {
        return Err("the configuration root must have one Properties element".into());
    };
    let names = child_elements_in_namespace(*properties, "Name", MD_CLASSES_NS);
    let [name] = names.as_slice() else {
        return Err("the configuration root must have one Name property".into());
    };
    if name.children().any(|child| child.is_element()) {
        return Err("the configuration Name must contain only text".into());
    }
    // Configuration view reports the first DOM text node. Use the same
    // value for the no-op check, including when comments split the text.
    if name.text().unwrap_or_default() == value {
        return Ok(source.to_string());
    }

    let range = name.range();
    let tag = source[range.start + 1..range.end]
        .split(|ch: char| ch.is_whitespace() || ch == '>' || ch == '/')
        .next()
        .expect("parsed Name element");
    let escaped = unica_xml_format::text::escape_xml_text(value).replace('\r', "&#13;");
    let mut updated = source.to_string();
    updated.replace_range(range, &format!("<{tag}>{escaped}</{tag}>"));
    Ok(updated)
}

/// Rewrites the named parts of the composite property `tag` of the first
/// `<Properties>`, each in its own spelling; a part the file lacks gives
/// `None`. The values are closed platform names and need no escaping.
fn set_property_parts(text: &str, tag: &str, parts: &[(&str, String)]) -> Option<String> {
    let document = roxmltree::Document::parse(text).ok()?;
    let property = document
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == "Properties")?
        .children()
        .find(|node| node.is_element() && node.tag_name().name() == tag)?;
    let mut edits = Vec::new();
    for (part, value) in parts {
        let node = property
            .children()
            .find(|node| node.is_element() && node.tag_name().name() == *part)?;
        let open = &text[node.range().start + 1..];
        let name = &open[..open
            .find(|ch: char| ch.is_whitespace() || ch == '>' || ch == '/')
            .unwrap_or(open.len())];
        edits.push((node.range(), format!("<{name}>{value}</{name}>")));
    }
    edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut updated = text.to_string();
    for (range, replacement) in edits {
        updated.replace_range(range, &replacement);
    }
    Some(updated)
}

/// Rewrites the property `tag` of the first `<Properties>` of the document,
/// which is the descriptor object's own; `replace` builds the new element
/// from the source text and the property node.
fn edit_descriptor_property(
    text: &str,
    tag: &str,
    replace: impl FnOnce(&str, roxmltree::Node<'_, '_>) -> String,
) -> Option<String> {
    let document = roxmltree::Document::parse(text).ok()?;
    let property = document
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == "Properties")?
        .children()
        .find(|node| node.is_element() && node.tag_name().name() == tag)?;
    let replacement = replace(text, property);
    let mut updated = text.to_string();
    updated.replace_range(property.range(), &replacement);
    Some(updated)
}

/// Replaces the first `<Tag>…</Tag>` or `<Tag/>` inside `<Properties>`. A
/// prefixed descriptor is edited in the default-namespace spelling and keeps
/// its prefix.
fn replace_property_block(text: &str, tag: &str, replacement: &str) -> Option<String> {
    let (normalized, form) = unica_xml_format::prefix_form::PrefixForm::normalize(text).ok()?;
    let updated = replace_default_property_block(&normalized, tag, replacement)?;
    form.restore(&updated).ok()
}

fn replace_default_property_block(text: &str, tag: &str, replacement: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let empty = format!("<{tag}/>");
    let properties_start = text.find("<Properties>")?;
    let properties_end = text[properties_start..].find("</Properties>")? + properties_start;
    let scope = &text[properties_start..properties_end];
    let (start, end) = if let Some(index) = scope.find(&empty) {
        (index, index + empty.len())
    } else {
        let index = scope.find(&open)?;
        let close_index = scope[index..].find(&close)? + index + close.len();
        (index, close_index)
    };
    let mut updated = text.to_string();
    updated.replace_range(
        properties_start + start..properties_start + end,
        replacement.trim_start(),
    );
    Some(updated)
}

#[allow(clippy::too_many_arguments)]
fn plan_configuration_references(
    staged: &mut ApplyProposal<'_>,
    root: &[u8],
    source_set: &str,
    property: unica_metadata::descriptor_operations::DescriptorProperty,
    values: &[String],
    path: &str,
) -> Result<Vec<String>, ApplyPlanError> {
    let invalid_source =
        |message| ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(path);
    let registered = unica_source_designer::owner::prove_already_read_source_set_owner(
        Path::new("Configuration.xml"),
        root,
        SourceSetKind::Configuration,
    )
    .map_err(|error| invalid_source(error.message))?;
    let mut references = Vec::with_capacity(values.len());
    let mut seen = std::collections::HashSet::with_capacity(values.len());
    for (index, raw) in values.iter().enumerate() {
        let item_path = format!("{path}[{index}]");
        let invalid = |message| {
            ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message).at_path(&item_path)
        };
        let address = crate::configuration_reference_lists::target(property, raw, source_set)
            .map_err(invalid)?;
        let logical = address.logical_path();
        if !seen.insert(logical.clone()) {
            return Err(invalid(format!("`{address}` is listed twice")));
        }
        prove_configuration_reference_target(staged, &registered, &address, &item_path)?;
        references.push(logical);
    }
    Ok(references)
}

fn prove_configuration_reference_target(
    staged: &mut ApplyProposal<'_>,
    registered: &unica_source_designer::owner::PlatformXmlSourceSetOwnerEvidence,
    address: &unica_address::address::QualifiedAddress,
    path: &str,
) -> Result<(), ApplyPlanError> {
    let owner = &address.segments()[0];
    let kind = crate::configuration_references::xml_kind(owner.kind());
    let name = owner.name().expect("a root reference names an object");
    let invalid_source =
        |message| ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(path);
    if !registered.registers(kind, name) {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::NotFound,
            format!("`{address}` is not registered in Configuration.xml"),
        )
        .at_path(path));
    }
    let relative = if owner.kind() == NodeKind::OrdinaryInterface {
        Path::new(unica_source_designer::layout::ORDINARY_INTERFACE_DIRECTORY)
            .join(format!("{name}.xml"))
    } else {
        let target = MetadataAddress::parse_logical(&address.logical_path()).map_err(|error| {
            ApplyPlanError::new(ApplyPlanErrorKind::BadValue, error.to_string()).at_path(path)
        })?;
        metadata_descriptor_relative(&target, SourceSetKind::Configuration)
            .map_err(invalid_source)?
    };
    let bytes = staged
        .read_guarded_bounded(&relative, usize::MAX)
        .map_err(|error| ApplyPlanError::staging(error, path.to_string()))?
        .ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                format!("descriptor for `{address}` was not found"),
            )
            .at_path(path)
        })?;
    if owner.kind() == NodeKind::OrdinaryInterface {
        use unica_metadata::read_codec::MetadataReadCodec;
        crate::read_codec::DesignerMetadataReadCodec
            .ordinary_interface_synonym(&bytes, name)
            .map_err(invalid_source)?;
    } else {
        let descriptor =
            unica_source_designer::owner::prove_already_read_metadata_owner(&relative, &bytes)
                .map_err(|error| invalid_source(error.message))?;
        if descriptor.artifact_kind() != kind || descriptor.artifact_name() != Some(name) {
            return Err(invalid_source(format!(
                "descriptor does not identify `{address}`"
            )));
        }
        if owner.kind() == NodeKind::Language {
            let code = crate::language_code::read_code(&bytes).map_err(invalid_source)?;
            if code.trim().is_empty() {
                return Err(invalid_source(format!(
                    "Language {name} has empty LanguageCode"
                )));
            }
        }
    }
    Ok(())
}

fn plan_required_references(
    staged: &mut ApplyProposal<'_>,
    registered: &unica_source_designer::owner::PlatformXmlSourceSetOwnerEvidence,
    configuration: roxmltree::Node<'_, '_>,
    source_set: &str,
    changes: &unica_metadata::property_input::RequiredReferenceChanges,
    path: &str,
) -> Result<Vec<String>, ApplyPlanError> {
    let mut result = Vec::with_capacity(changes.references.len());
    let mut seen = std::collections::HashSet::new();
    for (index, raw) in changes.references.iter().enumerate() {
        let item_path = format!("{path}[{index}]");
        let invalid = |message| {
            ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message).at_path(&item_path)
        };
        let address = crate::configuration_reference_lists::target(changes.field, raw, source_set)
            .map_err(invalid)?;
        let logical = address.logical_path();
        if !seen.insert(logical.to_lowercase()) {
            return Err(invalid(format!("`{address}` is listed twice")));
        }
        let owner = &address.segments()[0];
        let kind = owner.kind().as_str();
        let name = owner.name().expect("the reference names an object");
        crate::configuration_reference_lists::require_registration(configuration, kind, name)
            .map_err(invalid)?;
        let target = MetadataAddress::parse_logical(&format!("{kind}.{name}"))
            .map_err(|error| invalid(error.to_string()))?;
        let (descriptor, bytes) = prove_registered_root_reference(
            staged,
            SourceSetKind::Configuration,
            registered,
            &target,
            &logical,
            &item_path,
        )?;
        if descriptor.version() != registered.version() {
            return Err(invalid(format!(
                "`{address}` has a different source format"
            )));
        }
        crate::configuration_reference_lists::require_target(&bytes, &address).map_err(invalid)?;
        result.push(logical);
    }
    Ok(result)
}

fn prove_creation_type_references(
    staged: &mut ApplyProposal<'_>,
    source_kind: SourceSetKind,
    source_set: &str,
    expected_format: &str,
    metadata_type: &MetadataType,
    op_index: usize,
) -> Result<(), ApplyPlanError> {
    let references = metadata_type
        .variants
        .iter()
        .enumerate()
        .filter_map(|(index, variant)| match variant {
            MetadataTypeVariant::Reference { metadata_path }
            | MetadataTypeVariant::DefinedType { metadata_path } => Some((index, metadata_path)),
            _ => None,
        });
    let mut references = references.peekable();
    let Some((index, _)) = references.peek() else {
        return Ok(());
    };
    let first_ref = format!("ops[{op_index}].args.values.type.variants[{index}].metadataPath");
    let root_path = Path::new("Configuration.xml");
    let root = staged
        .read(root_path)
        .map_err(|error| ApplyPlanError::staging(error, &first_ref))?
        .ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                "Configuration.xml was not found",
            )
            .at_path(&first_ref)
        })?;
    let registered = unica_source_designer::owner::prove_already_read_source_set_owner(
        root_path,
        &root,
        source_kind,
    )
    .map_err(|error| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, error.message).at_path(&first_ref)
    })?;
    for (index, target) in references {
        let path = format!("ops[{op_index}].args.values.type.variants[{index}].metadataPath");
        let (descriptor, _) = prove_registered_root_reference(
            staged,
            source_kind,
            &registered,
            target,
            &format!("{source_set}:{target}"),
            &path,
        )?;
        if descriptor.version() != Some(expected_format) {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                format!("type target `{target}` uses a different descriptor format"),
            )
            .at_path(path));
        }
    }
    Ok(())
}

fn prove_command_group_picture_reference(
    staged: &mut ApplyProposal<'_>,
    source_kind: SourceSetKind,
    operation: &MetaEditOperation,
    op_index: usize,
) -> Result<(), ApplyPlanError> {
    let MetaEditOperation::SetProperties { values } = operation else {
        return Ok(());
    };
    let Some(reference) = values.entries().iter().find_map(|(_, value)| match value {
        unica_metadata::MetaPropertyValue::Picture(Some(picture))
            if picture.reference.starts_with("CommonPicture.") =>
        {
            Some(picture.reference.as_str())
        }
        _ => None,
    }) else {
        return Ok(());
    };
    let path = format!("ops[{op_index}].args.values.Picture.Ref");
    let target = MetadataAddress::parse_logical(reference).map_err(|error| {
        ApplyPlanError::new(ApplyPlanErrorKind::BadValue, error.to_string()).at_path(&path)
    })?;
    let root_path = Path::new("Configuration.xml");
    let root = staged
        .read(root_path)
        .map_err(|error| ApplyPlanError::staging(error, &path))?
        .ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                "Configuration.xml was not found",
            )
            .at_path(&path)
        })?;
    let registered = unica_source_designer::owner::prove_already_read_source_set_owner(
        root_path,
        &root,
        source_kind,
    )
    .map_err(|error| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, error.message).at_path(&path)
    })?;
    prove_registered_root_reference(staged, source_kind, &registered, &target, reference, &path)?;
    Ok(())
}

fn prove_registered_root_reference(
    staged: &mut ApplyProposal<'_>,
    source_kind: SourceSetKind,
    registered: &unica_source_designer::owner::PlatformXmlSourceSetOwnerEvidence,
    target: &MetadataAddress,
    label: &str,
    path: &str,
) -> Result<
    (
        unica_source_designer::owner::PlatformXmlSourceSetOwnerEvidence,
        Vec<u8>,
    ),
    ApplyPlanError,
> {
    let invalid_source =
        |message| ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(path);
    let mut segments = target.segments();
    let kind = segments.next().expect("top-level reference kind");
    let name = segments.next().expect("top-level reference name");
    if !registered.registers(kind, name) {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::NotFound,
            format!("`{label}` is not registered in Configuration.xml"),
        )
        .at_path(path));
    }
    let relative = metadata_descriptor_relative(target, source_kind).map_err(invalid_source)?;
    let bytes = staged
        .read(&relative)
        .map_err(|error| ApplyPlanError::staging(error, path))?
        .ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                format!("descriptor for `{label}` was not found"),
            )
            .at_path(path)
        })?;
    let descriptor =
        unica_source_designer::owner::prove_already_read_metadata_owner(&relative, &bytes)
            .map_err(|error| invalid_source(error.message))?;
    if descriptor.artifact_kind() != kind || descriptor.artifact_name() != Some(name) {
        return Err(invalid_source(format!(
            "descriptor does not identify `{label}`"
        )));
    }
    Ok((descriptor, bytes))
}

fn edits_configuration_xml_in_place(
    (property, value): &(DescriptorProperty, DescriptorPropertyValue),
) -> bool {
    matches!(
        value,
        DescriptorPropertyValue::Mobile(_) | DescriptorPropertyValue::PermissionMessages(_)
    ) || matches!(
        property,
        DescriptorProperty::UsePurposes
            | DescriptorProperty::UsedMobileApplicationFunctionalities
            | DescriptorProperty::DefaultLanguage
            | DescriptorProperty::ScriptVariant
    )
}

fn stage_descriptor_properties(
    staged: &mut ApplyProposal<'_>,
    authority: &dyn ApplySourceAuthority,
    name: &str,
    relative: &std::path::Path,
    changes: &DescriptorPropertyChanges,
    op_index: usize,
    provisional: &mut Vec<ProvisionalApplyEffect>,
) -> Result<(), ApplyPlanError> {
    let source_kind = authority.source_kind();
    let at_path = format!("ops[{op_index}].args.at");
    let preimage = staged
        .read(relative)
        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
        .ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                "metadata descriptor was not found",
            )
            .at_path(at_path.clone())
        })?;
    let (_, body) = match preimage.strip_prefix(b"\xef\xbb\xbf") {
        Some(body) => (&b"\xef\xbb\xbf"[..], body),
        None => (&b""[..], preimage.as_slice()),
    };
    let source = String::from_utf8(body.to_vec()).map_err(|_| {
        ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidSource,
            "metadata descriptor is not UTF-8",
        )
        .at_path(at_path.clone())
    })?;
    let contains_in_place_edit = matches!(changes, DescriptorPropertyChanges::Configuration(configuration)
        if configuration.changes.iter().any(edits_configuration_xml_in_place));
    let (kind, postimage_text) = match changes {
        DescriptorPropertyChanges::LanguageCode { code, comment } => {
            let invalid = |message: String| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                    .at_path(at_path.clone())
            };
            // The target is a registered language whether or not the code
            // changes; the final code guard runs only for a changed code.
            let root_path = Path::new("Configuration.xml");
            let root = staged
                .read(root_path)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
                .ok_or_else(|| {
                    ApplyPlanError::new(
                        ApplyPlanErrorKind::NotFound,
                        "configuration descriptor was not found",
                    )
                    .at_path(at_path.clone())
                })?;
            let root = unica_source_designer::owner::prove_already_read_source_set_owner(
                root_path,
                &root,
                source_kind,
            )
            .map_err(|error| invalid(error.message))?;
            if !root.registers("Language", name) {
                return Err(ApplyPlanError::new(
                    ApplyPlanErrorKind::NotFound,
                    "metadata owner is not registered",
                )
                .at_path(at_path.clone()));
            }
            // Comment goes through the shared descriptor Comment writer; the
            // code is then replaced on that image.
            let commented = comment
                .as_deref()
                .map(|comment| {
                    crate::descriptor_comment::set_comment(
                        &source,
                        NodeKind::Language,
                        name,
                        comment,
                    )
                })
                .transpose()
                .map_err(invalid)?;
            let base = commented.as_deref().unwrap_or(&source);
            let text = crate::language_code::replace(base, name, code).map_err(invalid)?;
            (NodeKind::Language, text)
        }
        DescriptorPropertyChanges::FormDescriptor(target) => {
            let not_registered = |what: &str| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::NotFound,
                    format!("{what} is not registered"),
                )
                .at_path(at_path.clone())
            };
            let read = |staged: &mut ApplyProposal<'_>, path: &Path, what: &str| {
                staged
                    .read(path)
                    .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
                    .ok_or_else(|| {
                        ApplyPlanError::new(
                            ApplyPlanErrorKind::NotFound,
                            format!("{what} was not found"),
                        )
                        .at_path(at_path.clone())
                    })
            };
            if let Some((kind, owner)) = &target.registered {
                let root_path = Path::new("Configuration.xml");
                let root = read(staged, root_path, "configuration descriptor")?;
                let root = unica_source_designer::owner::prove_already_read_source_set_owner(
                    root_path,
                    &root,
                    source_kind,
                )
                .map_err(|error| {
                    ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, error.message)
                        .at_path(at_path.clone())
                })?;
                if !root.registers(kind, owner) {
                    return Err(not_registered("metadata owner"));
                }
            }
            if let Some(owner_relative) = &target.owner_relative {
                let owner = read(staged, owner_relative, "form owner descriptor")?;
                if !crate::form_descriptor::owner_registers_form(&owner, name) {
                    return Err(not_registered("form"));
                }
            }
            let kind = if target.values.common {
                NodeKind::CommonForm
            } else {
                NodeKind::Form
            };
            let text = crate::form_descriptor::set_form_descriptor_properties(
                &source,
                kind,
                name,
                &target.values.changes,
            )
            .map_err(|message| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                    .at_path(at_path.clone())
            })?;
            (kind, text)
        }
        DescriptorPropertyChanges::CommentOnly { kind, comment } => {
            let root_path = std::path::Path::new("Configuration.xml");
            let root = staged
                .read(root_path)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
                .ok_or_else(|| {
                    ApplyPlanError::new(
                        ApplyPlanErrorKind::NotFound,
                        "configuration descriptor was not found",
                    )
                    .at_path(at_path.clone())
                })?;
            let root = unica_source_designer::owner::prove_already_read_source_set_owner(
                root_path,
                &root,
                source_kind,
            )
            .map_err(|error| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, error.message)
                    .at_path(at_path.clone())
            })?;
            if !root.registers(kind.as_str(), name) {
                return Err(ApplyPlanError::new(
                    ApplyPlanErrorKind::NotFound,
                    "metadata owner is not registered",
                )
                .at_path(at_path.clone()));
            }
            let text = crate::descriptor_comment::set_comment(&source, *kind, name, comment)
                .map_err(|message| {
                    ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                        .at_path(at_path.clone())
                })?;
            (*kind, text)
        }
        DescriptorPropertyChanges::DocumentNumerator(changes) => {
            let invalid = |message: String| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                    .at_path(at_path.clone())
            };
            let root_path = Path::new("Configuration.xml");
            let root = staged
                .read(root_path)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
                .ok_or_else(|| invalid("configuration descriptor was not found".to_string()))?;
            let root = unica_source_designer::owner::prove_already_read_source_set_owner(
                root_path,
                &root,
                source_kind,
            )
            .map_err(|error| invalid(error.message))?;
            if !root.registers("DocumentNumerator", name) {
                return Err(invalid(format!(
                    "DocumentNumerator `{name}` is not registered in Configuration.xml"
                )));
            }
            // Comment goes through the shared descriptor Comment writer; the
            // numerator scalars are then patched on that image.
            let commented = changes
                .comment
                .as_deref()
                .map(|comment| {
                    crate::descriptor_comment::set_comment(
                        &source,
                        NodeKind::DocumentNumerator,
                        name,
                        comment,
                    )
                })
                .transpose()
                .map_err(invalid)?;
            let base = commented.as_deref().unwrap_or(&source);
            let text = crate::numerator_write::patch(base, name, changes).map_err(|message| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                    .at_path(at_path.clone())
            })?;
            (NodeKind::DocumentNumerator, text)
        }
        DescriptorPropertyChanges::WSReference(values) => {
            let invalid = |message: String| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                    .at_path(at_path.clone())
            };
            let root_path = std::path::Path::new("Configuration.xml");
            let root = staged
                .read(root_path)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
                .ok_or_else(|| invalid("configuration descriptor was not found".to_string()))?;
            let root = unica_source_designer::owner::prove_already_read_source_set_owner(
                root_path,
                &root,
                source_kind,
            )
            .map_err(|error| invalid(error.message))?;
            let owner = unica_source_designer::owner::prove_already_read_metadata_owner(
                relative, &preimage,
            )
            .map_err(|error| invalid(error.message))?;
            if source_kind != SourceSetKind::Configuration
                || !root_version::is_writable(root.version())
                || !root_version::is_writable(owner.version())
                || !root.registers("WSReference", name)
                || owner.artifact_kind() != "WSReference"
                || owner.artifact_name() != Some(name)
            {
                return Err(invalid("WSReference must match an existing registered configuration descriptor in format 2.20".to_string()));
            }
            let text = crate::ws_reference::patch_location_url(&source, name, &values.location_url)
                .map_err(invalid)?;
            let text = if let Some(comment) = &values.comment {
                crate::descriptor_comment::set_comment(&text, NodeKind::WsReference, name, comment)
                    .map_err(invalid)?
            } else {
                text
            };
            (NodeKind::WsReference, text)
        }
        DescriptorPropertyChanges::Queue(values) => {
            let invalid = |message: String| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                    .at_path(at_path.clone())
            };
            let root_path = std::path::Path::new("Configuration.xml");
            let root = staged
                .read(root_path)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
                .ok_or_else(|| invalid("configuration descriptor was not found".to_string()))?;
            let root = unica_source_designer::owner::prove_already_read_source_set_owner(
                root_path,
                &root,
                source_kind,
            )
            .map_err(|error| invalid(error.message))?;
            let owner = unica_source_designer::owner::prove_already_read_metadata_owner(
                relative, &preimage,
            )
            .map_err(|error| invalid(error.message))?;
            if source_kind != SourceSetKind::Configuration
                || !root.registers("Queue", name)
                || owner.artifact_kind() != "Queue"
                || owner.artifact_name() != Some(name)
            {
                return Err(invalid(
                    "Queue must match an existing registered configuration descriptor".to_string(),
                ));
            }
            let mut text = source.clone();
            for (key, value) in values.descriptor_values() {
                text = crate::queue_write::patch_property(&text, name, key, &value)
                    .map_err(invalid)?;
            }
            let text = if let Some(comment) = &values.comment {
                crate::descriptor_comment::set_comment(&text, NodeKind::Queue, name, comment)
                    .map_err(invalid)?
            } else {
                text
            };
            (NodeKind::Queue, text)
        }
        DescriptorPropertyChanges::PaletteColor(values) => {
            let invalid = |message: String| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                    .at_path(at_path.clone())
            };
            let root_path = std::path::Path::new("Configuration.xml");
            let root = staged
                .read(root_path)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
                .ok_or_else(|| invalid("configuration descriptor was not found".to_string()))?;
            let root = unica_source_designer::owner::prove_already_read_source_set_owner(
                root_path,
                &root,
                source_kind,
            )
            .map_err(|error| invalid(error.message))?;
            let owner = unica_source_designer::owner::prove_already_read_metadata_owner(
                relative, &preimage,
            )
            .map_err(|error| invalid(error.message))?;
            if source_kind != SourceSetKind::Configuration
                || !root.registers("PaletteColor", name)
                || owner.artifact_kind() != "PaletteColor"
                || owner.artifact_name() != Some(name)
            {
                return Err(invalid(
                    "PaletteColor must match an existing registered configuration descriptor"
                        .to_string(),
                ));
            }
            let text = match &values.color {
                Some(color) => crate::palette_color_write::patch_color(&source, name, color)
                    .map_err(invalid)?,
                None => source.clone(),
            };
            let text = if let Some(comment) = &values.comment {
                crate::descriptor_comment::set_comment(&text, NodeKind::PaletteColor, name, comment)
                    .map_err(invalid)?
            } else {
                text
            };
            (NodeKind::PaletteColor, text)
        }
        DescriptorPropertyChanges::StyleItem(values) => {
            let color = &values.color;
            let root_relative = Path::new("Configuration.xml");
            let root = staged
                .read(root_relative)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
                .ok_or_else(|| {
                    ApplyPlanError::new(ApplyPlanErrorKind::NotFound, "source-set owner is absent")
                        .at_path(at_path.clone())
                })?;
            let image = crate::style_color::StyleColorImage::parse_registered(
                &source,
                name,
                relative,
                &root,
                source_kind,
            )
            .map_err(|error| {
                let kind = match &error {
                    crate::style_color::ColorIssue::NotFound(_) => ApplyPlanErrorKind::NotFound,
                    crate::style_color::ColorIssue::Invalid(_) => ApplyPlanErrorKind::InvalidSource,
                    crate::style_color::ColorIssue::ReadOnly(_) => ApplyPlanErrorKind::InvalidState,
                };
                ApplyPlanError::new(kind, error.to_string()).at_path(at_path.clone())
            })?;
            let postimage = image.replace(*color);
            let checked = crate::style_color::StyleColorImage::parse(&postimage, name, relative)
                .map_err(|error| {
                    ApplyPlanError::new(
                        ApplyPlanErrorKind::Postcondition,
                        format!("StyleItem Color postimage is invalid: {error}"),
                    )
                    .at_path(at_path.clone())
                })?;
            if checked.color() != *color {
                return Err(ApplyPlanError::new(
                    ApplyPlanErrorKind::Postcondition,
                    "StyleItem Color postimage does not contain the requested color",
                )
                .at_path(at_path.clone()));
            }
            let postimage = if let Some(comment) = &values.comment {
                crate::descriptor_comment::set_comment(
                    &postimage,
                    NodeKind::StyleItem,
                    name,
                    comment,
                )
                .map_err(|message| {
                    ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                        .at_path(at_path.clone())
                })?
            } else {
                postimage
            };
            (NodeKind::StyleItem, postimage)
        }
        DescriptorPropertyChanges::FunctionalOption(values) => {
            let text =
                crate::functional_option::patch(&source, name, values).map_err(|message| {
                    ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                        .at_path(at_path.clone())
                })?;
            let (location, _) = crate::functional_option::read(&text, name).map_err(|message| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                    .at_path(at_path.clone())
            })?;
            crate::functional_option::validate_location(staged, source_kind, &location).map_err(
                |message| {
                    ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message)
                        .at_path(format!("ops[{op_index}].args.values.Location"))
                },
            )?;
            let text = if let Some(comment) = &values.comment {
                crate::descriptor_comment::set_comment(
                    &text,
                    NodeKind::FunctionalOption,
                    name,
                    comment,
                )
                .map_err(|message| {
                    ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                        .at_path(at_path.clone())
                })?
            } else {
                text
            };
            (NodeKind::FunctionalOption, text)
        }
        DescriptorPropertyChanges::RequiredReferences(values) => {
            let invalid = |message: String| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                    .at_path(at_path.clone())
            };
            let root_path = Path::new("Configuration.xml");
            let root = staged
                .read(root_path)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
                .ok_or_else(|| invalid("configuration descriptor was not found".into()))?;
            let (_, document) =
                unica_source_designer::owner::parse_platform_xml_document(root_path, &root)
                    .map_err(|error| invalid(error.message))?;
            let configuration =
                crate::descriptor_comment::direct(document.root_element(), "Configuration")
                    .map_err(invalid)?;
            crate::configuration_reference_lists::require_registration(
                configuration,
                values.owner.as_str(),
                name,
            )
            .map_err(invalid)?;
            let root = unica_source_designer::owner::prove_already_read_source_set_owner(
                root_path,
                &root,
                source_kind,
            )
            .map_err(|error| invalid(error.message))?;
            let owner = unica_source_designer::owner::prove_already_read_metadata_owner(
                relative, &preimage,
            )
            .map_err(|error| invalid(error.message))?;
            if source_kind != SourceSetKind::Configuration
                || root.is_configuration_extension()
                || !root_version::is_writable(root.version())
                || owner.version() != root.version()
            {
                return Err(invalid(
                    "expected a registered object of this configuration format".into(),
                ));
            }
            let path = format!("ops[{op_index}].args.values.{}", values.field.names()[0]);
            let refs = plan_required_references(
                staged,
                &root,
                configuration,
                authority.source_set_name(),
                values,
                &path,
            )?;
            let mut text = crate::configuration_reference_lists::replace_required(
                &source,
                values.owner,
                name,
                values.field,
                &refs,
            )
            .map_err(invalid)?;
            if let Some(comment) = &values.comment {
                text = crate::descriptor_comment::set_comment(&text, values.owner, name, comment)
                    .map_err(invalid)?;
            }
            (values.owner, text)
        }
        DescriptorPropertyChanges::CommonCommand { group, comment } => {
            use unica_source_designer::owner::prove_already_read_source_set_owner;
            let invalid = |message: String| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                    .at_path(at_path.clone())
            };
            let root_path = Path::new("Configuration.xml");
            let root = staged
                .read(root_path)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
                .ok_or_else(|| invalid("configuration descriptor was not found".to_string()))?;
            let root = prove_already_read_source_set_owner(root_path, &root, source_kind)
                .map_err(|error| invalid(error.message))?;
            if !root.registers("CommonCommand", name) {
                return Err(invalid("CommonCommand is not registered".to_string()));
            }
            if let Some(group_name) = group.strip_prefix("CommandGroup.") {
                let group_path = format!("ops[{op_index}].args.values.Group");
                let unavailable = || {
                    ApplyPlanError::new(
                        ApplyPlanErrorKind::BadValue,
                        format!("Group {group} must name a registered CommandGroup in this configuration"),
                    )
                    .at_path(group_path.clone())
                };
                if !root.registers("CommandGroup", group_name) {
                    return Err(unavailable());
                }
                let address = MetadataAddress::parse_logical(group).map_err(|_| unavailable())?;
                let descriptor = unica_source_designer::layout::metadata_descriptor_relative(
                    &address,
                    source_kind,
                )
                .map_err(|_| unavailable())?;
                let bytes = staged
                    .read(&descriptor)
                    .map_err(|error| ApplyPlanError::staging(error, group_path.clone()))?
                    .ok_or_else(unavailable)?;
                crate::common_command_group::prove_group_descriptor(&bytes, group_name).map_err(
                    |message| {
                        ApplyPlanError::new(
                            ApplyPlanErrorKind::InvalidSource,
                            format!("Group {group} descriptor is unreadable: {message}"),
                        )
                        .at_path(group_path)
                    },
                )?;
            }
            let text = crate::common_command_group::patch(&source, name, group).map_err(invalid)?;
            let text = if let Some(comment) = comment {
                crate::descriptor_comment::set_comment(
                    &text,
                    NodeKind::CommonCommand,
                    name,
                    comment,
                )
                .map_err(invalid)?
            } else {
                text
            };
            (NodeKind::CommonCommand, text)
        }
        DescriptorPropertyChanges::Role(unica_metadata::property_input::RolePropertyChanges {
            synonym,
            comment,
        }) => {
            let mut text = source.clone();
            let indent = "\t\t\t";
            if let Some(synonym) = synonym {
                text =
                    set_localized_property(&text, "Synonym", indent, synonym).ok_or_else(|| {
                        ApplyPlanError::new(
                            ApplyPlanErrorKind::InvalidSource,
                            "the role descriptor has no Synonym property",
                        )
                        .at_path(at_path.clone())
                    })?;
            }
            if let Some(comment) = comment {
                let block = if comment.is_empty() {
                    format!("{indent}<Comment/>")
                } else {
                    format!(
                        "{indent}<Comment>{}</Comment>",
                        comment
                            .replace('&', "&amp;")
                            .replace('<', "&lt;")
                            .replace('>', "&gt;")
                    )
                };
                text = replace_property_block(&text, "Comment", &block).ok_or_else(|| {
                    ApplyPlanError::new(
                        ApplyPlanErrorKind::InvalidSource,
                        "the role descriptor has no Comment property",
                    )
                    .at_path(at_path.clone())
                })?;
            }
            (NodeKind::Role, text)
        }
        DescriptorPropertyChanges::Subsystem(
            unica_metadata::property_input::SubsystemPropertyChanges {
                synonym,
                comment,
                explanation,
                include_help_in_contents,
                include_in_command_interface,
                use_one_command,
            },
        ) => {
            // Prove the descriptor before its existing local XML edits. The
            // typed patch changes only the configuration's default language.
            crate::subsystem::parse_subsystem_edit_model(&source, &relative.portable().to_string())
                .map_err(|message| {
                    ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                        .at_path(at_path.clone())
                })?;
            let mut text = source.clone();
            let indent = "\t\t\t";
            let missing = |tag: &str| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidSource,
                    format!("the subsystem descriptor has no {tag} property"),
                )
                .at_path(at_path.clone())
            };
            if let Some(synonym) = synonym {
                text = set_localized_property(&text, "Synonym", indent, synonym)
                    .ok_or_else(|| missing("Synonym"))?;
            }
            if let Some(comment) = comment {
                text = set_plain_property(&text, "Comment", comment)
                    .ok_or_else(|| missing("Comment"))?;
            }
            if let Some(explanation) = explanation {
                text = set_localized_property(&text, "Explanation", indent, explanation)
                    .ok_or_else(|| missing("Explanation"))?;
            }
            if let Some(value) = include_help_in_contents {
                text = set_plain_property(&text, "IncludeHelpInContents", &value.to_string())
                    .ok_or_else(|| missing("IncludeHelpInContents"))?;
            }
            if let Some(value) = include_in_command_interface {
                text = set_plain_property(&text, "IncludeInCommandInterface", &value.to_string())
                    .ok_or_else(|| missing("IncludeInCommandInterface"))?;
            }
            if let Some(value) = use_one_command {
                text = set_plain_property(&text, "UseOneCommand", &value.to_string())
                    .ok_or_else(|| missing("UseOneCommand"))?;
            }
            (NodeKind::Subsystem, text)
        }
        DescriptorPropertyChanges::Configuration(
            unica_metadata::property_input::ConfigurationPropertyChanges { changes, .. },
        ) => {
            let mut text = source.clone();
            let missing = |tag: &str| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidSource,
                    format!("the configuration root has no {tag} property"),
                )
                .at_path(at_path.clone())
            };
            for change in changes {
                let (property, value) = change;
                let tag = property.names()[0];
                let updated = match value {
                    DescriptorPropertyValue::Languages(items) => {
                        set_localized_property(&text, tag, "\t\t\t", items)
                    }
                    DescriptorPropertyValue::Text(value) if tag == "Name" => {
                        Some(set_configuration_name(&text, value).map_err(|message| {
                            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                                .at_path(at_path.clone())
                        })?)
                    }
                    DescriptorPropertyValue::Text(value)
                        if *property == DescriptorProperty::ScriptVariant =>
                    {
                        Some(
                            crate::configuration_references::set_script_variant(&text, value)
                                .map_err(|message| {
                                    ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                                        .at_path(format!("ops[{op_index}].args.values.{tag}"))
                                })?,
                        )
                    }
                    DescriptorPropertyValue::Text(value) => set_plain_property(&text, tag, value),
                    DescriptorPropertyValue::Boolean(value) => {
                        set_plain_property(&text, tag, &value.to_string())
                    }
                    DescriptorPropertyValue::Parts(parts) => set_property_parts(&text, tag, parts),
                    DescriptorPropertyValue::List(items)
                        if *property == DescriptorProperty::UsePurposes =>
                    {
                        Some(
                            crate::form_descriptor::set_purposes(
                                &text,
                                NodeKind::Configuration,
                                items,
                            )
                            .map_err(|message| {
                                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                                    .at_path(format!("ops[{op_index}].args.values.{tag}"))
                            })?,
                        )
                    }
                    DescriptorPropertyValue::List(items)
                        if *property
                            == DescriptorProperty::UsedMobileApplicationFunctionalities =>
                    {
                        Some(
                            crate::configuration::set_mobile_functionalities(&text, items)
                                .map_err(|message| {
                                    ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                                        .at_path(at_path.clone())
                                })?,
                        )
                    }
                    DescriptorPropertyValue::List(_) => return Err(missing(tag)),
                    DescriptorPropertyValue::Reference(target) => {
                        let path = format!("ops[{op_index}].args.values.{tag}");
                        let target = target
                            .as_deref()
                            .map(|raw| {
                                crate::configuration_reference_lists::target(
                                    *property,
                                    raw,
                                    authority.source_set_name(),
                                )
                                .map_err(|message| {
                                    ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message)
                                        .at_path(&path)
                                })
                            })
                            .transpose()?;
                        if let Some(target) = &target {
                            let registered =
                                unica_source_designer::owner::prove_already_read_source_set_owner(
                                    Path::new("Configuration.xml"),
                                    &preimage,
                                    SourceSetKind::Configuration,
                                )
                                .map_err(|error| {
                                    ApplyPlanError::new(
                                        ApplyPlanErrorKind::InvalidSource,
                                        error.message,
                                    )
                                    .at_path(&path)
                                })?;
                            prove_configuration_reference_target(
                                staged,
                                &registered,
                                target,
                                &path,
                            )?;
                        }
                        Some(
                            crate::configuration_references::replace(
                                &text,
                                *property,
                                target.as_ref(),
                            )
                            .map_err(|message| {
                                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                                    .at_path(&path)
                            })?,
                        )
                    }
                    DescriptorPropertyValue::PermissionMessages(value) => Some(
                        crate::configuration::set_mobile_permission_messages(&text, value)
                            .map_err(|message| {
                                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                                    .at_path(format!("ops[{op_index}].args.values.{tag}"))
                            })?,
                    ),
                    DescriptorPropertyValue::Mobile(value) => Some(
                        crate::configuration_mobile_lists::replace(&text, *property, value)
                            .map_err(|message| {
                                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                                    .at_path(format!("ops[{op_index}].args.values.{tag}"))
                            })?,
                    ),
                    DescriptorPropertyValue::References(references) => {
                        let path = format!("ops[{op_index}].args.values.{tag}");
                        let references = plan_configuration_references(
                            staged,
                            &preimage,
                            authority.source_set_name(),
                            *property,
                            references,
                            &path,
                        )?;
                        Some(
                            crate::configuration_reference_lists::replace(
                                &text,
                                *property,
                                &references,
                            )
                            .map_err(|message| {
                                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                                    .at_path(&path)
                            })?,
                        )
                    }
                }
                .ok_or_else(|| missing(tag))?;
                text = if contains_in_place_edit && !edits_configuration_xml_in_place(change) {
                    unica_xml_format::text::preserve_inserted_line_endings(&text, &updated)
                } else {
                    updated
                };
            }
            (NodeKind::Configuration, text)
        }
    };
    let postimage = if matches!(
        changes,
        DescriptorPropertyChanges::CommentOnly { .. }
            | DescriptorPropertyChanges::RequiredReferences(_)
            | DescriptorPropertyChanges::CommonCommand { .. }
            | DescriptorPropertyChanges::FormDescriptor(_)
            | DescriptorPropertyChanges::StyleItem(_)
            | DescriptorPropertyChanges::PaletteColor(_)
            | DescriptorPropertyChanges::Queue(_)
            | DescriptorPropertyChanges::WSReference(_)
    ) || matches!(changes, DescriptorPropertyChanges::FunctionalOption(values) if values.comment.is_some())
        || contains_in_place_edit
        || matches!(changes, DescriptorPropertyChanges::Configuration(configuration)
            if configuration.changes.iter().all(|(_, value)| matches!(value, DescriptorPropertyValue::References(_) | DescriptorPropertyValue::Reference(_))))
    {
        let mut image = preimage[..preimage.len() - source.len()].to_vec();
        image.extend_from_slice(postimage_text.as_bytes());
        image
    } else {
        unica_source_designer::registration::preserve_descriptor_image(
            &preimage,
            &source,
            &postimage_text,
        )
    };
    if postimage == preimage {
        return Ok(());
    }
    staged
        .replace(relative, &preimage, postimage)
        .map_err(|error| ApplyPlanError::staging(error, at_path))?;
    provisional.push(ProvisionalApplyEffect::single(
        relative.to_path_buf(),
        DomainEvent::new(
            match kind {
                NodeKind::Role => DomainEventKind::RoleChanged,
                NodeKind::Subsystem => DomainEventKind::SubsystemChanged,
                _ if source_kind == SourceSetKind::Extension => DomainEventKind::CfeChanged,
                _ => DomainEventKind::ConfigXmlChanged,
            },
            match changes {
                DescriptorPropertyChanges::FormDescriptor(target) => target.form.clone(),
                _ if kind == NodeKind::Configuration => name.to_string(),
                _ => format!("{}.{name}", kind.as_str()),
            },
        ),
        op_index,
    ));
    Ok(())
}

fn template_descriptor_xml(
    name: &str,
    kind: unica_metadata::MetaTemplateKind,
    format_version: &str,
    uuid: &str,
    lang: &str,
) -> String {
    let synonym = unica_metadata::identifier::split_camel_case(name)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let synonym_xml = if synonym.is_empty() {
        "\t\t\t<Synonym/>".to_owned()
    } else {
        format!(
            "\t\t\t<Synonym>\r\n\t\t\t\t<v8:item>\r\n\t\t\t\t\t<v8:lang>{lang}</v8:lang>\r\n\t\t\t\t\t<v8:content>{synonym}</v8:content>\r\n\t\t\t\t</v8:item>\r\n\t\t\t</Synonym>"
        )
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<MetaDataObject {} version=\"{format_version}\">\r\n\t<Template uuid=\"{uuid}\">\r\n\t\t<Properties>\r\n\t\t\t<Name>{name}</Name>\r\n{synonym_xml}\r\n\t\t\t<Comment/>\r\n\t\t\t<TemplateType>{}</TemplateType>\r\n\t\t</Properties>\r\n\t</Template>\r\n</MetaDataObject>",
        unica_source_designer::layout::full_md_namespace_declarations(format_version),
        kind.as_str()
    )
}

fn empty_data_composition_schema_xml() -> String {
    concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n",
        "<DataCompositionSchema xmlns=\"http://v8.1c.ru/8.1/data-composition-system/schema\" xmlns:dcscom=\"http://v8.1c.ru/8.1/data-composition-system/common\" xmlns:dcscor=\"http://v8.1c.ru/8.1/data-composition-system/core\" xmlns:dcsset=\"http://v8.1c.ru/8.1/data-composition-system/settings\" xmlns:v8=\"http://v8.1c.ru/8.1/data/core\" xmlns:v8ui=\"http://v8.1c.ru/8.1/data/ui\" xmlns:xs=\"http://www.w3.org/2001/XMLSchema\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\r\n",
        "\t<dataSource>\r\n\t\t<name>ИсточникДанных1</name>\r\n\t\t<dataSourceType>Local</dataSourceType>\r\n\t</dataSource>\r\n",
        "\t<settingsVariant>\r\n\t\t<dcsset:name>Основной</dcsset:name>\r\n\t\t<dcsset:presentation xsi:type=\"xs:string\">Основной</dcsset:presentation>\r\n\t\t<dcsset:settings xmlns:style=\"http://v8.1c.ru/8.1/data/ui/style\" xmlns:sys=\"http://v8.1c.ru/8.1/data/ui/fonts/system\" xmlns:web=\"http://v8.1c.ru/8.1/data/ui/colors/web\" xmlns:win=\"http://v8.1c.ru/8.1/data/ui/colors/windows\">\r\n\t\t\t<dcsset:item xsi:type=\"dcsset:StructureItemGroup\">\r\n\t\t\t\t<dcsset:selection>\r\n\t\t\t\t\t<dcsset:item xsi:type=\"dcsset:SelectedItemAuto\"/>\r\n\t\t\t\t</dcsset:selection>\r\n\t\t\t</dcsset:item>\r\n\t\t</dcsset:settings>\r\n\t</settingsVariant>\r\n",
        "</DataCompositionSchema>",
    )
    .to_string()
}

/// Adds `<Tag>Name</Tag>` to the owner's outer `ChildObjects` (the block
/// closed at two tabs) in the platform slot of its kind (#1385): before the
/// first entry of a kind the export writes later, else after the last
/// sibling of the same tag when there is one.
fn register_owner_child_ref(text: &str, tag: &str, name: &str) -> Option<String> {
    let entry = format!("\t\t\t<{tag}>{name}</{tag}>\n");
    let mut updated = text.to_string();
    if let Some(offset) =
        unica_source_designer::registration::platform_child_object_insertion_offset(text, tag)
    {
        updated.insert_str(offset, &entry);
        return Some(updated);
    }
    if let Some(index) = text.rfind(&format!("\n\t\t\t<{tag}>")) {
        let line_end = text[index + 1..].find('\n')? + index + 2;
        updated.insert_str(line_end, &entry);
        return Some(updated);
    }
    if let Some(close) = text.rfind("\n\t\t</ChildObjects>") {
        updated.insert_str(close + 1, &entry);
        return Some(updated);
    }
    // Compact layouts: an empty `<ChildObjects/>` or a close on the same
    // line as its content.
    if let Some(empty) = text.rfind("<ChildObjects/>") {
        updated.replace_range(
            empty..empty + "<ChildObjects/>".len(),
            &format!("<ChildObjects>\n{entry}\t\t</ChildObjects>"),
        );
        return Some(updated);
    }
    let close = text.rfind("</ChildObjects>")?;
    updated.insert_str(close, &format!("\n{entry}\t\t"));
    Some(updated)
}

fn stage_exchange_content(
    staged: &mut ApplyProposal<'_>,
    authority: &dyn ApplySourceAuthority,
    owner: &MetadataAddress,
    items: &[unica_metadata::MetaExchangeContentItem],
    op_index: usize,
    provisional: &mut Vec<ProvisionalApplyEffect>,
) -> Result<(), ApplyPlanError> {
    let path = format!("ops[{op_index}].args.items");
    let configuration = staged
        .read(Path::new("Configuration.xml"))
        .map_err(|e| ApplyPlanError::staging(e, path.clone()))?
        .ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                "Configuration.xml is absent",
            )
            .at_path(path.clone())
        })?;
    let invalid_configuration = |message: String| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(path.clone())
    };
    let configuration_text = std::str::from_utf8(&configuration)
        .map_err(|_| invalid_configuration("Configuration.xml is not UTF-8".into()))?;
    let configuration_doc = roxmltree::Document::parse(configuration_text)
        .map_err(|e| invalid_configuration(format!("invalid Configuration.xml: {e}")))?;
    const MD_NS: &str = "http://v8.1c.ru/8.3/MDClasses";
    let root = configuration_doc.root_element();
    if !root.has_tag_name((MD_NS, "MetaDataObject")) {
        return Err(invalid_configuration(
            "expected MetaDataObject in Configuration.xml".into(),
        ));
    }
    let mut configurations = root
        .children()
        .filter(|n| n.has_tag_name((MD_NS, "Configuration")));
    let configuration_node = configurations.next().ok_or_else(|| {
        invalid_configuration("Configuration.xml has no Configuration element".into())
    })?;
    if configurations.next().is_some() {
        return Err(invalid_configuration(
            "Configuration.xml has repeated Configuration elements".into(),
        ));
    }
    let mut compositions = configuration_node
        .children()
        .filter(|n| n.has_tag_name((MD_NS, "ChildObjects")));
    let composition = compositions.next().ok_or_else(|| {
        invalid_configuration("Configuration.xml has no ChildObjects element".into())
    })?;
    if compositions.next().is_some() {
        return Err(invalid_configuration(
            "Configuration.xml has repeated ChildObjects elements".into(),
        ));
    }
    let targets = std::iter::once((owner, format!("ops[{op_index}].args.at"))).chain(
        items.iter().enumerate().map(|(index, item)| {
            (
                &item.target,
                format!("ops[{op_index}].args.items[{index}].at"),
            )
        }),
    );
    for (target, target_path) in targets {
        let (_, _, text) = owner_descriptor_and_text(staged, authority, target, op_index)
            .map_err(|e| e.at_path(target_path.clone()))?;
        let (kind, name) = crate::edit::meta_edit_object_identity(&text).map_err(|e| {
            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, e).at_path(target_path.clone())
        })?;
        if !unica_metadata::metadata_name_eq(target.as_str(), &format!("{kind}.{name}")) {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                "content target descriptor identity does not match its address",
            )
            .at_path(target_path.clone()));
        }
        let registered = composition.children().any(|entry| {
            entry.has_tag_name((MD_NS, kind.as_str()))
                && entry.attributes().len() == 0
                && !entry.children().any(|n| n.is_element())
                && unica_metadata::metadata_name_eq(
                    &entry
                        .children()
                        .filter(|n| n.is_text())
                        .filter_map(|n| n.text())
                        .collect::<String>(),
                    &name,
                )
        });
        if !registered {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                "content target is not registered in Configuration.xml",
            )
            .at_path(target_path.clone()));
        }
    }
    let descriptor = metadata_descriptor_relative(owner, authority.source_kind())
        .map_err(|e| ApplyPlanError::new(ApplyPlanErrorKind::BadValue, e).at_path(path.clone()))?;
    // Заимствованный в расширение план хранит только добавления расширения
    // в форме платформы, с `ExtensionProperty` после них (#1924).
    let borrowed = authority.source_kind() == SourceSetKind::Extension
        && staged
            .read(&descriptor)
            .map_err(|e| ApplyPlanError::staging(e, path.clone()))?
            .and_then(|bytes| crate::xml_model::parse_meta_borrowing(&bytes).ok())
            .is_some_and(|borrowing| borrowing.extends.is_some());
    let relative = descriptor.with_extension("").join("Ext/Content.xml");
    // The platform omits Content.xml for an empty composition; the first
    // added item creates the file in the platform layout.
    let before = staged
        .read(&relative)
        .map_err(|e| ApplyPlanError::staging(e, path.clone()))?;
    let template = if borrowed {
        crate::exchange_content::empty_extension_content(authority.expected_format())
    } else {
        crate::exchange_content::empty_content(authority.expected_format())
    };
    let text =
        std::str::from_utf8(before.as_deref().unwrap_or(template.as_bytes())).map_err(|_| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                "ExchangePlan Content.xml is not UTF-8",
            )
            .at_path(path.clone())
        })?;
    let after = crate::exchange_content::update_content(text, items, borrowed)
        .map_err(|e| {
            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, e).at_path(path.clone())
        })?
        .into_bytes();
    let changed = match before {
        Some(before) if before != after => staged.replace(&relative, &before, after).map(|()| true),
        None if after != template.as_bytes() => staged.create(&relative, after).map(|()| true),
        _ => Ok(false),
    };
    let changed = changed.map_err(|e| ApplyPlanError::staging(e, path))?;
    if changed {
        provisional.push(ProvisionalApplyEffect::single(
            relative,
            DomainEvent::new(DomainEventKind::MetadataChanged, owner.as_str().to_owned()),
            op_index,
        ));
    }
    Ok(())
}

/// The final composition of every ExchangePlan named by the batch, read
/// from the staged image after all families planned their changes.
pub fn final_exchange_content(
    staged: &mut ApplyProposal<'_>,
    source_set_name: &str,
    source_kind: SourceSetKind,
    owners: impl Iterator<Item = MetadataAddress>,
) -> Result<Vec<unica_metadata::ExchangeContentPlanDetail>, ApplyPlanError> {
    use unica_metadata::{ExchangeContentPlanDetail, ExchangeContentPlanItem};
    let mut seen = std::collections::HashSet::new();
    let mut details = Vec::new();
    for owner in owners {
        if !seen.insert(owner.as_str().to_lowercase()) {
            continue;
        }
        let fail = |message| {
            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path("ops")
        };
        let relative = metadata_descriptor_relative(&owner, source_kind).map_err(fail)?;
        let Some(descriptor) = staged
            .read(&relative)
            .map_err(|e| ApplyPlanError::staging(e, "ops"))?
        else {
            continue;
        };
        let content = relative.with_extension("").join("Ext/Content.xml");
        let bytes = staged
            .read(&content)
            .map_err(|e| ApplyPlanError::staging(e, "ops"))?;
        // An absent file is the platform's empty composition.
        let bytes = bytes.unwrap_or_else(|| {
            let version =
                crate::dialect::root_version::of_set(&String::from_utf8_lossy(&descriptor));
            crate::exchange_content::empty_content(&version).into_bytes()
        });
        let text = std::str::from_utf8(&bytes).map_err(|e| fail(e.to_string()))?;
        let observed = crate::exchange_content::read_content(text).map_err(fail)?;
        if !observed.errors.is_empty() {
            return Err(fail(observed.errors.join("; ")));
        }
        details.push(ExchangeContentPlanDetail {
            at: format!("{}:{}", source_set_name, owner.as_str()),
            items: observed
                .items
                .into_iter()
                .map(|item| ExchangeContentPlanItem {
                    at: format!("{}:{}", source_set_name, item.target.as_str()),
                    auto_record: item.auto_record,
                })
                .collect(),
        });
    }
    Ok(details)
}

fn owner_descriptor_and_text(
    staged: &mut ApplyProposal<'_>,
    authority: &dyn ApplySourceAuthority,
    owner: &MetadataAddress,
    op_index: usize,
) -> Result<(PathBuf, Vec<u8>, String), ApplyPlanError> {
    let at_path = format!("ops[{op_index}].args.at");
    let relative =
        metadata_descriptor_relative(owner, authority.source_kind()).map_err(|message| {
            ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message).at_path(at_path.clone())
        })?;
    descriptor_and_text_at(staged, relative, at_path)
}

struct TemplateSource<'a, R> {
    reader: &'a R,
    authority: &'a dyn ApplySourceAuthority,
}

impl<R: MetadataPlanningRead> TemplateSource<'_, R> {
    fn owner_and_text(
        &self,
        staged: &mut ApplyProposal<'_>,
        owner: &MetadataAddress,
        op_index: usize,
    ) -> Result<(PathBuf, Vec<u8>, String), ApplyPlanError> {
        if !self.authority.source_kind().is_external() {
            return owner_descriptor_and_text(staged, self.authority, owner, op_index);
        }
        let at = format!("ops[{op_index}].args.at");
        let relative = self.reader.external_write_descriptor(staged, owner, &at)?;
        descriptor_and_text_at(staged, relative, at)
    }
}

fn descriptor_and_text_at(
    staged: &mut ApplyProposal<'_>,
    relative: PathBuf,
    at_path: String,
) -> Result<(PathBuf, Vec<u8>, String), ApplyPlanError> {
    let preimage = staged
        .read(&relative)
        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
        .ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                "metadata descriptor was not found",
            )
            .at_path(at_path.clone())
        })?;
    let text = String::from_utf8(
        preimage
            .strip_prefix(b"\xef\xbb\xbf")
            .unwrap_or(&preimage)
            .to_vec(),
    )
    .map_err(|_| {
        ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidSource,
            "metadata descriptor is not UTF-8",
        )
        .at_path(at_path)
    })?;
    Ok((relative, preimage, text))
}

fn bom_bytes(text: &str) -> Vec<u8> {
    let mut bytes = b"\xef\xbb\xbf".to_vec();
    bytes.extend_from_slice(text.as_bytes());
    bytes
}

fn stage_template_add<R: MetadataPlanningRead>(
    source: TemplateSource<'_, R>,
    template_seed: crate::child_resources::TemplateSeedEmitters,
    staged: &mut ApplyProposal<'_>,
    owner: &MetadataAddress,
    items: &[(String, unica_metadata::MetaTemplateKind)],
    op_index: usize,
    provisional: &mut Vec<ProvisionalApplyEffect>,
) -> Result<(), ApplyPlanError> {
    let authority = source.authority;
    use unica_metadata::MetaTemplateKind;
    let (owner_relative, owner_preimage, owner_source) =
        source.owner_and_text(staged, owner, op_index)?;
    if unica_source_designer::extension_mode::descriptor_is_borrowed(&owner_preimage) {
        unica_source_designer::extension_mode::admit_extension_operation(
            staged,
            authority.source_kind(),
            unica_source_contract::compatibility::ExtensionOperation::AddChildToBorrowed,
            &format!("ops[{op_index}]"),
        )?;
    }
    let (mut owner_text, owner_form) = if authority.source_kind().is_external() {
        (
            owner_source.clone(),
            unica_xml_format::prefix_form::PrefixForm::Default,
        )
    } else {
        unica_xml_format::prefix_form::PrefixForm::normalize(&owner_source).map_err(|message| {
            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                .at_path(format!("ops[{op_index}].args.at"))
        })?
    };
    let templates_dir = owner_relative.with_extension("").join("Templates");
    let lang = unica_source_designer::language::staged_text_language(
        staged,
        authority.source_kind(),
        op_index,
    )?;
    let mut touched = Vec::new();
    for (index, (name, kind)) in items.iter().enumerate() {
        let name_path = format!("ops[{op_index}].args.items[{index}].name");
        if !authority.source_kind().is_external()
            && owner_text.contains(&format!("<Template>{name}</Template>"))
        {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidState,
                format!("template `{name}` already exists on `{}`", owner.as_str()),
            )
            .at_path(name_path));
        }
        let payload_dir = templates_dir.join(name);
        if authority.source_kind().is_external()
            && !staged
                .enumerate_tree_with_root_absence(&payload_dir)
                .map_err(|error| ApplyPlanError::staging(error, name_path.clone()))?
                .1
        {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidState,
                "template payload directory already exists",
            )
            .at_path(name_path));
        }
        let mut resources = Vec::new();
        if authority.source_kind().is_external() {
            use unica_metadata::validation_subject::MetadataTemplateType;
            let template_type = MetadataTemplateType::from_descriptor_value(kind.as_str())
                .expect("closed template kind");
            // Designer omits the sidecar of a new empty external text document.
            if template_type != MetadataTemplateType::TextDocument {
                resources.push((
                    payload_dir.join(crate::edit::typed_template_primary_path(template_type)),
                    crate::child_resources::typed_template_initial_content(
                        template_seed,
                        template_type,
                        authority.expected_format(),
                    ),
                ));
            }
            if template_type == MetadataTemplateType::HtmlDocument {
                resources.push((
                    payload_dir.join(crate::edit::typed_template_page_path("ru")),
                    (template_seed.html_page)().as_bytes().to_vec(),
                ));
            }
        } else {
            let content = match kind {
            MetaTemplateKind::SpreadsheetDocument => unica_source_designer::layout::declare_format_namespaces(
                (template_seed.spreadsheet.0)(),
                authority.expected_format(),
            ),
            MetaTemplateKind::DataCompositionSchema => {
                unica_source_designer::layout::declare_element_format_namespaces(
                    empty_data_composition_schema_xml(),
                    "dcsset:settings",
                    authority.expected_format(),
                )
            }
            MetaTemplateKind::TextDocument | MetaTemplateKind::HtmlDocument | MetaTemplateKind::BinaryData => {
                return Err(ApplyPlanError::new(
                    ApplyPlanErrorKind::BadValue,
                    format!(
                        "template type `{}` needs content the planner cannot synthesize; create a SpreadsheetDocument or DataCompositionSchema template",
                        kind.as_str()
                    ),
                )
                .at_path(format!("ops[{op_index}].args.items[{index}].templateType")))
            }
        };
            resources.push((payload_dir.join("Ext/Template.xml"), bom_bytes(&content)));
        }
        let uuid = {
            use sha2::Digest;
            let digest = sha2::Sha256::digest(format!(
                "unica-v13-template-uuid-v1\0{}\0{}.Template.{name}",
                authority.source_set_name(),
                owner.as_str()
            ));
            let mut bytes = [0_u8; 16];
            bytes.copy_from_slice(&digest[..16]);
            bytes[6] = (bytes[6] & 0x0f) | 0x40;
            bytes[8] = (bytes[8] & 0x3f) | 0x80;
            uuid::Uuid::from_bytes(bytes).to_string()
        };
        let descriptor =
            template_descriptor_xml(name, *kind, authority.expected_format(), &uuid, &lang);
        let descriptor_relative = templates_dir.join(format!("{name}.xml"));
        resources.insert(0, (descriptor_relative, bom_bytes(&descriptor)));
        for (relative, bytes) in resources {
            if staged
                .read(&relative)
                .map_err(|error| ApplyPlanError::staging(error, name_path.clone()))?
                .is_some()
            {
                return Err(ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidState,
                    format!("`{}` already exists", relative.portable()),
                )
                .at_path(name_path));
            }
            staged
                .create(&relative, bytes)
                .map_err(|error| ApplyPlanError::staging(error, name_path.clone()))?;
            touched.push(relative);
        }
        owner_text = if authority.source_kind().is_external() {
            external_templates::register(&owner_text, owner, name).map_err(|error| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, error).at_path(&name_path)
            })?
        } else {
            register_owner_child_ref(&owner_text, "Template", name).ok_or_else(|| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidSource,
                    "the owner descriptor has no ChildObjects block to register the template",
                )
                .at_path(format!("ops[{op_index}].args.at"))
            })?
        };
    }
    let owner_text = owner_form.restore(&owner_text).map_err(|message| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
            .at_path(format!("ops[{op_index}].args.at"))
    })?;
    let owner_postimage = unica_source_designer::registration::preserve_descriptor_image(
        &owner_preimage,
        &owner_source,
        &owner_text,
    );
    staged
        .replace(&owner_relative, &owner_preimage, owner_postimage)
        .map_err(|error| ApplyPlanError::staging(error, format!("ops[{op_index}].args.at")))?;
    touched.push(owner_relative);
    provisional.push(ProvisionalApplyEffect::spanning(
        touched,
        DomainEvent::new(DomainEventKind::TemplateChanged, owner.as_str().to_string()),
        op_index,
    ));
    Ok(())
}

fn stage_template_set<R: MetadataPlanningRead>(
    source: TemplateSource<'_, R>,
    staged: &mut ApplyProposal<'_>,
    owner: &MetadataAddress,
    name: &str,
    values: &Map<String, Value>,
    op_index: usize,
    provisional: &mut Vec<ProvisionalApplyEffect>,
) -> Result<(), ApplyPlanError> {
    let authority = source.authority;
    let at_path = format!("ops[{op_index}].args.at");
    let (owner_relative, _, owner_source) = source.owner_and_text(staged, owner, op_index)?;
    let owner_source = unica_xml_format::prefix_form::PrefixForm::normalize(&owner_source)
        .map_err(|message| {
            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(at_path.clone())
        })?
        .0;
    if !authority.source_kind().is_external()
        && !owner_source.contains(&format!("<Template>{name}</Template>"))
    {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::NotFound,
            format!("`{}` has no template `{name}`", owner.as_str()),
        )
        .at_path(at_path));
    }
    let relative = owner_relative
        .with_extension("")
        .join("Templates")
        .join(format!("{name}.xml"));
    let preimage = staged
        .read(&relative)
        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
        .ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                "the template descriptor was not found",
            )
            .at_path(at_path.clone())
        })?;
    if authority.source_kind().is_external() {
        crate::validation::validate_external_template_format(
            &preimage,
            authority.expected_format(),
        )
        .map_err(|why| {
            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, why).at_path(&at_path)
        })?;
        let identity = crate::validation::validate_template_removal_identity(
            &owner_source,
            &preimage,
            owner,
            name,
            false,
        )
        .map_err(|why| {
            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, why).at_path(&at_path)
        })?;
        if let Some(next) = values.get("templateType").and_then(Value::as_str) {
            if identity.is_main_data_composition_schema && next != "DataCompositionSchema" {
                return Err(ApplyPlanError::new(ApplyPlanErrorKind::InvalidState,
                    "the main data composition schema of an external report must remain a DataCompositionSchema")
                    .at_path(format!("ops[{op_index}].args.values.templateType")));
            }
            if identity.template_type.as_deref() != Some(next)
                && !staged
                    .enumerate_tree_with_root_absence(&relative.with_extension(""))
                    .map_err(|error| ApplyPlanError::staging(error, &at_path))?
                    .0
                    .is_empty()
            {
                return Err(ApplyPlanError::new(ApplyPlanErrorKind::InvalidState,
                    "changing the type of an external template with existing resources would discard its content on export")
                    .at_path(format!("ops[{op_index}].args.values.templateType")));
            }
        }
    }
    let (_, body) = match preimage.strip_prefix(b"\xef\xbb\xbf") {
        Some(body) => (&b"\xef\xbb\xbf"[..], body),
        None => (&b""[..], preimage.as_slice()),
    };
    let mut text = String::from_utf8(body.to_vec()).map_err(|_| {
        ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidSource,
            "the template descriptor is not UTF-8",
        )
        .at_path(at_path.clone())
    })?;
    let source_text = text.clone();
    let text = if authority.source_kind().is_external() {
        external_templates::set_properties(&source_text, values, op_index)?
    } else {
        // The template descriptor is edited in the default-namespace spelling and
        // gets its own prefix back before writing.
        let (normalized, template_form) =
            unica_xml_format::prefix_form::PrefixForm::normalize(&text).map_err(|message| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                    .at_path(at_path.clone())
            })?;
        text = normalized;
        let string_value = |key: &str| -> Result<Option<String>, ApplyPlanError> {
            match values.get(key) {
                None => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(_) => Err(ApplyPlanError::new(
                    ApplyPlanErrorKind::BadValue,
                    format!("`{key}` must be a string"),
                )
                .at_path(format!("ops[{op_index}].args.values.{key}"))),
            }
        };
        let indent = "\t\t\t";
        if let Some(synonym) = string_value("synonym")? {
            // The whole value in NStr form names its languages (#2163).
            let items = unica_metadata::parse_nstr(&synonym).map_err(|message| {
                ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message)
                    .at_path(format!("ops[{op_index}].args.values.synonym"))
            })?;
            text = set_localized_property(&text, "Synonym", indent, &items).ok_or_else(|| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidSource,
                    "the template descriptor has no Synonym property",
                )
                .at_path(at_path.clone())
            })?;
        }
        if let Some(comment) = string_value("comment")? {
            let block = if comment.is_empty() {
                format!("{indent}<Comment/>")
            } else {
                format!(
                    "{indent}<Comment>{}</Comment>",
                    comment
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;")
                )
            };
            text = replace_property_block(&text, "Comment", &block).ok_or_else(|| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidSource,
                    "the template descriptor has no Comment property",
                )
                .at_path(at_path.clone())
            })?;
        }
        if let Some(kind) = string_value("templateType")? {
            let kind = unica_metadata::MetaTemplateKind::parse(&kind).map_err(|diagnostic| {
                ApplyPlanError::new(ApplyPlanErrorKind::BadValue, diagnostic.message)
                    .at_path(format!("ops[{op_index}].args.values.templateType"))
            })?;
            text = replace_property_block(
                &text,
                "TemplateType",
                &format!("{indent}<TemplateType>{}</TemplateType>", kind.as_str()),
            )
            .ok_or_else(|| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidSource,
                    "the template descriptor has no TemplateType property",
                )
                .at_path(at_path.clone())
            })?;
        }
        template_form.restore(&text).map_err(|message| {
            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(at_path.clone())
        })?
    };
    let postimage = unica_source_designer::registration::preserve_descriptor_image(
        &preimage,
        &source_text,
        &text,
    );
    if postimage == preimage {
        return Ok(());
    }
    staged
        .replace(&relative, &preimage, postimage)
        .map_err(|error| ApplyPlanError::staging(error, at_path))?;
    provisional.push(ProvisionalApplyEffect::single(
        relative,
        DomainEvent::new(
            DomainEventKind::TemplateChanged,
            format!("{}.Template.{name}", owner.as_str()),
        ),
        op_index,
    ));
    Ok(())
}

/// Include indentation and its newline only when the confirmed registration
/// is the sole token on that line; compact XML and comments keep their bytes.
fn template_removal_registration_span(
    source: &str,
    range: std::ops::Range<usize>,
) -> std::ops::Range<usize> {
    let line_start = source[..range.start].rfind('\n').map_or(0, |at| at + 1);
    let only_indent = source[line_start..range.start]
        .chars()
        .all(|character| matches!(character, ' ' | '\t' | '\r'));
    if only_indent && source[range.end..].starts_with("\r\n") {
        line_start..range.end + 2
    } else if only_indent && source[range.end..].starts_with('\n') {
        line_start..range.end + 1
    } else {
        range
    }
}

/// Удаление последней регистрации оставляет коллекцию в родном пустом
/// написании платформы, `<ChildObjects/>`, как форма и выгрузка 8.3.27.
/// Правка заменяет только эту коллекцию; соседние байты владельца прежние.
fn emptied_child_objects_edit(
    source: &str,
    registration: std::ops::Range<usize>,
) -> Option<(std::ops::Range<usize>, String)> {
    let collapsed = unica_source_designer::registration::empty_child_objects_after_removal(
        source,
        registration.clone(),
    )?;
    let document = roxmltree::Document::parse(source).ok()?;
    let parent = document
        .descendants()
        .find(|node| node.is_element() && node.range() == registration)?
        .parent_element()?
        .range();
    let tail = source.len() - parent.end;
    let replacement = collapsed
        .get(parent.start..collapsed.len() - tail)?
        .to_string();
    Some((parent, replacement))
}

fn stage_template_remove<R: MetadataPlanningRead>(
    source: TemplateSource<'_, R>,
    staged: &mut ApplyProposal<'_>,
    owner: &MetadataAddress,
    name: &str,
    op_index: usize,
    provisional: &mut Vec<ProvisionalApplyEffect>,
) -> Result<(), ApplyPlanError> {
    let authority = source.authority;
    let at_path = format!("ops[{op_index}].args.at");
    unica_source_designer::registration::require_untouched_staged_state(
        staged,
        "template.remove",
        &at_path,
    )?;
    let (owner_relative, owner_preimage, owner_source) =
        source.owner_and_text(staged, owner, op_index)?;
    let owner_source = owner_source.trim_start_matches('\u{feff}').to_string();
    let templates_dir = owner_relative.with_extension("").join("Templates");
    let descriptor_relative = templates_dir.join(format!("{name}.xml"));
    let descriptor_preimage = staged
        .read(&descriptor_relative)
        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
        .ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                "registered template descriptor is missing",
            )
            .at_path(at_path.clone())
        })?;
    let payload_relative = templates_dir.join(name);
    let (files, payload_absent) = staged
        .enumerate_tree_with_root_absence(&payload_relative)
        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
    let inherited = if payload_absent && authority.source_kind() == SourceSetKind::Extension {
        let configuration = staged
            .read(Path::new("Configuration.xml"))
            .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
            .ok_or_else(|| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidSource,
                    "extension root descriptor is missing",
                )
                .at_path(at_path.clone())
            })?;
        crate::validation::template_removal_has_inherited_owners(
            &configuration,
            &owner_preimage,
            &descriptor_preimage,
        )
        .map_err(|message| {
            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(at_path.clone())
        })?
    } else {
        false
    };
    if authority.source_kind().is_external() {
        crate::validation::validate_external_template_format(
            &descriptor_preimage,
            authority.expected_format(),
        )
        .map_err(|why| {
            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, why).at_path(&at_path)
        })?;
    }
    let identity = crate::validation::validate_template_removal_identity(
        &owner_source,
        &descriptor_preimage,
        owner,
        name,
        inherited,
    )
    .map_err(|message| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(at_path.clone())
    })?;
    // Макет двоичных данных без содержимого платформа выгружает одним
    // описанием, без каталога `Ext` (#2027): удалять у него нечего, кроме
    // описания и регистрации.
    let empty_binary = payload_absent && identity.template_type.as_deref() == Some("BinaryData");
    // An external template without resource files can round-trip as its
    // descriptor alone in all five externally creatable kinds.
    let empty_external = authority.source_kind().is_external()
        && files.is_empty()
        && identity
            .template_type
            .as_deref()
            .is_some_and(|kind| unica_metadata::MetaTemplateKind::parse(kind).is_ok());
    let empty_content = empty_binary || empty_external;
    if !inherited && !empty_content && files.is_empty() {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidSource,
            "template content is missing",
        )
        .at_path(at_path.clone()));
    }
    if let Some(kind) = identity.template_type.as_deref() {
        if let Some(primary) = crate::validation::template_removal_primary_path(kind) {
            let bytes = staged
                .read(&payload_relative.join(primary))
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
            match bytes {
                Some(bytes) => {
                    crate::validation::validate_template_removal_primary_image(kind, &bytes)
                        .map_err(|message| {
                            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                                .at_path(at_path.clone())
                        })?
                }
                None if inherited || empty_content => {}
                None => {
                    return Err(ApplyPlanError::new(
                        ApplyPlanErrorKind::InvalidSource,
                        "template primary resource is missing",
                    )
                    .at_path(at_path.clone()))
                }
            }
        }
    }
    let reference = format!("{}.Template.{name}", owner.as_str());
    let registration = emptied_child_objects_edit(&owner_source, identity.registration.clone())
        .unwrap_or_else(|| {
            (
                template_removal_registration_span(&owner_source, identity.registration),
                String::new(),
            )
        });
    let mut owner_edits = identity.reference_edits;
    owner_edits.push(registration);
    owner_edits.sort_by_key(|edit| std::cmp::Reverse(edit.0.start));
    let mut owner_text = owner_source.clone();
    for (range, replacement) in owner_edits {
        owner_text.replace_range(range, &replacement);
    }
    let mut touched = Vec::new();
    staged
        .remove(&descriptor_relative, &descriptor_preimage)
        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
    touched.push(descriptor_relative.clone());
    for relative in files {
        if let Some(preimage) = staged
            .read(&relative)
            .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
        {
            staged
                .remove(&relative, &preimage)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
            touched.push(relative);
        }
    }
    // The emptied payload and, when nothing else remains there, its
    // `Templates` collection go in the same publication: the platform does
    // not export empty template directories (#1997).
    staged
        .remove_owned_directories(&payload_relative, &descriptor_relative, &templates_dir)
        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
    staged
        .replace(
            &owner_relative,
            &owner_preimage,
            unica_source_designer::registration::preserve_descriptor_image(
                &owner_preimage,
                &owner_source,
                &owner_text,
            ),
        )
        .map_err(|error| ApplyPlanError::staging(error, at_path))?;
    touched.push(owner_relative);
    provisional.push(ProvisionalApplyEffect::spanning(
        touched,
        DomainEvent::new(DomainEventKind::TemplateChanged, reference),
        op_index,
    ));
    Ok(())
}

/// Stage one predefined-item change in the owner's `Ext/Predefined.xml`.
///
/// The file is read from the staged state, so an item added earlier in the
/// batch is visible to a later `set` or `remove` of the same batch. `set` and
/// `remove` find the item by the name in their address; the platform keeps
/// predefined names unique within the owner, nested items included.
#[allow(clippy::too_many_arguments)]
fn stage_predefined(
    staged: &mut ApplyProposal<'_>,
    authority: &dyn ApplySourceAuthority,
    owner: &MetadataAddress,
    kind: MetadataKind,
    change: &PredefinedChange,
    op_index: usize,
    final_code_type: Option<crate::predefined::PredefinedCodeType>,
    provisional: &mut Vec<ProvisionalApplyEffect>,
) -> Result<(), ApplyPlanError> {
    let at_path = format!("ops[{op_index}].args.at");
    let (owner_relative, _, owner_source) =
        owner_descriptor_and_text(staged, authority, owner, op_index)?;
    // Коды предопределённых проверяются по `CodeType` владельца; описание
    // без него (заимствованный справочник платформа выгружает так) не даёт
    // вида кодов, и запись отказывает тем же текстом, что и чтение.
    crate::predefined::require_predefined_code_type(kind, &owner_source).map_err(|message| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(at_path.clone())
    })?;
    let relative = owner_relative.with_extension("").join("Ext/Predefined.xml");
    let original = staged
        .read(&relative)
        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
    let item_id = |name: &str| -> Result<String, ApplyPlanError> {
        let found = match &original {
            Some(bytes) => {
                crate::predefined::predefined_item_id(bytes, kind, name).map_err(|message| {
                    ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                        .at_path(at_path.clone())
                })?
            }
            None => None,
        };
        found.ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                format!("`{}` has no predefined item `{name}`", owner.as_str()),
            )
            .at_path(at_path.clone())
        })
    };
    let operation = match change {
        PredefinedChange::Add(operation) => operation.clone(),
        PredefinedChange::Set { name, values } => predefined_update(
            authority.source_set_name(),
            owner,
            kind,
            &item_id(name)?,
            values,
            op_index,
        )?,
        PredefinedChange::Remove { name } => edit_operation(parse_legacy_edit(
            authority.source_set_name(),
            owner.clone(),
            kind,
            json!({"op": "remove", "collection": "predefinedItems", "ids": [item_id(name)?]}),
            |field| format!("ops[{op_index}].args.{field}"),
            op_index,
        )?),
    };
    let post_image = match final_code_type {
        Some(code_type) => crate::predefined::predefined_post_image_for_final_code_type(
            kind,
            owner,
            &owner_source,
            original.as_deref(),
            &operation,
            code_type,
        ),
        None => crate::predefined::predefined_post_image(
            kind,
            owner,
            &owner_source,
            original.as_deref(),
            &operation,
        ),
    }
    .map_err(|failure| {
        // A name or id already taken is the caller's to change: the
        // refusal asks for another value rather than for a human.
        let duplicate = failure
            .diagnostics
            .first()
            .filter(|diagnostic| diagnostic.code == MetaDiagnosticCode::AlreadyExists)
            .map(|diagnostic| diagnostic.message.clone());
        let error = meta_failure_to_plan_error(failure, op_index);
        let error = match (duplicate, error.path().map(str::to_string)) {
            (Some(message), Some(path)) => {
                ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message).at_path(path)
            }
            _ => error,
        };
        // The typed writer names fields of its own request (`elements[0]`,
        // `ids[0]`); the caller wrote `items`, `values` or the address.
        let path = error
            .path()
            .map(|path| match change {
                PredefinedChange::Add(_) => {
                    path.replacen("args.values.elements[", "args.items[", 1)
                }
                PredefinedChange::Set { .. } => path
                    .replacen("args.values.elements[0].name", "args.values.newName", 1)
                    .replacen("args.values.elements[0].id", "args.at", 1)
                    .replacen("args.values.elements[0]", "args.values", 1),
                PredefinedChange::Remove { .. } => {
                    path.replacen("args.values.ids[0]", "args.at", 1)
                }
            })
            .unwrap_or_else(|| format!("ops[{op_index}].args"));
        error.at_path(path)
    })?;
    let changed = match (&original, post_image) {
        (None, None) => false,
        (None, Some(post)) => {
            staged
                .create(&relative, post)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
            true
        }
        (Some(pre), Some(post)) if *pre != post => {
            staged
                .replace(&relative, pre, post)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
            true
        }
        (Some(_), Some(_)) => false,
        (Some(pre), None) => {
            staged
                .remove(&relative, pre)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?;
            true
        }
    };
    if changed {
        provisional.push(ProvisionalApplyEffect::single(
            relative,
            DomainEvent::new(DomainEventKind::MetadataChanged, owner.as_str().to_string()),
            op_index,
        ));
    }
    Ok(())
}

struct HelpPage<'a> {
    name: &'a str,
    language: &'a str,
}

fn stage_help_create<R: MetadataPlanningRead>(
    reader: &R,
    staged: &mut ApplyProposal<'_>,
    authority: &dyn ApplySourceAuthority,
    target: &MetadataAddress,
    page: HelpPage<'_>,
    op_index: usize,
    provisional: &mut Vec<ProvisionalApplyEffect>,
) -> Result<(), ApplyPlanError> {
    let HelpPage {
        name,
        language: lang,
    } = page;

    let at_path = format!("ops[{op_index}].args.at");
    // The help facet planner inspects the owner's forms on the physical root.
    unica_source_designer::registration::require_untouched_staged_state(
        staged,
        "help.create",
        &at_path,
    )?;
    let root = authority.source_root();
    let descriptor_relative = metadata_descriptor_relative(target, authority.source_kind())
        .map_err(|message| {
            ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message).at_path(at_path.clone())
        })?;
    if staged
        .read(&descriptor_relative)
        .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?
        .is_none()
    {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::NotFound,
            "metadata descriptor was not found",
        )
        .at_path(at_path));
    }
    let changes = crate::help::plan_help_facet_files(
        reader.ordinary_read(),
        &root.join(&descriptor_relative),
        target,
        name,
        lang,
    )
    .map_err(|failure| meta_failure_to_plan_error(failure, op_index))?;
    let mut touched = Vec::new();
    for (path, preimage, postimage) in changes {
        let relative = staged_relative(root, &path, op_index)?;
        match (preimage, postimage) {
            (None, Some(bytes)) => staged
                .create(&relative, bytes)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?,
            (Some(expected), Some(bytes)) => staged
                .replace(&relative, &expected, bytes)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?,
            (Some(expected), None) => staged
                .remove(&relative, &expected)
                .map_err(|error| ApplyPlanError::staging(error, at_path.clone()))?,
            (None, None) => continue,
        }
        touched.push(relative);
    }
    provisional.push(ProvisionalApplyEffect::spanning(
        touched,
        DomainEvent::new(
            DomainEventKind::MetadataChanged,
            target.as_str().to_string(),
        ),
        op_index,
    ));
    Ok(())
}

#[cfg(test)]
mod prefixed_property_block_tests {
    #[test]
    fn configuration_name_noop_uses_the_value_observed_by_view() {
        let prefixed = concat!(
            "<md:MetaDataObject xmlns:md=\"http://v8.1c.ru/8.3/MDClasses\">",
            "<md:Configuration><md:Properties><md:Name>A<!--memo-->B</md:Name></md:Properties>",
            "</md:Configuration></md:MetaDataObject>"
        );
        assert_eq!(
            super::set_configuration_name(prefixed, "A").unwrap(),
            prefixed
        );
        assert_eq!(
            super::set_configuration_name(prefixed, "AB").unwrap(),
            prefixed.replace("A<!--memo-->B", "AB")
        );
    }

    #[test]
    fn a_prefixed_descriptor_keeps_its_prefix_in_the_replaced_block() {
        let prefixed = concat!(
            "<md:MetaDataObject xmlns:md=\"http://v8.1c.ru/8.3/MDClasses\">",
            "<md:Role><md:Properties><md:Name>Q</md:Name><md:Comment/></md:Properties></md:Role>",
            "</md:MetaDataObject>"
        );
        let updated =
            super::replace_property_block(prefixed, "Comment", "<Comment>Reader</Comment>")
                .unwrap();
        assert_eq!(
            updated,
            prefixed.replace("<md:Comment/>", "<md:Comment>Reader</md:Comment>")
        );
        let default = prefixed.replace("md:", "").replace("xmlns:md=", "xmlns=");
        assert_eq!(
            super::replace_property_block(&default, "Comment", "<Comment>Reader</Comment>")
                .unwrap(),
            default.replace("<Comment/>", "<Comment>Reader</Comment>")
        );
    }
}
