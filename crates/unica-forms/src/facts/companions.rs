//! Read-only facts about explicitly configured form companions.
use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize)]
pub struct FormCompanions {
    pub items: Vec<FormCompanion>,
    pub limits: Vec<String>,
}

impl FormCompanions {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.limits.is_empty()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FormCompanion {
    pub name: String,
    pub tag: FormCompanionKind,
    pub props: FormCompanionProperties,
    pub children: FormCompanions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FormCompanionKind {
    ContextMenu,
    Button,
    ButtonGroup,
    SearchStringAddition,
    SearchControlAddition,
    ViewStatusAddition,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct FormCompanionProperties {
    #[serde(rename = "Type", skip_serializing_if = "Option::is_none")]
    pub button_type: Option<FormContextButtonType>,
    #[serde(rename = "CommandName", skip_serializing_if = "Option::is_none")]
    pub command_name: Option<String>,
    #[serde(
        rename = "EnableContentChange",
        skip_serializing_if = "Option::is_none"
    )]
    pub enable_content_change: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    #[serde(rename = "AdditionSource", skip_serializing_if = "Option::is_none")]
    pub addition_source: Option<FormAdditionSource>,
    #[serde(rename = "HorizontalLocation", skip_serializing_if = "Option::is_none")]
    pub horizontal_location: Option<FormAdditionLocation>,
    pub limits: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub enum FormContextButtonType {
    CommandBarButton,
    CommandBarHyperlink,
}

#[derive(Debug, Clone, Serialize)]
pub struct FormAdditionSource {
    #[serde(rename = "Item")]
    pub item: String,
    #[serde(rename = "Type")]
    pub kind: FormAdditionSourceKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FormAdditionSourceKind {
    SearchStringRepresentation,
    SearchControl,
    ViewStatusRepresentation,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub enum FormAdditionLocation {
    Auto,
    Left,
    Center,
    Right,
}
