//! Explicit form settings observed in the source. No effective layout is inferred.
use serde::Serialize;

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormCommandComposition {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<String>,
    #[serde(skip)]
    pub local_commands: Vec<String>,
    pub command_interface: Option<FormCommandCollection<FormCommandPanel>>,
    pub command_set: Option<FormCommandCollection<FormCommandRow<FormExcludedCommand>>>,
    pub mobile_device_command_bar_content:
        Option<FormCommandCollection<FormCommandRow<FormMobileCommand>>>,
}

impl FormCommandComposition {
    pub fn is_empty(&self) -> bool {
        self.limits.is_empty()
            && self.command_interface.is_none()
            && self.command_set.is_none()
            && self.mobile_device_command_bar_content.is_none()
    }
}

#[derive(Debug, Serialize)]
pub struct FormCommandCollection<T> {
    pub items: Vec<T>,
    pub limits: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct FormCommandPanel {
    pub name: FormCommandPanelName,
    #[serde(flatten)]
    pub content: FormCommandCollection<FormCommandRow<FormCommandOverride>>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub enum FormCommandPanelName {
    CommandBar,
    NavigationPanel,
}

#[derive(Debug, Serialize)]
pub struct FormCommandRow<T> {
    /// One-based element position in the XML container, before filtering.
    pub ordinal: usize,
    pub facts: T,
    pub limits: Vec<String>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormCommandOverride {
    pub command: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<FormCommandOverrideKind>,
    pub index: Option<i32>,
    pub command_group: Option<String>,
    pub attribute: Option<String>,
    pub default_visible: Option<bool>,
    pub visible: Option<FormCommandVisibility>,
}

#[derive(Debug, Serialize)]
pub enum FormCommandOverrideKind {
    Auto,
    Added,
}

#[derive(Debug, Serialize)]
pub struct FormCommandVisibility {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub common: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<FormCommandRoleVisibility>,
}

#[derive(Debug, Serialize)]
pub struct FormCommandRoleVisibility {
    pub role: String,
    pub value: bool,
}

#[derive(Debug, Serialize)]
pub struct FormExcludedCommand {
    pub command: Option<String>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormMobileCommand {
    pub presentation: Option<String>,
    pub check_state: Option<i32>,
    pub value: Option<FormMobileCommandValue>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "camelCase")]
pub enum FormMobileCommandValue {
    String(String),
}
