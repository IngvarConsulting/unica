use crate::domain::apply::SourceCreation;
use std::path::{Path, PathBuf};
use unica_metadata_designer::source_bootstrap::{
    base_language_name, emit, ExtensionPurpose, SourceRoot,
};
use unica_source_contract::events::{DomainEvent, DomainEventKind};
use unica_source_contract::proposal::{
    reconcile_effects, ApplyPlanError, ApplyPlanErrorKind, PlannedApplyEffects,
    ProvisionalApplyEffect,
};
use unica_workspace::actor::ApplyAdmission;
use unica_workspace::apply::ApplyStagedState;

pub fn plan_source_creation(
    creation: &SourceCreation,
    admission: &ApplyAdmission,
) -> Result<(ApplyStagedState, PlannedApplyEffects), ApplyPlanError> {
    let invalid = |message| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
            .at_path("ops[0].args.values")
    };
    let id = uuid::Uuid::new_v4;
    let (files, artifact) = match creation {
        SourceCreation::Configuration { name } => (
            emit(name, SourceRoot::Configuration, id),
            "Configuration".to_owned(),
        ),
        SourceCreation::External { kind, name } => {
            let owner = unica_metadata::source_creation::anchor(kind.source_set()).as_str();
            (
                emit(name, SourceRoot::External(*kind), id),
                format!("{owner}.{name}"),
            )
        }
        SourceCreation::Extension {
            name,
            parent,
            name_prefix,
            purpose,
        } => {
            let source = parent.source_set();
            let base = admission.read_apply_dependency(source, Path::new("Configuration.xml"))?;
            let language = base_language_name(&base).map_err(|message| {
                ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
                    .at_path("ops[0].args.values.parent")
            })?;
            let language = admission.read_apply_dependency(
                source,
                &Path::new("Languages").join(format!("{language}.xml")),
            )?;
            let purpose = match purpose.as_str() {
                "Patch" => ExtensionPurpose::Patch,
                "Customization" => ExtensionPurpose::Customization,
                "AddOn" => ExtensionPurpose::AddOn,
                _ => {
                    return Err(ApplyPlanError::new(
                        ApplyPlanErrorKind::BadValue,
                        "unknown extension purpose",
                    )
                    .at_path("ops[0].args.values.purpose"))
                }
            };
            (
                emit(
                    name,
                    SourceRoot::Extension {
                        base_configuration: &base,
                        base_language: &language,
                        name_prefix,
                        purpose,
                    },
                    id,
                ),
                "Configuration".to_owned(),
            )
        }
        SourceCreation::ExtensionImport { .. } => {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidState,
                "extension import needs its converted source tree",
            ));
        }
    };
    stage_created_sources(admission, files.map_err(invalid)?, artifact)
}

pub fn stage_created_sources(
    admission: &ApplyAdmission,
    files: impl IntoIterator<Item = (impl Into<PathBuf>, Vec<u8>)>,
    artifact: String,
) -> Result<(ApplyStagedState, PlannedApplyEffects), ApplyPlanError> {
    let mut staged = admission
        .staged_state()
        .map_err(|error| ApplyPlanError::staging(error, "ops[0]"))?;
    let mut paths = Vec::new();
    for (relative, bytes) in files {
        let path = relative.into();
        staged
            .create(&path, bytes)
            .map_err(|error| ApplyPlanError::staging(error, "ops[0]"))?;
        paths.push(path);
    }
    let effect = ProvisionalApplyEffect::spanning(
        paths,
        DomainEvent::new(DomainEventKind::MetadataChanged, artifact),
        0,
    );
    let effects = reconcile_effects(staged.planned_changes(), vec![effect]);
    Ok((staged, effects))
}
