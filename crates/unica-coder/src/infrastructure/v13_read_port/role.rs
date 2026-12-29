use super::{ProviderReadAuthority, ViewError};
use serde_json::{json, Value};
use unica_address::source_target::MetadataAddress;
use unica_refusal::{RefusalCode, RefusalDetail};
use unica_roles_designer::descriptor::own_role_without_rights_format;
use unica_roles_designer::info::{parse_role_info_xml, role_info_without_rights};
use unica_source_contract::portable_path::PortablePathExt;

impl ProviderReadAuthority {
    pub(crate) fn role_payload(
        &self,
        target: &MetadataAddress,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<Value, ViewError> {
        let relative = self.attached_resource_relative(target, "Rights.xml")?;
        let rights =
            self.read_optional_relative_with_checkpoint(&relative, &mut || checkpoint())?;
        let raw_descriptor =
            self.metadata_descriptor_with_checkpoint(target, &mut || checkpoint())?;
        let descriptor = std::str::from_utf8(&raw_descriptor).map_err(|_| {
            ViewError::detailed(
                RefusalDetail::SourceUnreadable,
                "role descriptor is not UTF-8",
            )
        })?;
        let name = target.as_str().rsplit('.').next().unwrap_or("Role");
        if rights.is_none() {
            let version =
                own_role_without_rights_format(self.source_set_kind(), &raw_descriptor, name)
                    .ok_or_else(|| {
                        ViewError::detailed(
                            RefusalDetail::SourceUnreadable,
                            format!("relative source `{}` is absent", relative.portable()),
                        )
                    })?;
            if self
                .configuration_root_version_literal(checkpoint)?
                .as_deref()
                != Some(version)
            {
                return Err(ViewError::new(
                    RefusalCode::InvalidSource,
                    "the role and its configuration use different Platform XML formats",
                ));
            }
        }
        let support = self.object_support(target, &mut || checkpoint())?;
        let data = match &rights {
            Some(bytes) => {
                let rights = std::str::from_utf8(bytes).map_err(|_| {
                    ViewError::detailed(RefusalDetail::SourceUnreadable, "Rights.xml is not UTF-8")
                })?;
                parse_role_info_xml(rights, Some(descriptor), name, support)
                    .map_err(|error| ViewError::detailed(RefusalDetail::SourceUnreadable, error))?
            }
            None => role_info_without_rights(descriptor, name, support),
        };
        let mut payload = serde_json::to_value(data)
            .map_err(|error| ViewError::new(RefusalCode::ProviderUnavailable, error.to_string()))?;
        if rights.is_none() {
            payload["rightsAbsent"] = json!(true);
        }
        match crate::infrastructure::family_codecs::metadata_read_codec()
            .descriptor_comment(descriptor.as_bytes(), "Role")
        {
            Ok(Some(comment)) => payload["comment"] = json!(comment),
            Ok(None) => {}
            Err(message) => payload["commentError"] = json!(message),
        }
        match crate::infrastructure::family_codecs::metadata_read_codec()
            .descriptor_localized_property(descriptor, "Role", "Synonym")
        {
            Ok(value) => payload["synonym"] = json!(value),
            Err(message) => {
                payload["synonym"] = Value::Null;
                payload["synonymError"] = json!(message);
            }
        }
        Ok(payload)
    }
}
