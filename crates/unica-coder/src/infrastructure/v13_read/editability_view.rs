//! Действующая возможность правки узла `view` по поддержке (#2877).

use super::*;
use crate::infrastructure::native_operations::apply_families::removes_support_node;
use crate::infrastructure::v13_read_port::{attach_editability, own_rule, shows_editability};
use unica_source_contract::proposal::SupportPolicyMode;

impl<'a> LogicalViewReadAuthority<'a> {
    /// Why the recorded Designer export format of the set prevents writing.
    pub fn configuration_write_format_refusal(&self) -> Result<Option<String>, ViewError> {
        let relative = std::path::Path::new("Configuration.xml");
        let root = self.read.retained_root();
        let stamp = || {
            root.relative_file_stamp(relative).map_err(|error| {
                ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
            })
        };
        self.read_checkpoint()?;
        let before = stamp()?;
        let version = self
            .read
            .configuration_root_version_literal(&|| self.read_checkpoint())?;
        if stamp()? != before {
            return Err(ViewError::new(
                RefusalCode::ConcurrentChange,
                "Configuration.xml changed while its export format was read",
            ));
        }
        Ok(
            unica_source_designer::format_profile::writable_profile_refusal(
                relative.display(),
                version.as_deref(),
            )
            .map(|refusal| refusal.message),
        )
    }

    /// Publishes the node's own support facts or explains an inherited lock and
    /// marks the `can` entries that `apply`
    /// would refuse without a support change. A node outside an object of a
    /// configuration or extension set is left as it is.
    pub fn attach_editability(
        &self,
        at: &QualifiedAddress,
        data: &mut Value,
        policy: impl FnOnce() -> SupportPolicyMode,
    ) -> Result<(), ViewError> {
        if !shows_editability(at, self.read.source_set_kind()) {
            return Ok(());
        }
        let policy = policy();
        self.read_checkpoint()?;
        let (editability, owner_rule) = self.read.node_editability(at, policy)?;
        let removes = data
            .get("can")
            .and_then(Value::as_array)
            .is_some_and(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| entry.get("op").and_then(Value::as_str))
                    .any(|op| removes_support_node(op, at))
            });
        let removal_blocked = if removes {
            self.read.removal_blocked_reason(at, &editability)?
        } else {
            None
        };
        let rule = own_rule(data, at, owner_rule);
        attach_editability(data, at, &editability, rule, removal_blocked);
        Ok(())
    }
}
