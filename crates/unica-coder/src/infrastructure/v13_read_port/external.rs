use super::{identity_metadata_payload_from_evidence, ProviderReadAuthority, ViewError};
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use unica_address::module_routes::ModuleRouteKind;
use unica_address::source_target::MetadataAddress;
use unica_metadata::read_codec::{ExternalInlineReadError, ReadStopped};
use unica_refusal::{RefusalCode, RefusalDetail};
use unica_source_contract::read::{SourceDirectory, SourceEntry};
use unica_source_designer::owner::prove_already_read_source_set_owner;

impl ProviderReadAuthority {
    fn external_inventory_with_checkpoint(
        &self,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<Arc<unica_source_designer::external_artifact::ExternalArtifactInventory>, ViewError>
    {
        checkpoint()?;
        if let Some(inventory) = self
            .external_artifacts
            .lock()
            .map_err(|_| {
                ViewError::detailed(
                    RefusalDetail::CachePoisoned,
                    "external inventory cache is poisoned",
                )
            })?
            .as_ref()
            .cloned()
        {
            return Ok(inventory);
        }
        let inventory = crate::infrastructure::external_artifact_inventory::read_inventory(
            &self.root,
            self.source_set_kind,
            checkpoint,
        )?;
        checkpoint()?;
        self.cache_external_inventory(inventory)
    }

    fn cache_external_inventory(
        &self,
        inventory: unica_source_designer::external_artifact::ExternalArtifactInventory,
    ) -> Result<Arc<unica_source_designer::external_artifact::ExternalArtifactInventory>, ViewError>
    {
        let inventory = Arc::new(inventory);
        // An empty root cannot establish an external source inventory. Do not
        // retain that negative observation as a successful owner mapping.
        if inventory.is_empty() {
            return Ok(inventory);
        }
        *self.external_artifacts.lock().map_err(|_| {
            ViewError::detailed(
                RefusalDetail::CachePoisoned,
                "external inventory cache is poisoned",
            )
        })? = Some(Arc::clone(&inventory));
        Ok(inventory)
    }

    fn writable_external_owner(
        &self,
        name: &str,
        format: &str,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<Option<unica_source_designer::external_artifact::ExternalArtifactBinding>, ViewError>
    {
        let (inventory, comparator) =
            crate::infrastructure::external_artifact_inventory::read_inventory_for_write(
                &self.root,
                self.source_set_kind,
                checkpoint,
            )?;
        let inventory = self.cache_external_inventory(inventory)?;
        checkpoint()?;
        let Some(comparator) = comparator.filter(|_| inventory.has_uniform_format(format)) else {
            return Ok(None);
        };
        let Ok(Some(owner)) = inventory.owner_with_exclusive_payload(name, |left, right| {
            comparator.names_equivalent(left, right)
        }) else {
            return Ok(None);
        };
        let payload = owner.payload().as_os_str();
        let normal_path = matches!(
            comparator.names_equivalent(
                payload,
                OsStr::new(unica_workspace::paths::GENERATED_DIR_NAME)
            ),
            Ok(false)
        );
        Ok(normal_path.then(|| owner.clone()))
    }

    pub(crate) fn external_member_add_availability(
        &self,
        name: &str,
        format: &str,
        check_attribute: bool,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<(bool, bool), ViewError> {
        let Some(owner) = self.writable_external_owner(name, format, checkpoint)? else {
            return Ok((false, false));
        };
        let form = can_reach_collection(&self.root, owner.payload().as_os_str(), "Forms");
        if !check_attribute {
            return Ok((form, false));
        }
        let inventory = self.external_inventory_with_checkpoint(checkpoint)?;
        let shared = crate::infrastructure::external_artifact_inventory::shared_payload_directory(
            &self.root, &inventory, &owner,
        )
        .map_err(|error| ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string()))?;
        Ok((form, !shared))
    }

    pub(crate) fn can_remove_external_form(
        &self,
        name: &str,
        form: &str,
        format: &str,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<bool, ViewError> {
        let Some(owner) = self.writable_external_owner(name, format, checkpoint)? else {
            return Ok(false);
        };
        let inventory = self.external_inventory_with_checkpoint(checkpoint)?;
        if crate::infrastructure::external_artifact_inventory::shared_payload_directory(
            &self.root, &inventory, &owner,
        )
        .map_err(|error| ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string()))?
        {
            return Ok(false);
        }
        let Some(bytes) =
            self.read_optional_relative_with_checkpoint(owner.descriptor(), checkpoint)?
        else {
            return Ok(false);
        };
        if !prove_already_read_source_set_owner(owner.descriptor(), &bytes, self.source_set_kind)
            .is_ok_and(|proof| proof.registers_once("Form", form))
        {
            return Ok(false);
        }
        let path = owner.payload().join("Forms").join(format!("{form}.xml"));
        if !self
            .root
            .open_relative_regular_nofollow(&path)
            .and_then(|file| file.hard_link_count())
            .is_ok_and(|n| n == 1)
        {
            return Ok(false);
        }
        let Some(bytes) = self.read_optional_relative_with_checkpoint(&path, checkpoint)? else {
            return Ok(false);
        };
        Ok(std::str::from_utf8(&bytes).is_ok_and(|s| {
            unica_forms_designer::planner::validate_external_form_descriptor(
                s.trim_start_matches('\u{feff}'),
                form,
                format,
            )
            .is_ok()
        }))
    }

    pub(crate) fn can_write_external_template(
        &self,
        name: &str,
        template: Option<&str>,
        format: &str,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<bool, ViewError> {
        let Some(owner) = self.writable_external_owner(name, format, checkpoint)? else {
            return Ok(false);
        };
        if !can_reach_collection(&self.root, owner.payload().as_os_str(), "Templates") {
            return Ok(false);
        }
        let inventory = self.external_inventory_with_checkpoint(checkpoint)?;
        let shared = crate::infrastructure::external_artifact_inventory::shared_payload_directory(
            &self.root, &inventory, &owner,
        )
        .map_err(|error| ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string()))?;
        if shared {
            return Ok(false);
        }
        let Some(template) = template else {
            return Ok(true);
        };
        let relative = owner
            .payload()
            .join("Templates")
            .join(format!("{template}.xml"));
        let mut read = |path: &Path| {
            if !self
                .root
                .open_relative_regular_nofollow(path)
                .and_then(|file| file.hard_link_count())
                .is_ok_and(|count| count == 1)
            {
                return Ok(None);
            }
            self.read_optional_relative_with_checkpoint(path, checkpoint)
        };
        let (Some(descriptor), Some(template_bytes)) =
            (read(owner.descriptor())?, read(&relative)?)
        else {
            return Ok(false);
        };
        let Ok(owner_source) = std::str::from_utf8(&descriptor) else {
            return Ok(false);
        };
        let root = unica_metadata::source_creation::anchor(self.source_set_kind).as_str();
        let Ok(address) = MetadataAddress::parse_logical(&format!("{root}.{name}")) else {
            return Ok(false);
        };
        use unica_metadata_designer::validation::{
            validate_external_template_format, validate_template_removal_identity,
        };
        Ok(
            validate_external_template_format(&template_bytes, format).is_ok()
                && validate_template_removal_identity(
                    owner_source,
                    &template_bytes,
                    &address,
                    template,
                    false,
                )
                .is_ok(),
        )
    }

    pub(crate) fn can_write_external_module(
        &self,
        target: &MetadataAddress,
        route: ModuleRouteKind,
        form_xml: Option<&Path>,
        format: &str,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<bool, ViewError> {
        self.can_write_external_resource(target, route, form_xml, true, format, checkpoint)
    }

    pub(crate) fn can_write_external_form(
        &self,
        form: &MetadataAddress,
        format: &str,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<bool, ViewError> {
        let invalid = |message| ViewError::detailed(RefusalDetail::SourceUnreadable, message);
        let target =
            unica_source_designer::module_layout::form_module_target(form).map_err(invalid)?;
        let wrapper =
            unica_source_designer::layout::metadata_descriptor_relative(form, self.source_set_kind)
                .map_err(invalid)?;
        let body = wrapper.with_extension("").join("Ext/Form.xml");
        self.can_write_external_resource(
            &target,
            ModuleRouteKind::NestedForm,
            Some(&body),
            false,
            format,
            checkpoint,
        )
    }

    fn can_write_external_resource(
        &self,
        target: &MetadataAddress,
        route: ModuleRouteKind,
        form_xml: Option<&Path>,
        check_module: bool,
        format: &str,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<bool, ViewError> {
        let unavailable = |error| ViewError::detailed(RefusalDetail::SourceUnreadable, error);
        let (_, name, _) =
            unica_source_designer::layout::external_owner_parts(target, self.source_set_kind)
                .map_err(unavailable)?;
        let Some(owner) = self.writable_external_owner(name, format, checkpoint)? else {
            return Ok(false);
        };
        let inventory = self.external_inventory_with_checkpoint(checkpoint)?;
        if crate::infrastructure::external_artifact_inventory::shared_payload_directory(
            &self.root, &inventory, &owner,
        )
        .map_err(|error| unavailable(error.to_string()))?
        {
            return Ok(false);
        }
        let plan = owner
            .module_owner_plan(target, route, self.source_set_kind)
            .map_err(unavailable)?;
        let mut writable_read = |relative: &Path| {
            checkpoint()?;
            if !self
                .root
                .open_relative_regular_nofollow(relative)
                .and_then(|file| file.hard_link_count())
                .is_ok_and(|count| count == 1)
            {
                return Ok(None);
            }
            self.read_optional_relative_with_checkpoint(relative, checkpoint)
        };
        let form_descriptor = form_xml
            .and_then(|_| plan.descriptors.last())
            .map(|descriptor| descriptor.relative.as_path());
        let proof = unica_source_designer::event_owner::prove_observed_owner_plan(
            &plan,
            Some(format),
            |relative| {
                let bytes = writable_read(relative).map_err(Some)?;
                if form_descriptor == Some(relative) {
                    Ok(bytes.filter(|bytes| {
                        crate::infrastructure::external_artifact_inventory::is_managed_form_descriptor(bytes)
                    }))
                } else {
                    Ok(bytes)
                }
            },
            |_| None,
        );
        match proof {
            Ok(()) => {}
            Err(Some(error)) => return Err(error),
            Err(None) => return Ok(false),
        }
        if let Some(form_xml) = form_xml {
            let form = owner.physical_path(form_xml).map_err(unavailable)?;
            let valid = writable_read(&form)?.is_some_and(|bytes| {
                crate::infrastructure::external_artifact_inventory::has_literal_managed_form_format(
                    &form, &bytes, format,
                )
            });
            if !valid {
                return Ok(false);
            }
        }
        if !check_module {
            return Ok(true);
        }
        let logical =
            unica_source_designer::module_layout::module_relative(target, self.source_set_kind)
                .map_err(unavailable)?;
        let module = owner.physical_path(&logical).map_err(unavailable)?;
        checkpoint()?;
        match self.root.open_relative_regular_nofollow(&module) {
            Ok(file) => Ok(file.hard_link_count().is_ok_and(|count| count == 1)),
            Err(error) => Ok(error.kind() == ErrorKind::NotFound),
        }
    }

    pub(super) fn external_inventory_payload(
        &self,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<Value, ViewError> {
        let inventory = self.external_inventory_with_checkpoint(checkpoint)?;
        if inventory.is_empty() {
            return Err(ViewError::detailed(
                RefusalDetail::SourceUnreadable,
                "external source set has no valid top-level owner descriptors",
            ));
        }
        Ok(json!({"format":"PlatformXml","name":self.source_set,
            "registeredObjects":inventory.iter().map(|binding|json!({"kind":binding.kind(),"name":binding.name()})).collect::<Vec<_>>()
        }))
    }

    pub(super) fn external_physical_path(
        &self,
        target: &MetadataAddress,
        canonical: PathBuf,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<PathBuf, ViewError> {
        let (_, name, _) =
            unica_source_designer::layout::external_owner_parts(target, self.source_set_kind)
                .map_err(|message| ViewError::detailed(RefusalDetail::SourceUnreadable, message))?;
        if let Some(binding) = &self.point_external_artifact {
            if binding.name() != name {
                return Err(ViewError::new(
                    RefusalCode::NotFound,
                    "target is outside the point-proven external owner",
                ));
            }
            checkpoint()?;
            return binding
                .physical_path(&canonical)
                .map_err(|message| ViewError::detailed(RefusalDetail::SourceUnreadable, message));
        }
        let was_cached = self
            .external_artifacts
            .lock()
            .map_err(|_| {
                ViewError::detailed(
                    RefusalDetail::CachePoisoned,
                    "external inventory cache is poisoned",
                )
            })?
            .is_some();
        let mut inventory = self.external_inventory_with_checkpoint(checkpoint)?;
        if was_cached && inventory.get(name).is_none() {
            // Positive bindings do not prove the absence of a later descriptor.
            // Refresh on a miss before deciding absent versus unreadable.
            *self.external_artifacts.lock().map_err(|_| {
                ViewError::detailed(
                    RefusalDetail::CachePoisoned,
                    "external inventory cache is poisoned",
                )
            })? = None;
            inventory = self.external_inventory_with_checkpoint(checkpoint)?;
        }
        let binding = inventory.get(name).ok_or_else(|| {
            ViewError::new(
                RefusalCode::NotFound,
                format!("external owner `{}` is not registered", target.as_str()),
            )
        })?;
        binding
            .physical_path(&canonical)
            .map_err(|message| ViewError::detailed(RefusalDetail::SourceUnreadable, message))
    }

    pub(crate) fn external_metadata_payload(
        &self,
        target: &MetadataAddress,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<Option<Value>, ViewError> {
        if !self.is_external_source_set() {
            return Ok(None);
        }
        let parts = target.as_str().split('.').collect::<Vec<_>>();
        let [expected_kind, expected_name] = parts.as_slice() else {
            return Err(ViewError::new(
                RefusalCode::ProviderUnavailable,
                "external typed metadata target must name its root owner",
            ));
        };
        let descriptor = self.metadata_descriptor_with_checkpoint(target, checkpoint)?;
        let relative = self.metadata_descriptor_relative(target)?;
        let evidence =
            prove_already_read_source_set_owner(&relative, &descriptor, self.source_set_kind)
                .map_err(|error| {
                    ViewError::detailed(RefusalDetail::SourceUnreadable, error.message)
                })?;
        if evidence.artifact_kind() != *expected_kind
            || evidence.artifact_name() != Some(*expected_name)
        {
            return Err(ViewError::detailed(
                RefusalDetail::SourceUnreadable,
                format!(
                    "external descriptor identity does not match `{}`",
                    target.as_str()
                ),
            ));
        }
        let mut payload = identity_metadata_payload_from_evidence(target, &evidence)?;
        project_inline_members(&descriptor, target, checkpoint, &mut payload)?;
        Ok(Some(payload))
    }
}

fn can_reach_collection(root: &SourceDirectory, payload: &OsStr, collection: &str) -> bool {
    let directory = match root.retain_immediate_child_nofollow(payload) {
        Ok(SourceEntry::Directory(directory)) => directory,
        Err(error) => return error.kind() == ErrorKind::NotFound,
        Ok(_) => return false,
    };
    match directory.retain_immediate_child_nofollow(OsStr::new(collection)) {
        Ok(SourceEntry::Directory(_)) => true,
        Err(error) => error.kind() == ErrorKind::NotFound,
        Ok(_) => false,
    }
}

fn project_inline_members(
    descriptor: &[u8],
    target: &MetadataAddress,
    checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    payload: &mut Value,
) -> Result<(), ViewError> {
    let mut stopped = None;
    let read = crate::infrastructure::family_codecs::metadata_read_codec().external_inline_members(
        descriptor,
        target,
        &mut || {
            checkpoint().map_err(|error| {
                stopped = Some(error);
                ReadStopped
            })
        },
    );
    let invalid = |message| {
        ViewError::detailed(
            RefusalDetail::SourceUnreadable,
            format!("invalid inline metadata in external descriptor {target}: {message}"),
        )
    };
    let facts = match (read, stopped) {
        (Ok(facts), None) => facts,
        (_, Some(error)) => return Err(error),
        (Err(ExternalInlineReadError::InvalidDescriptor(message)), None) => {
            return Err(invalid(message))
        }
        (Err(ExternalInlineReadError::Stopped), None) => {
            return Err(ViewError::new(
                RefusalCode::InvalidResult,
                "external inline metadata read stopped without a checkpoint refusal",
            ));
        }
    };
    payload["collections"]["attributes"] =
        serde_json::to_value(facts.attributes).map_err(|error| invalid(error.to_string()))?;
    payload["collections"]["tabularSections"] =
        serde_json::to_value(facts.tabular_sections).map_err(|error| invalid(error.to_string()))?;
    if !facts.unreadable.is_empty() {
        payload["unreadable"] = json!(facts
            .unreadable
            .into_iter()
            .map(|finding| { json!({"field": finding.field, "message": finding.message}) })
            .collect::<Vec<_>>());
    }
    checkpoint()
}
