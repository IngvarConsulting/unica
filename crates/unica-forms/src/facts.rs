//! Existing form read/edit/compile facts, independent of XML or filesystem implementations.
use crate::events::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::Range;
use unica_address::address::NodeKind;
use unica_execution_contract::mutation::MutationData;
use unica_metadata::support_state::ObjectSupportData as DomainObjectSupportData;
pub mod command_composition;

/// Typed answer of `unica.form.info` (ADR-0023). The report sliced a form into
/// numbered lines and hid deep pages behind `-Expand`; the data carries the
/// whole form at once, so a caller never has to ask for the rest.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormInfoData {
    pub name: String,
    /// The form title when it declares one; `null` otherwise.
    pub title: Option<String>,
    #[serde(flatten)]
    pub localized: FormLocalizedProperties,
    /// The metadata object the form belongs to; `null` for a standalone form.
    pub object_context: Option<String>,
    pub is_extension: bool,
    /// `BaseForm` version for an extension form; `null` when the form declares
    /// no base form, empty string when it declares one without a version.
    pub base_form_version: Option<String>,
    pub support: DomainObjectSupportData,
    /// Canonical form-only evidence; legacy form.info retains its JSON shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub support_details: Option<FormSupportDetails>,
    pub properties: Vec<FormInfoProperty>,
    #[serde(skip)]
    pub known_empty_branches: Option<Vec<NodeKind>>,
    /// Observations for canonical view; the legacy form.info payload keeps its shape.
    #[serde(skip)]
    pub runtime_properties: FormRuntimeProperties,
    pub events: Vec<FormInfoEvent>,
    /// Items of the form's own command bar; empty when it has none or when
    /// `CommandBarLocation` is `None`.
    pub auto_command_bar: Vec<String>,
    /// Where that command bar sits: `Auto`, `Top`, `Bottom` or `None`.
    pub command_bar_location: String,
    pub elements: Vec<FormInfoElement>,
    pub attributes: Vec<FormInfoAttribute>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attribute_limits: Vec<String>,
    pub parameters: Vec<FormInfoParameter>,
    pub commands: Vec<FormInfoCommand>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditional_appearance: Option<FormInfoConditionalAppearance>,
    /// Explicit root command settings used by the canonical form view.
    #[serde(skip)]
    pub command_composition: command_composition::FormCommandComposition,
    /// Observations withheld at the form root.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<String>,
    /// Parsed semantic context retained for the hidden V13 event projector.
    /// V12 `form.info` keeps its established public JSON shape.
    #[serde(skip)]
    pub event_context: FormEventContext,
}

impl FormInfoData {
    /// Unique table binding to a form attribute or its direct tabular section.
    pub fn bound_table_attribute(&self, table: &str) -> Option<(&FormInfoAttribute, Option<&str>)> {
        let table = table.to_lowercase();
        let mut found = None;
        let mut pending: Vec<_> = self.elements.iter().collect();
        while let Some(item) = pending.pop() {
            if item.name.to_lowercase() == table && found.replace(item).is_some() {
                return None;
            }
            pending.extend(&item.children);
        }
        let item = found?;
        if item.event_kind != Some(FormElementKind::Table) {
            return None;
        }
        let mut path = item.data_path.as_deref()?.split('.');
        let name = path.next()?.to_lowercase();
        let section = path.next();
        if path.next().is_some()
            || section.is_some_and(|s| !unica_metadata::identifier::is_1c_identifier(s))
        {
            return None;
        }
        let mut attributes = self
            .attributes
            .iter()
            .filter(|a| a.name.to_lowercase() == name);
        let attribute = attributes.next()?;
        attributes.next().is_none().then_some((attribute, section))
    }
}

/// `Attributes/ConditionalAppearance` of a managed form: rules in XML order
/// with bounded typed facts and the limits that withheld the rest.
#[derive(Debug, Serialize)]
pub struct FormInfoConditionalAppearance {
    pub rules: Vec<FormInfoConditionalAppearanceRule>,
    pub limits: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct FormInfoConditionalAppearanceRule {
    pub name: String,
    #[serde(rename = "use", skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presentation: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub appearance: Option<serde_json::Value>,
    pub limits: Vec<String>,
}

/// Own UUID rule is independent of configuration and owner restrictions.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormSupportDetails {
    pub support_rule: Option<unica_metadata::support_state::ObjectSupportState>,
    pub support_rule_reason: Option<FormSupportRuleReason>,
    /// Own rule, owner and configuration together: a deny by any of them is
    /// `false`; this does not imply operation availability. The owner's own
    /// state is read from the owner itself.
    pub direct_edit_safe: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FormSupportRuleReason {
    MarkerAbsent,
    RuleAbsent,
    ConfigurationRemoved,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormInfoProperty {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Default, Serialize)]
pub struct FormRuntimeProperties {
    pub values: BTreeMap<&'static str, FormRuntimePropertyValue>,
    pub limits: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum FormRuntimePropertyValue {
    Boolean(bool),
    Choice(&'static str),
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormInfoEvent {
    pub name: String,
    pub handler: String,
    /// The `callType` attribute; `null` when the event declares none.
    pub call_type: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormInfoElement {
    pub tag: String,
    /// Closed platform element kind retained for internal event projection.
    /// The V12 serialized `tag` remains the human-readable tree marker.
    #[serde(skip)]
    pub event_kind: Option<FormElementKind>,
    pub name: String,
    /// The data path or command the element is bound to; `null` when unbound.
    pub binding: Option<FormInfoBinding>,
    /// Direct XML facts may coexist on a common-command button. The legacy
    /// `binding` above keeps its precedence for existing event consumers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_name: Option<String>,
    /// Damage to one binding does not hide the other or the element itself.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub binding_limits: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_kind: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub observed_properties: BTreeMap<String, crate::item_properties::ItemPropertyValue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub property_limits: Vec<String>,
    /// The element title when it differs from its name; `null` otherwise.
    pub title: Option<String>,
    #[serde(flatten)]
    pub localized: FormLocalizedProperties,
    pub visible: bool,
    pub enabled: bool,
    pub read_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vertical_stretch: Option<bool>,
    pub events: Vec<FormInfoEvent>,
    pub children: Vec<FormInfoElement>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormInfoBinding {
    /// `dataPath`, `standardCommand`, `command` or `other`.
    pub kind: String,
    pub target: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormInfoAttribute {
    #[serde(flatten)]
    pub localized: FormLocalizedProperties,
    pub name: String,
    #[serde(rename = "type")]
    pub type_name: Option<String>,
    /// Type identities resolved against the XML namespace bindings for completion.
    #[serde(skip)]
    pub completion_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_main: Option<bool>,
    /// `MainTable` of a dynamic list; `null` for every other type.
    pub main_table: Option<String>,
    /// Observed settings, present only for DynamicList attributes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dynamic_list: Option<FormInfoDynamicList>,
    #[serde(skip)]
    pub known_empty_columns: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub columns_issue: Option<crate::FormColumnsIssue>,
    /// Columns of a value table or tree; empty for every other type.
    pub columns: Vec<FormInfoColumn>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub additional_columns: Vec<FormInfoAdditionalColumns>,
    #[serde(flatten)]
    pub data_properties: FormInfoDataProperties,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_data: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_always: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_list: Option<FormInfoValueList>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormInfoDataProperties {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_check: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub functional_options: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub property_limits: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormInfoValueList {
    /// An observed empty type description has no restriction.
    pub value_type: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormInfoAdditionalColumns {
    #[serde(skip)]
    pub known_empty_columns: bool,
    pub name: String,
    pub table: String,
    pub columns: Vec<FormInfoColumn>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub property_limits: Vec<String>,
}

/// Full values of multilingual fields and property-specific read failures.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormLocalizedProperties {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub localized_properties: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub localized_limits: Vec<String>,
}

/// Design-time observations, with no inferred runtime defaults.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormInfoDynamicList {
    pub main_table: Option<String>,
    pub manual_query: Option<bool>,
    /// XML-decoded direct text, including whitespace and line breaks.
    pub query_text: Option<String>,
    pub dynamic_data_read: Option<bool>,
    pub key_type: Option<String>,
    /// Repeated KeyField values in source order, including repeats.
    pub key_fields: Option<Vec<String>>,
    /// Whether MainTable permits use of KeyFields, not the effective runtime key.
    pub key_fields_applicable: Option<bool>,
    /// Filter slots whose right operand is assigned by form code at runtime.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<Vec<DynamicListFilter>>,
    pub limits: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DynamicListFilter {
    pub field: String,
    pub value: DynamicListFilterValue,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum DynamicListFilterValue {
    Runtime {},
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormInfoColumn {
    #[serde(flatten)]
    pub localized: FormLocalizedProperties,
    pub name: String,
    /// Strictly decoded type of the containing form attribute.
    pub parent_type: Option<String>,
    #[serde(rename = "type")]
    pub type_name: Option<String>,
    #[serde(skip)]
    pub completion_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(flatten)]
    pub data_properties: FormInfoDataProperties,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormInfoParameter {
    pub name: String,
    #[serde(rename = "type")]
    pub type_name: Option<String>,
    pub is_key: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormInfoCommand {
    pub name: String,
    pub actions: Vec<FormInfoEvent>,
    /// The command title in its first language; `null` when it has none.
    pub title: Option<String>,
    #[serde(flatten)]
    pub localized: FormLocalizedProperties,
    /// The tooltip in its first language; `null` when the command has none.
    pub tooltip: Option<String>,
    /// The keyboard shortcut; `null` when the command declares none.
    pub shortcut: Option<String>,
    /// The picture reference (`StdPicture.X`, `CommonPicture.X`); `null`
    /// when the command has no picture.
    pub picture: Option<String>,
    /// The command's DefaultRepresentation; `null` when it keeps the default.
    pub representation: Option<String>,
    pub current_row_use: Option<String>,
    pub modifies_saved_data: Option<bool>,
    pub associated_table_element_id: Option<String>,
    pub functional_options: Option<Vec<String>>,
    /// An explicitly stored flag, independent of the picture reference.
    pub picture_load_transparent: Option<bool>,
    /// Damage to one command property does not discard the other facts.
    pub property_limits: Vec<String>,
}

/// Minimal, provider-neutral form evidence consumed by the hidden event
/// projector. It deliberately excludes support state, report properties and
/// every other V12 `form.info` concern.
#[derive(Debug, Clone)]
pub struct FormEventEvidence {
    pub context: FormEventContext,
    pub events: Vec<FormInfoEvent>,
    pub elements: Vec<FormInfoElement>,
    pub commands: Vec<FormInfoCommand>,
}

/// Typed answer of `unica.form.add` (ADR-0023): the form that was scaffolded,
/// where it was registered, and whether it became the object's default.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormAddData {
    pub object_kind: String,
    pub object_name: String,
    pub form: String,
    /// The object descriptor the form was registered in.
    pub registered_in: String,
    /// The default-form property this form was assigned to; `null` when the
    /// call left the object's defaults alone.
    pub default_property: Option<String>,
    pub mutation: MutationData,
}

pub struct FormCompileObjectField {
    pub name: String,
    pub type_name: String,
}

pub struct FormCompileObjectTabularSection {
    pub name: String,
    pub synonym: String,
    pub columns: Vec<FormCompileObjectField>,
}

pub struct FormCompileObjectMeta {
    pub object_type: String,
    pub name: String,
    pub synonym: String,
    pub attributes: Vec<FormCompileObjectField>,
    pub tabular_sections: Vec<FormCompileObjectTabularSection>,
    pub code_length: i64,
    pub hierarchical: bool,
    pub hierarchy_type: String,
    pub owners: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormEditData {
    pub changed: bool,
    pub removed: Vec<FormEditRemovedElement>,
    /// Elements added to the form layout.
    pub added_elements: Vec<FormEditAddedElement>,
    /// Attributes added to the form.
    pub added_attributes: Vec<FormEditAddedAttribute>,
    /// Commands added to the form.
    pub added_commands: Vec<FormEditAddedCommand>,
    /// Event handlers wired up, on the form itself or on an element.
    pub added_events: Vec<FormEditAddedEvent>,
    pub validation: FormEditValidation,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormEditAddedElement {
    pub kind: String,
    pub name: String,
    /// The data path the element is bound to; `null` when it binds nothing.
    pub path: Option<String>,
    /// How a table renders its rows; `null` for anything but a table, or when
    /// the definition leaves it at the platform default.
    pub representation: Option<String>,
    /// Whether a table auto-inserts a new row; `null` when unset.
    pub auto_insert_new_row: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormEditAddedAttribute {
    pub name: String,
    #[serde(rename = "type")]
    pub type_name: String,
    pub id: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormEditAddedCommand {
    pub name: String,
    /// The command's action handler; `null` when it has none.
    pub action: Option<String>,
    pub id: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormEditAddedEvent {
    /// The element the handler belongs to; `null` for a form-level event.
    pub element: Option<String>,
    pub name: String,
    pub handler: String,
    /// The `[client]`/`[server]` call type, when the definition sets one.
    pub call_type: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct FormEditRemovedElement {
    pub name: String,
    pub kind: String,
    pub reason: FormEditRemovalReason,
}

/// What one applied form definition added, for the caller's report.
pub struct FormEditApplied {
    pub added_elements: Vec<FormEditAddedElement>,
    pub added_attrs: Vec<FormEditAddedAttribute>,
    pub added_cmds: Vec<FormEditAddedCommand>,
    pub added_form_events: Vec<FormEditAddedEvent>,
    pub added_element_events: Vec<FormEditAddedEvent>,
    pub planned_removals: Vec<FormEditPlannedRemoval>,
    pub companion_count: usize,
    pub form_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormEditContainedNode {
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormEditPlannedRemoval {
    pub name: String,
    pub kind: String,
    pub contained: Vec<FormEditContainedNode>,
    pub range: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormEditPlannedEvent {
    pub owner: FormEditEventOwner,
    pub name: String,
    pub handler: String,
    pub call_type: Option<String>,
}

#[derive(Debug)]
pub struct FormCompileStats {
    pub element_ids: usize,
    pub attributes: usize,
    pub commands: usize,
    pub parameters: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FormTypeEntry {
    pub kind: FormTypeNodeKind,
    pub wire_name: String,
    pub local_namespace: Option<(&'static str, &'static str)>,
    pub qualifier: Option<FormTypeQualifier>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormEditMode {
    Apply,
    Preview,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FormEditRemovalReason {
    Requested,
    Contained,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FormEditValidation {
    Passed,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FormEditEventOwner {
    Form,
    Element(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Utf8Bom {
    Present,
    Absent,
}

pub enum FormEditInsertTarget {
    ExistingChildItems {
        range: std::ops::Range<usize>,
        child_indent: String,
    },
    ElementNeedsChildItems {
        range: std::ops::Range<usize>,
        tag: String,
        element_indent: String,
        child_items_indent: String,
        child_indent: String,
    },
    AfterElement {
        pos: usize,
        child_indent: String,
    },
    /// A form that has no root `ChildItems` yet. An empty form legitimately
    /// has none — the platform writes the section only once it holds
    /// something — so the editor creates it rather than refusing the form
    /// another writer produced (#341).
    RootNeedsChildItems {
        pos: usize,
        section_indent: String,
        child_indent: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum FormTypeNodeKind {
    Type,
    TypeSet,
    TypeId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FormTypeQualifier {
    Number {
        digits: u32,
        fraction: u32,
        nonnegative: bool,
    },
    String {
        length: u32,
        fixed: bool,
    },
    Date(&'static str),
}

impl FormEventEvidence {
    pub fn from_info(data: &FormInfoData) -> Self {
        Self {
            context: data.event_context.clone(),
            events: data.events.clone(),
            elements: data.elements.clone(),
            commands: data.commands.clone(),
        }
    }
}

impl FormEditMode {
    pub const fn is_preview(self) -> bool {
        matches!(self, Self::Preview)
    }
}

impl FormEditApplied {
    /// Names of the elements the definition removed, requested and contained.
    pub fn removed_element_names(&self) -> Vec<String> {
        self.planned_removals
            .iter()
            .flat_map(|removal| {
                std::iter::once(removal.name.clone())
                    .chain(removal.contained.iter().map(|node| node.name.clone()))
            })
            .collect()
    }
}

impl FormEditPlannedEvent {
    pub fn summary(&self) -> String {
        let call_type = self
            .call_type
            .as_deref()
            .map(|value| format!("[{value}]"))
            .unwrap_or_default();
        match &self.owner {
            FormEditEventOwner::Form => {
                format!("  + {}{call_type} -> {}", self.name, self.handler)
            }
            FormEditEventOwner::Element(element) => {
                format!("  + {element}.{}{call_type} -> {}", self.name, self.handler)
            }
        }
    }
}

impl FormEditInsertTarget {
    pub fn child_indent(&self) -> &str {
        match self {
            Self::ExistingChildItems { child_indent, .. }
            | Self::ElementNeedsChildItems { child_indent, .. }
            | Self::AfterElement { child_indent, .. }
            | Self::RootNeedsChildItems { child_indent, .. } => child_indent,
        }
    }
}

impl FormTypeNodeKind {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Type => "Type",
            Self::TypeSet => "TypeSet",
            Self::TypeId => "TypeId",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmbiguousFormItem;

/// Find a form member by its case-insensitive name, retaining its source path.
/// An ambiguous name is never resolved to the first match.
pub fn find_form_item<'a>(
    elements: &'a [FormInfoElement],
    name: &str,
) -> Result<Option<(&'a FormInfoElement, Vec<String>)>, AmbiguousFormItem> {
    fn find<'a>(
        elements: &'a [FormInfoElement],
        key: &str,
        path: &mut Vec<String>,
        found: &mut Option<(&'a FormInfoElement, Vec<String>)>,
    ) -> Result<(), AmbiguousFormItem> {
        for element in elements {
            path.push(element.name.clone());
            if element.name.to_lowercase() == key {
                if found.is_some() {
                    return Err(AmbiguousFormItem);
                }
                *found = Some((element, path.clone()));
            }
            find(&element.children, key, path, found)?;
            path.pop();
        }
        Ok(())
    }
    let mut found = None;
    find(elements, &name.to_lowercase(), &mut Vec::new(), &mut found)?;
    Ok(found)
}
