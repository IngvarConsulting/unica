pub use super::extension_update::{installed_mode_in_refusal, ExtensionUpdateDetails};
use super::{extension_package::PreparedExtensionPackage, extension_update};
use crate::domain::apply::{ApplyRequest, ApplyValidationError, ExtensionUpdate};
use std::path::Path;
use unica_source_contract::{
    compatibility::CompatibilityMode,
    proposal::{ApplyPlanError, PlannedApplyEffects, ReadOnlyMode},
    SourceProfile,
};
use unica_workspace::{
    actor::{ApplyAdmission, ProviderRootBinding},
    apply::ApplyStagedState,
};

pub type LoadPackage<'a> = dyn Fn(
        &mut ApplyAdmission,
        &Path,
        SourceProfile,
    ) -> Result<PreparedExtensionPackage, ApplyPlanError>
    + 'a;
pub type PlannedUpdate = Result<
    (
        ApplyStagedState,
        PlannedApplyEffects,
        ExtensionUpdateDetails,
    ),
    ApplyPlanError,
>;

pub struct ApplyHandler(Option<ExtensionUpdate>);

pub fn select(request: &ApplyRequest) -> Result<ApplyHandler, ApplyValidationError> {
    request.extension_update().map(ApplyHandler)
}

impl ApplyHandler {
    pub fn is_package_mode_refusal(&self, error: &ApplyPlanError) -> bool {
        self.0.is_some() && error.path() == Some(extension_update::INPUT)
    }

    pub fn plan(
        &self,
        request: &ApplyRequest,
        binding: &ProviderRootBinding,
        admission: &mut ApplyAdmission,
        confirmed: &dyn Fn(&ReadOnlyMode, Option<CompatibilityMode>, bool) -> bool,
        prepare_package: &LoadPackage<'_>,
    ) -> Option<PlannedUpdate> {
        let update = self.0.as_ref()?;
        Some(extension_update::plan(
            request,
            update,
            binding,
            admission,
            confirmed,
            prepare_package,
        ))
    }
}
