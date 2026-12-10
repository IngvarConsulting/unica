use super::{ProviderReadAuthority, ViewError};
use serde_json::{json, Value};
use unica_address::source_target::MetadataAddress;
use unica_code_intelligence::completion::{XdtoProperty, XdtoType, XdtoTypeKey};
use unica_refusal::{RefusalCode, RefusalDetail};
use unica_xdto_designer::descriptor::descriptor_identity;
use unica_xdto_designer::info::{parse_xdto_info_bytes, parse_xdto_model_at, XdtoInfoError};
use unica_xdto_designer::model::TypeKind;

impl ProviderReadAuthority {
    /// Read the fields of one named object type from an admitted XDTO package.
    pub fn xdto_completion_type(
        &self,
        target: &MetadataAddress,
        namespace: Option<&str>,
        local: &str,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<Option<XdtoType>, ViewError> {
        checkpoint()?;
        let unreadable = |message| ViewError::detailed(RefusalDetail::SourceUnreadable, message);
        let descriptor = self.metadata_descriptor_with_checkpoint(target, checkpoint)?;
        let identity = descriptor_identity(&descriptor).map_err(unreadable)?;
        if namespace.is_some_and(|namespace| namespace != identity.namespace)
            || self.inherited_resource(target, "Package.bin")?.is_some()
        {
            return Ok(None);
        }
        let bytes = self.read_relative_with_checkpoint(
            &self.attached_resource_relative(target, "Package.bin")?,
            checkpoint,
        )?;
        let model =
            parse_xdto_model_at(&bytes, &descriptor, target.as_str()).map_err(unreadable)?;
        checkpoint()?;
        let mut matching = model
            .types
            .into_iter()
            .filter(|ty| ty.name.as_ref().is_some_and(|name| name.value == local));
        let Some(ty) = matching.next() else {
            return Ok(None);
        };
        if ty.kind != TypeKind::Object || matching.next().is_some() {
            return Ok(None);
        }
        let properties = ty
            .properties
            .into_iter()
            .filter_map(|property| {
                let name = property.name?.value;
                let mut chars = name.chars();
                if !chars.next().is_some_and(|c| c == '_' || c.is_alphabetic())
                    || !chars.all(|c| c == '_' || c.is_alphanumeric())
                {
                    return None;
                }
                let single_value = property
                    .upper_bound
                    .as_ref()
                    .is_none_or(|bound| bound.value.trim().parse::<u64>() == Ok(1));
                let type_key = property
                    .type_ref
                    .filter(|_| single_value)
                    .and_then(|reference| {
                        let namespace = reference.namespace?;
                        reference.lexical_valid.then_some(XdtoTypeKey {
                            namespace,
                            local: reference.local,
                        })
                    });
                Some(XdtoProperty { name, type_key })
            })
            .collect();
        Ok(Some(XdtoType {
            key: XdtoTypeKey {
                namespace: identity.namespace,
                local: local.to_owned(),
            },
            properties,
        }))
    }

    pub(crate) fn xdto_check_outcome(
        &self,
        target: &MetadataAddress,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<crate::application::v13::check::NativeCheckOutcome, ViewError> {
        checkpoint()?;
        let descriptor = self.metadata_descriptor(target)?;
        let package = self.read_relative_with_checkpoint(
            &self.attached_resource_relative(target, "Package.bin")?,
            checkpoint,
        )?;
        let data = parse_xdto_info_bytes(&package, &descriptor, self.source_set(), target, None)
            .map_err(|error| {
                ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
            })?;
        checkpoint()?;
        Ok(crate::infrastructure::native_operations::xdto::xdto_check_outcome(data))
    }

    pub(crate) fn xdto_payload(
        &self,
        target: &MetadataAddress,
        type_name: Option<&str>,
    ) -> Result<Value, ViewError> {
        let descriptor = self.metadata_descriptor(target)?;
        let package =
            self.read_relative_whole(&self.attached_resource_relative(target, "Package.bin")?)?;
        let data =
            parse_xdto_info_bytes(&package, &descriptor, self.source_set(), target, type_name)
                .map_err(|error| {
                    let message = error.to_string();
                    match error {
                        XdtoInfoError::TypeNotFound(_) => {
                            ViewError::new(RefusalCode::NotFound, message)
                        }
                        XdtoInfoError::Source(_) => {
                            ViewError::detailed(RefusalDetail::SourceUnreadable, message)
                        }
                    }
                })?;
        let mut payload = serde_json::to_value(data)
            .map_err(|error| ViewError::new(RefusalCode::ProviderUnavailable, error.to_string()))?;
        if type_name.is_none() {
            match std::str::from_utf8(&descriptor)
                .map_err(|error| error.to_string())
                .and_then(|descriptor| {
                    crate::infrastructure::family_codecs::metadata_read_codec()
                        .descriptor_localized_property(descriptor, "XDTOPackage", "Synonym")
                }) {
                Ok(Some(synonym)) => payload["Synonym"] = json!(synonym),
                Ok(None) => {}
                Err(message) => payload["synonymError"] = json!(message),
            }
            match crate::infrastructure::family_codecs::metadata_read_codec()
                .descriptor_comment(&descriptor, "XDTOPackage")
            {
                Ok(Some(comment)) => payload["Comment"] = json!(comment),
                Ok(None) => {}
                Err(message) => payload["commentError"] = json!(message),
            }
        }
        Ok(payload)
    }
}
