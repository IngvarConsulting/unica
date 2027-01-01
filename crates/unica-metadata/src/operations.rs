use super::{
    MetaDiagnostic, MetaDiagnosticCode, MetaEventSource, MetaPropertyChanges, MetadataKind,
    MetadataReference, MetadataType, MetadataTypeVariant, NumberSign,
};
use crate::MetadataElement;
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use std::collections::{BTreeMap, HashSet};
use unica_address::source_target::MetadataAddress;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetaCollection {
    Attributes,
    TabularSections,
    Dimensions,
    Resources,
    EnumValues,
    Columns,
    Forms,
    Templates,
    Commands,
    PredefinedItems,
}

impl MetaCollection {
    pub const ALL: &'static [Self] = &[
        Self::Attributes,
        Self::TabularSections,
        Self::Dimensions,
        Self::Resources,
        Self::EnumValues,
        Self::Columns,
        Self::Forms,
        Self::Templates,
        Self::Commands,
        Self::PredefinedItems,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Attributes => "attributes",
            Self::TabularSections => "tabularSections",
            Self::Dimensions => "dimensions",
            Self::Resources => "resources",
            Self::EnumValues => "enumValues",
            Self::Columns => "columns",
            Self::Forms => "forms",
            Self::Templates => "templates",
            Self::Commands => "commands",
            Self::PredefinedItems => "predefinedItems",
        }
    }

    pub fn parse(value: &str) -> Result<Self, MetaDiagnostic> {
        Self::ALL
            .iter()
            .copied()
            .find(|candidate| candidate.as_str() == value)
            .ok_or_else(|| {
                invalid_operation(
                    "collection",
                    format!("unsupported metadata collection `{value}`"),
                )
            })
    }

    pub const fn xml_element_name(self) -> &'static str {
        match self {
            Self::Attributes => "Attribute",
            Self::TabularSections => "TabularSection",
            Self::Dimensions => "Dimension",
            Self::Resources => "Resource",
            Self::EnumValues => "EnumValue",
            Self::Columns => "Column",
            Self::Forms => "Form",
            Self::Templates => "Template",
            Self::Commands => "Command",
            Self::PredefinedItems => "PredefinedItem",
        }
    }
}

/// Validates the provider-neutral metadata focus grammar and returns the
/// existing closed metadata collections that own it. The first version admits
/// one top-level element and the only nested editable shape the platform model
/// exposes today: an attribute of a tabular section.
pub fn diagnostic_metadata_focus_route(
    elements: &[MetadataElement],
) -> Option<Vec<MetaCollection>> {
    if elements
        .iter()
        .any(|element| element.name.trim().is_empty())
    {
        return None;
    }
    let collections = elements
        .iter()
        .map(|element| MetaCollection::parse(&element.collection).ok())
        .collect::<Option<Vec<_>>>()?;
    match collections.as_slice() {
        [] | [_] => Some(collections),
        [MetaCollection::TabularSections, MetaCollection::Attributes] => Some(collections),
        _ => None,
    }
}

/// Closed collection capability matrix for the 23 metadata kinds exposed by
/// the typed metadata surface. Platform XML validation and mutation both use
/// this registry so a child cannot be accepted by one boundary and rejected by
/// the other.
pub fn metadata_kind_collections(kind: super::MetadataKind) -> &'static [MetaCollection] {
    use super::MetadataKind;
    use MetaCollection::*;

    match kind {
        MetadataKind::Catalog
        | MetadataKind::Document
        | MetadataKind::ChartOfAccounts
        | MetadataKind::ChartOfCharacteristicTypes
        | MetadataKind::ChartOfCalculationTypes
        | MetadataKind::BusinessProcess
        | MetadataKind::Task
        | MetadataKind::ExchangePlan
        | MetadataKind::Report
        | MetadataKind::DataProcessor => {
            if matches!(
                kind,
                MetadataKind::Catalog
                    | MetadataKind::ChartOfAccounts
                    | MetadataKind::ChartOfCharacteristicTypes
                    | MetadataKind::ChartOfCalculationTypes
            ) {
                &[
                    Attributes,
                    TabularSections,
                    Forms,
                    Templates,
                    Commands,
                    PredefinedItems,
                ]
            } else {
                &[Attributes, TabularSections, Forms, Templates, Commands]
            }
        }
        MetadataKind::Enum => &[EnumValues, Forms, Templates, Commands],
        MetadataKind::Constant => &[Forms],
        MetadataKind::InformationRegister
        | MetadataKind::AccumulationRegister
        | MetadataKind::AccountingRegister
        | MetadataKind::CalculationRegister => &[
            Attributes, Dimensions, Resources, Forms, Templates, Commands,
        ],
        MetadataKind::DocumentJournal => &[Columns, Forms, Templates, Commands],
        MetadataKind::CommonModule
        | MetadataKind::ScheduledJob
        | MetadataKind::EventSubscription
        | MetadataKind::HTTPService
        | MetadataKind::WebService
        | MetadataKind::DefinedType
        | MetadataKind::CommandGroup => &[],
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaScope {
    pub tabular_section: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaPosition {
    pub before: Option<String>,
    pub after: Option<String>,
}

impl MetaPosition {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(before: Option<String>, after: Option<String>) -> Result<Self, MetaDiagnostic> {
        Self::new_at(before, after, "position")
    }

    pub fn new_at(
        before: Option<String>,
        after: Option<String>,
        field: &str,
    ) -> Result<Self, MetaDiagnostic> {
        if before.is_some() == after.is_some() {
            return Err(invalid_operation(
                field,
                "position requires exactly one of before or after",
            ));
        }
        if before.as_deref() == Some("") || after.as_deref() == Some("") {
            return Err(invalid_operation(
                field,
                "position anchor must not be empty",
            ));
        }
        Ok(Self { before, after })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaFillValue {
    String(String),
    Number(String),
    Boolean(bool),
    DateTime(String),
    Reference(MetadataReference),
    /// A platform design-time reference that carries an item designator after
    /// the metadata address — `Catalog.Валюты.EmptyRef` or a predefined item.
    /// Real platform dumps hold these, and re-emission must round-trip the
    /// exact value, so the designator is preserved verbatim.
    DesignTimeItemRef {
        reference: MetadataReference,
        item: String,
    },
}

/// Metadata kinds that expose a platform `Ref` generated type in the active
/// format profile. Type parsing, public schemas and XML emission consume this
/// registry so they cannot drift into different reference-type domains.
const METADATA_REFERENCE_TYPE_KINDS: &[MetadataKind] = &[
    MetadataKind::Catalog,
    MetadataKind::Document,
    MetadataKind::Enum,
    MetadataKind::ChartOfAccounts,
    MetadataKind::ChartOfCharacteristicTypes,
    MetadataKind::ChartOfCalculationTypes,
    MetadataKind::BusinessProcess,
    MetadataKind::Task,
    MetadataKind::ExchangePlan,
];

pub fn metadata_reference_type_kinds() -> &'static [MetadataKind] {
    METADATA_REFERENCE_TYPE_KINDS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaValueProfileContext {
    NewElement,
    Patch,
}

/// Validate the part of a typed element value profile that is knowable from a
/// request alone. A patch may supply only `type` or only `fillValue` because
/// the missing half comes from the existing post-image; when both halves are
/// present, they must already be compatible.
pub fn validate_metadata_element_value_profile(
    metadata_type: Option<&MetadataType>,
    fill_value: Option<&MetaFillValue>,
    context: MetaValueProfileContext,
) -> Result<(), MetaDiagnostic> {
    let Some(metadata_type) = metadata_type else {
        if fill_value.is_some() && context == MetaValueProfileContext::NewElement {
            return Err(invalid_operation(
                "fillValue",
                "fillValue requires an explicit metadata type",
            ));
        }
        return match fill_value {
            Some(MetaFillValue::Number(value)) if metadata_decimal_shape(value).is_none() => Err(
                invalid_fill_value("numeric fillValue is not lexically valid"),
            ),
            Some(MetaFillValue::DateTime(value)) if !metadata_xs_datetime_is_valid(value) => Err(
                invalid_fill_value("date-time fillValue is not lexically valid"),
            ),
            _ => Ok(()),
        };
    };

    for (index, variant) in metadata_type.variants.iter().enumerate() {
        match variant {
            MetadataTypeVariant::Reference { metadata_path } => {
                let kind = metadata_path
                    .segments()
                    .next()
                    .and_then(|value| MetadataKind::parse(value).ok());
                if !kind.is_some_and(|kind| metadata_reference_type_kinds().contains(&kind)) {
                    return Err(invalid_operation(
                        format!("type.variants[{index}].metadataPath"),
                        "metadata kind does not define a reference type",
                    ));
                }
            }
            MetadataTypeVariant::DefinedType { metadata_path }
                if metadata_path.segments().next() != Some(MetadataKind::DefinedType.as_str()) =>
            {
                return Err(invalid_operation(
                    format!("type.variants[{index}].metadataPath"),
                    "defined-type variant must target DefinedType",
                ));
            }
            _ => {}
        }
    }

    let Some(fill_value) = fill_value else {
        return Ok(());
    };
    let compatible = match fill_value {
        MetaFillValue::String(value) => metadata_type.variants.iter().any(|variant| {
            matches!(
                variant,
                MetadataTypeVariant::String { length, .. }
                    if *length == 0 || value.chars().count() <= *length as usize
            )
        }),
        MetaFillValue::Number(value) => metadata_type.variants.iter().any(|variant| {
            let MetadataTypeVariant::Number {
                digits,
                fraction,
                sign,
            } = variant
            else {
                return false;
            };
            metadata_decimal_shape(value).is_some_and(
                |(negative, integer_digits, fraction_digits)| {
                    (*sign == NumberSign::Any || !negative)
                        && integer_digits + fraction_digits <= *digits as usize
                        && fraction_digits <= *fraction as usize
                },
            )
        }),
        MetaFillValue::Boolean(_) => metadata_type
            .variants
            .iter()
            .any(|variant| matches!(variant, MetadataTypeVariant::Boolean)),
        MetaFillValue::DateTime(value) => {
            metadata_xs_datetime_is_valid(value)
                && metadata_type
                    .variants
                    .iter()
                    .any(|variant| matches!(variant, MetadataTypeVariant::Date { .. }))
        }
        MetaFillValue::Reference(reference)
        | MetaFillValue::DesignTimeItemRef { reference, .. } => {
            metadata_type.variants.iter().any(|variant| {
                matches!(
                    variant,
                    MetadataTypeVariant::Reference { metadata_path }
                        if metadata_path == &reference.metadata_path
                )
            })
        }
    };
    if compatible {
        Ok(())
    } else {
        Err(invalid_fill_value(
            "fillValue is not lexically valid and compatible with the metadata type",
        ))
    }
}

fn invalid_fill_value(message: impl Into<String>) -> MetaDiagnostic {
    invalid_operation("fillValue", message)
}

pub fn metadata_decimal_shape(value: &str) -> Option<(bool, usize, usize)> {
    let (negative, unsigned) = match value.as_bytes().first() {
        Some(b'-') => (true, &value[1..]),
        Some(b'+') => (false, &value[1..]),
        _ => (false, value),
    };
    let (integer, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if integer.is_empty()
        || !integer.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        || (unsigned.contains('.') && fraction.is_empty())
    {
        return None;
    }
    Some((
        negative,
        integer.trim_start_matches('0').len().max(1),
        fraction.len(),
    ))
}

pub const METADATA_XS_DATETIME_PATTERN: &str = r"^[0-9]+-(0[1-9]|1[0-2])-(0[1-9]|[12][0-9]|3[01])T([01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9]([.][0-9]+)?(Z|[+-]((0[0-9]|1[0-3]):[0-5][0-9]|14:00))?$";

fn metadata_xs_timezone_offset_is_valid(timezone: &str) -> bool {
    if !timezone.is_ascii()
        || timezone.len() != 6
        || !matches!(timezone.as_bytes().first(), Some(b'+') | Some(b'-'))
        || timezone.as_bytes().get(3) != Some(&b':')
        || !timezone[1..3].bytes().all(|byte| byte.is_ascii_digit())
        || !timezone[4..].bytes().all(|byte| byte.is_ascii_digit())
    {
        return false;
    }
    let (Ok(hour), Ok(minute)) = (timezone[1..3].parse::<u8>(), timezone[4..].parse::<u8>()) else {
        return false;
    };
    (hour < 14 && minute <= 59) || (hour == 14 && minute == 0)
}

pub fn metadata_xs_datetime_is_valid(value: &str) -> bool {
    if !value.is_ascii() {
        return false;
    }
    let core = if let Some(core) = value.strip_suffix('Z') {
        core
    } else if value.len() >= 6 {
        let split = value.len() - 6;
        let timezone = &value[split..];
        if metadata_xs_timezone_offset_is_valid(timezone) {
            &value[..split]
        } else {
            value
        }
    } else {
        value
    };
    let Some((date, time)) = core.split_once('T') else {
        return false;
    };
    let mut date_parts = date.split('-');
    let (Some(year), Some(month), Some(day), None) = (
        date_parts.next(),
        date_parts.next(),
        date_parts.next(),
        date_parts.next(),
    ) else {
        return false;
    };
    let (Ok(year), Ok(month), Ok(day)) =
        (year.parse::<i32>(), month.parse::<u8>(), day.parse::<u8>())
    else {
        return false;
    };
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 400 == 0 || (year % 4 == 0 && year % 100 != 0) => 29,
        2 => 28,
        _ => return false,
    };
    if day == 0 || day > max_day {
        return false;
    }
    let mut time_parts = time.split(':');
    let (Some(hour), Some(minute), Some(second), None) = (
        time_parts.next(),
        time_parts.next(),
        time_parts.next(),
        time_parts.next(),
    ) else {
        return false;
    };
    let (second, fraction) = second
        .split_once('.')
        .map_or((second, None), |(second, fraction)| {
            (second, Some(fraction))
        });
    hour.parse::<u8>().is_ok_and(|hour| hour <= 23)
        && minute.parse::<u8>().is_ok_and(|minute| minute <= 59)
        && second.parse::<u8>().is_ok_and(|second| second <= 59)
        && fraction.is_none_or(|fraction| {
            !fraction.is_empty() && fraction.bytes().all(|byte| byte.is_ascii_digit())
        })
}

impl Serialize for MetaFillValue {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::String(value) => {
                let mut state = serializer.serialize_struct("MetaFillValue", 2)?;
                state.serialize_field("kind", "string")?;
                state.serialize_field("value", value)?;
                state.end()
            }
            Self::Number(value) => {
                let mut state = serializer.serialize_struct("MetaFillValue", 2)?;
                state.serialize_field("kind", "number")?;
                state.serialize_field("value", value)?;
                state.end()
            }
            Self::Boolean(value) => {
                let mut state = serializer.serialize_struct("MetaFillValue", 2)?;
                state.serialize_field("kind", "boolean")?;
                state.serialize_field("value", value)?;
                state.end()
            }
            Self::DateTime(value) => {
                let mut state = serializer.serialize_struct("MetaFillValue", 2)?;
                state.serialize_field("kind", "dateTime")?;
                state.serialize_field("value", value)?;
                state.end()
            }
            Self::Reference(reference) => {
                let mut state = serializer.serialize_struct("MetaFillValue", 2)?;
                state.serialize_field("kind", "reference")?;
                state.serialize_field("metadataPath", &reference.metadata_path)?;
                state.end()
            }
            Self::DesignTimeItemRef { reference, item } => {
                let mut state = serializer.serialize_struct("MetaFillValue", 3)?;
                state.serialize_field("kind", "reference")?;
                state.serialize_field("metadataPath", &reference.metadata_path)?;
                state.serialize_field("item", item)?;
                state.end()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MetaElementInput {
    pub name: String,
    /// Every language of the synonym, from its NStr form (#2163).
    pub synonym: Option<Vec<crate::LocalizedItem>>,
    pub comment: Option<String>,
    pub r#type: Option<MetadataType>,
    pub required: Option<bool>,
    pub fill_value: Option<MetaFillValue>,
    pub attributes: Option<Vec<MetaElementInput>>,
    pub position: Option<MetaPosition>,
    pub template_type: Option<MetaTemplateKind>,
    pub indexing: Option<String>,
    pub master: Option<bool>,
    pub main_filter: Option<bool>,
    pub deny_incomplete_values: Option<bool>,
}

impl MetaElementInput {
    #[cfg(any(test, feature = "test-support"))]
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct MetaElementDefinition {
    pub name: String,
    pub synonym: Option<Vec<crate::LocalizedItem>>,
    pub comment: Option<String>,
    pub r#type: Option<MetadataType>,
    pub required: Option<bool>,
    pub fill_value: Option<MetaFillValue>,
    pub attributes: Vec<MetaElementDefinition>,
    pub position: Option<MetaPosition>,
    pub template_type: Option<MetaTemplateKind>,
    pub indexing: Option<String>,
    pub master: Option<bool>,
    pub main_filter: Option<bool>,
    pub deny_incomplete_values: Option<bool>,
}

impl std::fmt::Debug for MetaElementDefinition {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The planner's UUID seed includes this representation. Keep the
        // established form when the added dimension flags are absent.
        let mut value = formatter.debug_struct("MetaElementDefinition");
        value
            .field("name", &self.name)
            .field("synonym", &self.synonym)
            .field("comment", &self.comment)
            .field("type", &self.r#type)
            .field("required", &self.required)
            .field("fill_value", &self.fill_value)
            .field("attributes", &self.attributes)
            .field("position", &self.position)
            .field("template_type", &self.template_type)
            .field("indexing", &self.indexing);
        if self.master.is_some() {
            value.field("master", &self.master);
        }
        if self.main_filter.is_some() {
            value.field("main_filter", &self.main_filter);
        }
        if self.deny_incomplete_values.is_some() {
            value.field("deny_incomplete_values", &self.deny_incomplete_values);
        }
        value.finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MetaElementUpdateInput {
    pub name: String,
    pub tool_tip: Option<Vec<crate::LocalizedItem>>,
    pub new_name: Option<String>,
    pub synonym: Option<Vec<crate::LocalizedItem>>,
    pub comment: Option<String>,
    pub r#type: Option<MetadataType>,
    pub required: Option<bool>,
    pub tabular_section_use: Option<String>,
    pub fill_value: Option<MetaFillValue>,
    pub position: Option<MetaPosition>,
    pub indexing: Option<String>,
    /// `DenyIncompleteValues` of a register dimension.
    pub deny_incomplete_values: Option<bool>,
    pub master: Option<bool>,
    pub main_filter: Option<bool>,
    pub type_reduction_mode: Option<String>,
    /// `Color` of an enumeration value, from 8.5.1.
    pub color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaElementUpdate {
    pub name: String,
    pub tool_tip: Option<Vec<crate::LocalizedItem>>,
    pub new_name: Option<String>,
    pub synonym: Option<Vec<crate::LocalizedItem>>,
    pub comment: Option<String>,
    pub r#type: Option<MetadataType>,
    pub required: Option<bool>,
    pub tabular_section_use: Option<String>,
    pub fill_value: Option<MetaFillValue>,
    pub position: Option<MetaPosition>,
    pub indexing: Option<String>,
    pub deny_incomplete_values: Option<bool>,
    pub master: Option<bool>,
    pub main_filter: Option<bool>,
    pub type_reduction_mode: Option<String>,
    /// `Color` of an enumeration value, from 8.5.1.
    pub color: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct MetaCollectionSpec {
    pub collection: MetaCollection,
    pub allows_type: bool,
    pub allows_required: bool,
    pub allows_fill_value: bool,
    pub allows_nested_attributes: bool,
    pub allows_position: bool,
    /// `Indexing` is a property of typed fields only: attributes, register
    /// dimensions and resources, journal columns.
    pub allows_indexing: bool,
}

const COLLECTION_SPECS: &[MetaCollectionSpec] = &[
    collection_spec(MetaCollection::Attributes, true, true, true, false, true),
    collection_spec(
        MetaCollection::TabularSections,
        false,
        false,
        false,
        true,
        true,
    ),
    collection_spec(MetaCollection::Dimensions, true, true, true, false, true),
    collection_spec(MetaCollection::Resources, true, true, true, false, true),
    collection_spec(MetaCollection::EnumValues, false, false, false, false, true),
    collection_spec(MetaCollection::Columns, true, false, false, false, true),
    collection_spec(MetaCollection::Forms, false, false, false, false, true),
    collection_spec(MetaCollection::Templates, false, false, false, false, true),
    collection_spec(MetaCollection::Commands, false, false, false, false, true),
    collection_spec(
        MetaCollection::PredefinedItems,
        false,
        false,
        false,
        false,
        false,
    ),
];

const fn collection_spec(
    collection: MetaCollection,
    allows_type: bool,
    allows_required: bool,
    allows_fill_value: bool,
    allows_nested_attributes: bool,
    allows_position: bool,
) -> MetaCollectionSpec {
    MetaCollectionSpec {
        collection,
        allows_type,
        allows_required,
        allows_fill_value,
        allows_nested_attributes,
        allows_position,
        allows_indexing: allows_type,
    }
}

/// Owners whose dimensions take `denyIncompleteValues` in this slice.
pub fn metadata_deny_incomplete_values_is_allowed(owner: MetadataKind) -> bool {
    matches!(
        owner,
        MetadataKind::InformationRegister
            | MetadataKind::AccumulationRegister
            | MetadataKind::AccountingRegister
            | MetadataKind::CalculationRegister
    )
}

/// The tested tabular-section property profile for configuration sources.
pub fn tabular_section_properties_supported(
    kind: unica_source_contract::SourceSetKind,
    profile: Option<unica_source_contract::SourceProfile>,
) -> bool {
    kind == unica_source_contract::SourceSetKind::Configuration
        && profile.is_some_and(
            unica_source_contract::format_identity::supports_tabular_section_properties,
        )
}

pub const TABULAR_SECTION_USES: &[&str] = &["ForItem", "ForFolder", "ForFolderAndItem"];

pub fn tabular_section_use_is_allowed(owner: MetadataKind) -> bool {
    matches!(
        owner,
        MetadataKind::Catalog | MetadataKind::ChartOfCharacteristicTypes
    )
}

pub fn tabular_section_required_is_allowed(owner: MetadataKind) -> bool {
    matches!(
        owner,
        MetadataKind::Catalog
            | MetadataKind::Document
            | MetadataKind::BusinessProcess
            | MetadataKind::ExchangePlan
            | MetadataKind::Report
            | MetadataKind::DataProcessor
    )
}

pub fn metadata_collection_spec(collection: MetaCollection) -> &'static MetaCollectionSpec {
    COLLECTION_SPECS
        .iter()
        .find(|spec| spec.collection == collection)
        .expect("closed collection registry must be exhaustive")
}

/// Location of a metadata element relative to its owning metadata object.
///
/// The distinction is part of the public capability contract because the
/// Platform XML profiles for an owner attribute and a tabular-section
/// attribute are not interchangeable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetaElementScope {
    TopLevel,
    TabularSection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetaFillValueContextSpec {
    pub collection: MetaCollection,
    pub scope: MetaElementScope,
}

const TOP_LEVEL_ATTRIBUTE_FILL: MetaFillValueContextSpec = MetaFillValueContextSpec {
    collection: MetaCollection::Attributes,
    scope: MetaElementScope::TopLevel,
};
const TABULAR_ATTRIBUTE_FILL: MetaFillValueContextSpec = MetaFillValueContextSpec {
    collection: MetaCollection::Attributes,
    scope: MetaElementScope::TabularSection,
};
const TOP_LEVEL_DIMENSION_FILL: MetaFillValueContextSpec = MetaFillValueContextSpec {
    collection: MetaCollection::Dimensions,
    scope: MetaElementScope::TopLevel,
};
const TOP_LEVEL_RESOURCE_FILL: MetaFillValueContextSpec = MetaFillValueContextSpec {
    collection: MetaCollection::Resources,
    scope: MetaElementScope::TopLevel,
};

const ATTRIBUTE_FILL_CONTEXTS: &[MetaFillValueContextSpec] = &[TOP_LEVEL_ATTRIBUTE_FILL];
const TABULAR_FILL_CONTEXTS: &[MetaFillValueContextSpec] = &[TABULAR_ATTRIBUTE_FILL];
const INFORMATION_REGISTER_FILL_CONTEXTS: &[MetaFillValueContextSpec] = &[
    TOP_LEVEL_ATTRIBUTE_FILL,
    TOP_LEVEL_DIMENSION_FILL,
    TOP_LEVEL_RESOURCE_FILL,
];

/// Closed FillValue capability registry for every public metadata owner kind.
///
/// This mirrors the exact nodes emitted by the Platform XML writer, but lives
/// in the domain so request parsing, JSON Schema generation and the writer can
/// consume one decision source.
pub fn metadata_fill_value_contexts(kind: MetadataKind) -> &'static [MetaFillValueContextSpec] {
    match kind {
        MetadataKind::Catalog
        | MetadataKind::Document
        | MetadataKind::BusinessProcess
        | MetadataKind::Task
        | MetadataKind::ExchangePlan => ATTRIBUTE_FILL_CONTEXTS,
        MetadataKind::InformationRegister => INFORMATION_REGISTER_FILL_CONTEXTS,
        MetadataKind::Report | MetadataKind::DataProcessor => TABULAR_FILL_CONTEXTS,
        MetadataKind::Enum
        | MetadataKind::Constant
        | MetadataKind::AccumulationRegister
        | MetadataKind::AccountingRegister
        | MetadataKind::CalculationRegister
        | MetadataKind::ChartOfAccounts
        | MetadataKind::ChartOfCharacteristicTypes
        | MetadataKind::ChartOfCalculationTypes
        | MetadataKind::DocumentJournal
        | MetadataKind::CommonModule
        | MetadataKind::ScheduledJob
        | MetadataKind::EventSubscription
        | MetadataKind::HTTPService
        | MetadataKind::WebService
        | MetadataKind::DefinedType
        | MetadataKind::CommandGroup => &[],
    }
}

/// Есть ли у объекта вида справка `Ext/Help`. У группы команд справки нет.
pub const fn metadata_kind_has_help(kind: MetadataKind) -> bool {
    !matches!(kind, MetadataKind::CommandGroup)
}

pub fn metadata_fill_value_is_allowed(
    kind: MetadataKind,
    collection: MetaCollection,
    scope: MetaElementScope,
) -> bool {
    metadata_fill_value_contexts(kind)
        .iter()
        .any(|candidate| candidate.collection == collection && candidate.scope == scope)
}

pub fn validate_metadata_kind_collection(
    kind: super::MetadataKind,
    collection: MetaCollection,
) -> Result<(), MetaDiagnostic> {
    if metadata_kind_collections(kind).contains(&collection) {
        Ok(())
    } else {
        Err(MetaDiagnostic::error(
            MetaDiagnosticCode::UnsupportedKind,
            format!(
                "collection `{}` is not supported for {}",
                collection.as_str(),
                kind.as_str()
            ),
        )
        .with_field("collection"))
    }
}

pub fn validate_collection_scope(
    collection: MetaCollection,
    scope: &Option<MetaScope>,
) -> Result<(), MetaDiagnostic> {
    if let Some(scope) = scope {
        if collection != MetaCollection::Attributes {
            return Err(invalid_operation(
                "scope",
                "scope.tabularSection is allowed only for attributes",
            ));
        }
        if scope.tabular_section.is_empty() {
            return Err(invalid_operation(
                "scope.tabularSection",
                "tabular section name must not be empty",
            ));
        }
    }
    Ok(())
}

fn validate_dimension_flag_collection(
    collection: MetaCollection,
    field: &str,
    master: Option<bool>,
    main_filter: Option<bool>,
    deny: Option<bool>,
) -> Result<(), MetaDiagnostic> {
    for (key, value) in [
        ("master", master),
        ("mainFilter", main_filter),
        ("denyIncompleteValues", deny),
    ] {
        if value.is_some() && collection != MetaCollection::Dimensions {
            return Err(invalid_operation(
                format!("{field}.{key}"),
                format!("{key} is a property of register dimensions"),
            ));
        }
    }
    Ok(())
}

fn validate_dimension_flag_owner(
    owner: MetadataKind,
    collection: MetaCollection,
    field: &str,
    master: Option<bool>,
    main_filter: Option<bool>,
    deny: Option<bool>,
    update: bool,
) -> Result<(), MetaDiagnostic> {
    validate_dimension_flag_collection(collection, field, master, main_filter, deny)?;
    for (key, value) in [
        ("master", master),
        ("mainFilter", main_filter),
        ("denyIncompleteValues", deny),
    ] {
        let allowed = owner == MetadataKind::InformationRegister
            || (update
                && key == "denyIncompleteValues"
                && metadata_deny_incomplete_values_is_allowed(owner));
        if value.is_some() && !allowed {
            return Err(invalid_operation(
                format!("{field}.{key}"),
                format!("{key} is not available for this metadata field context"),
            ));
        }
    }
    Ok(())
}

impl MetaElementDefinition {
    #[cfg(any(test, feature = "test-support"))]
    pub fn convert(
        collection: MetaCollection,
        input: MetaElementInput,
    ) -> Result<Self, MetaDiagnostic> {
        Self::convert_at(collection, input, "elements")
    }

    fn convert_at(
        collection: MetaCollection,
        input: MetaElementInput,
        field: &str,
    ) -> Result<Self, MetaDiagnostic> {
        validate_name(&input.name, &format!("{field}.name"))?;
        validate_dimension_flag_collection(
            collection,
            field,
            input.master,
            input.main_filter,
            input.deny_incomplete_values,
        )?;
        let spec = metadata_collection_spec(collection);
        validate_element_fields(
            spec,
            field,
            input.r#type.is_some(),
            input.required.is_some(),
            input.fill_value.is_some(),
            input.attributes.is_some(),
            input.position.is_some(),
            input.indexing.is_some(),
            input.template_type.is_some(),
        )?;
        let attributes_field = format!("{field}.attributes");
        let attributes = input
            .attributes
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(index, nested)| {
                Self::convert_at(
                    MetaCollection::Attributes,
                    nested,
                    &format!("{attributes_field}[{index}]"),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        reject_duplicate_names(
            attributes.iter().map(|attribute| attribute.name.as_str()),
            &attributes_field,
        )?;
        Ok(Self {
            name: input.name,
            synonym: input.synonym,
            comment: input.comment,
            r#type: input.r#type,
            required: input.required,
            fill_value: input.fill_value,
            attributes,
            position: input.position,
            template_type: input.template_type,
            deny_incomplete_values: input.deny_incomplete_values,
            indexing: input.indexing,
            master: input.master,
            main_filter: input.main_filter,
        })
    }
}

pub(crate) fn metadata_tool_tip_is_allowed(
    owner: MetadataKind,
    collection: MetaCollection,
    in_section: bool,
) -> bool {
    owner == MetadataKind::Catalog && collection == MetaCollection::Attributes && in_section
}

impl MetaElementUpdate {
    fn convert_at(
        collection: MetaCollection,
        input: MetaElementUpdateInput,
        field: &str,
    ) -> Result<Self, MetaDiagnostic> {
        validate_name(&input.name, &format!("{field}.name"))?;
        if let Some(new_name) = &input.new_name {
            validate_name(new_name, &format!("{field}.newName"))?;
        }
        let renames = input
            .new_name
            .as_ref()
            .is_some_and(|new_name| new_name != &input.name);
        if !renames
            && input.synonym.is_none()
            && input.tool_tip.is_none()
            && input.comment.is_none()
            && input.r#type.is_none()
            && input.required.is_none()
            && input.tabular_section_use.is_none()
            && input.fill_value.is_none()
            && input.position.is_none()
            && input.indexing.is_none()
            && input.master.is_none()
            && input.main_filter.is_none()
            && input.deny_incomplete_values.is_none()
            && input.type_reduction_mode.is_none()
            && input.color.is_none()
        {
            return Err(invalid_operation(
                field,
                "update must change at least one field",
            ));
        }
        validate_dimension_flag_collection(
            collection,
            field,
            input.master,
            input.main_filter,
            input.deny_incomplete_values,
        )?;
        if let Some(value) = &input.type_reduction_mode {
            if collection != MetaCollection::Dimensions
                || !matches!(value.as_str(), "Deny" | "TransformValues")
            {
                return Err(invalid_operation(
                    format!("{field}.typeReductionMode"),
                    "typeReductionMode requires a dimension and Deny or TransformValues",
                ));
            }
        }
        if input.color.is_some() && collection != MetaCollection::EnumValues {
            return Err(invalid_operation(
                format!("{field}.color"),
                "color is a property of an enumeration value",
            ));
        }
        if let Some(color) = &input.color {
            if color != "auto"
                && crate::style_color::StyleItemColor::parse_argument(color).is_none()
            {
                return Err(invalid_operation(
                    format!("{field}.color"),
                    "color must be auto, #RRGGBB, or a web or style color the platform knows",
                ));
            }
        }
        let spec = metadata_collection_spec(collection);
        if let Some(value) = &input.tabular_section_use {
            if collection != MetaCollection::TabularSections
                || !TABULAR_SECTION_USES.contains(&value.as_str())
            {
                return Err(invalid_operation(
                    format!("{field}.Use"),
                    "Use must be ForItem, ForFolder or ForFolderAndItem on a tabular section",
                ));
            }
        }
        validate_element_fields(
            spec,
            field,
            input.r#type.is_some(),
            input.required.is_some() && collection != MetaCollection::TabularSections,
            input.fill_value.is_some(),
            false,
            input.position.is_some(),
            input.indexing.is_some(),
            false,
        )?;
        Ok(Self {
            name: input.name,
            new_name: input.new_name,
            tool_tip: input.tool_tip,
            synonym: input.synonym,
            comment: input.comment,
            r#type: input.r#type,
            required: input.required,
            tabular_section_use: input.tabular_section_use,
            fill_value: input.fill_value,
            position: input.position,
            indexing: input.indexing,
            master: input.master,
            main_filter: input.main_filter,
            deny_incomplete_values: input.deny_incomplete_values,
            type_reduction_mode: input.type_reduction_mode,
            color: input.color,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_element_fields(
    spec: &MetaCollectionSpec,
    field: &str,
    has_type: bool,
    has_required: bool,
    has_fill_value: bool,
    has_nested_attributes: bool,
    has_position: bool,
    has_indexing: bool,
    has_template_type: bool,
) -> Result<(), MetaDiagnostic> {
    for (present, allowed, suffix) in [
        (has_indexing, spec.allows_indexing, "indexing"),
        (
            has_template_type,
            spec.collection == MetaCollection::Templates,
            "templateType",
        ),
        (has_type, spec.allows_type, "type"),
        (has_required, spec.allows_required, "required"),
        (has_fill_value, spec.allows_fill_value, "fillValue"),
        (
            has_nested_attributes,
            spec.allows_nested_attributes,
            "attributes",
        ),
        (has_position, spec.allows_position, "position"),
    ] {
        if present && !allowed {
            return Err(invalid_operation(
                format!("{field}.{suffix}"),
                "field is not legal for collection",
            ));
        }
    }
    Ok(())
}

fn validate_name(name: &str, field: &str) -> Result<(), MetaDiagnostic> {
    if !crate::identifier::is_1c_identifier(name) {
        Err(invalid_operation(
            field,
            "name must be a valid 1C identifier",
        ))
    } else {
        Ok(())
    }
}

/// Role and subsystem creation accept surrounding whitespace; object.create
/// keeps its separate strict identifier contract.
pub fn canonical_creation_identifier(raw: &str) -> Option<&str> {
    let name = raw.trim();
    crate::identifier::is_1c_identifier(name).then_some(name)
}

fn metadata_name_key(name: &str) -> String {
    name.to_lowercase()
}

pub fn metadata_name_eq(left: &str, right: &str) -> bool {
    metadata_name_key(left) == metadata_name_key(right)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaRelation {
    Owners,
    RegisterRecords,
    BasedOn,
    InputByString,
    Source,
}

impl MetaRelation {
    pub const ALL: &'static [Self] = &[
        Self::Owners,
        Self::RegisterRecords,
        Self::BasedOn,
        Self::InputByString,
        Self::Source,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owners => "owners",
            Self::RegisterRecords => "registerRecords",
            Self::BasedOn => "basedOn",
            Self::InputByString => "inputByString",
            Self::Source => "source",
        }
    }

    pub fn parse(value: &str) -> Result<Self, MetaDiagnostic> {
        Self::ALL
            .iter()
            .copied()
            .find(|candidate| candidate.as_str() == value)
            .ok_or_else(|| {
                invalid_operation(
                    "relation",
                    format!("unsupported metadata relation `{value}`"),
                )
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaRelationTargetPolicy {
    /// The target must be a metadata object whose kind belongs to this closed
    /// list.
    MetadataKinds(&'static [MetadataKind]),
    /// The target must be a field path belonging to the exact owner object.
    /// Field existence remains a post-image validation because earlier
    /// operations in the same request may create or rename the field.
    SameOwnerField,
    /// The target is one member of the closed EventSubscription source type
    /// algebra. Source replacement is validated as one correlated set.
    EventSources,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetaRelationSpec {
    pub relation: MetaRelation,
    pub target_policy: MetaRelationTargetPolicy,
}

const CATALOG_RELATION_TARGETS: &[MetadataKind] = &[MetadataKind::Catalog];
const REGISTER_RELATION_TARGETS: &[MetadataKind] = &[
    MetadataKind::InformationRegister,
    MetadataKind::AccumulationRegister,
    MetadataKind::AccountingRegister,
    MetadataKind::CalculationRegister,
];
const BASED_ON_RELATION_TARGETS: &[MetadataKind] = &[
    MetadataKind::Catalog,
    MetadataKind::Document,
    MetadataKind::ChartOfCharacteristicTypes,
    MetadataKind::ChartOfAccounts,
    MetadataKind::ChartOfCalculationTypes,
    MetadataKind::ExchangePlan,
    MetadataKind::BusinessProcess,
    MetadataKind::Task,
];
const CATALOG_RELATION_SPECS: &[MetaRelationSpec] = &[
    MetaRelationSpec {
        relation: MetaRelation::Owners,
        target_policy: MetaRelationTargetPolicy::MetadataKinds(CATALOG_RELATION_TARGETS),
    },
    MetaRelationSpec {
        relation: MetaRelation::BasedOn,
        target_policy: MetaRelationTargetPolicy::MetadataKinds(BASED_ON_RELATION_TARGETS),
    },
    MetaRelationSpec {
        relation: MetaRelation::InputByString,
        target_policy: MetaRelationTargetPolicy::SameOwnerField,
    },
];
const DOCUMENT_RELATION_SPECS: &[MetaRelationSpec] = &[
    MetaRelationSpec {
        relation: MetaRelation::RegisterRecords,
        target_policy: MetaRelationTargetPolicy::MetadataKinds(REGISTER_RELATION_TARGETS),
    },
    MetaRelationSpec {
        relation: MetaRelation::BasedOn,
        target_policy: MetaRelationTargetPolicy::MetadataKinds(BASED_ON_RELATION_TARGETS),
    },
    MetaRelationSpec {
        relation: MetaRelation::InputByString,
        target_policy: MetaRelationTargetPolicy::SameOwnerField,
    },
];
const BASED_ON_INPUT_RELATION_SPECS: &[MetaRelationSpec] = &[
    MetaRelationSpec {
        relation: MetaRelation::BasedOn,
        target_policy: MetaRelationTargetPolicy::MetadataKinds(BASED_ON_RELATION_TARGETS),
    },
    MetaRelationSpec {
        relation: MetaRelation::InputByString,
        target_policy: MetaRelationTargetPolicy::SameOwnerField,
    },
];
const EVENT_SUBSCRIPTION_RELATION_SPECS: &[MetaRelationSpec] = &[MetaRelationSpec {
    relation: MetaRelation::Source,
    target_policy: MetaRelationTargetPolicy::EventSources,
}];

/// Relations physically present in the minimal Platform XML template for an
/// owner kind, together with the target policy enforced by typed mutation.
pub fn metadata_relation_specs(kind: MetadataKind) -> &'static [MetaRelationSpec] {
    match kind {
        MetadataKind::Catalog => CATALOG_RELATION_SPECS,
        MetadataKind::Document => DOCUMENT_RELATION_SPECS,
        MetadataKind::ChartOfAccounts
        | MetadataKind::ChartOfCharacteristicTypes
        | MetadataKind::ChartOfCalculationTypes
        | MetadataKind::BusinessProcess
        | MetadataKind::Task
        | MetadataKind::ExchangePlan => BASED_ON_INPUT_RELATION_SPECS,
        MetadataKind::EventSubscription => EVENT_SUBSCRIPTION_RELATION_SPECS,
        MetadataKind::Enum
        | MetadataKind::Constant
        | MetadataKind::InformationRegister
        | MetadataKind::AccumulationRegister
        | MetadataKind::AccountingRegister
        | MetadataKind::CalculationRegister
        | MetadataKind::DocumentJournal
        | MetadataKind::Report
        | MetadataKind::DataProcessor
        | MetadataKind::CommonModule
        | MetadataKind::ScheduledJob
        | MetadataKind::HTTPService
        | MetadataKind::WebService
        | MetadataKind::DefinedType
        | MetadataKind::CommandGroup => &[],
    }
}

pub fn metadata_relation_spec(
    kind: MetadataKind,
    relation: MetaRelation,
) -> Option<&'static MetaRelationSpec> {
    metadata_relation_specs(kind)
        .iter()
        .find(|spec| spec.relation == relation)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationEditMode {
    Add,
    Remove,
    Replace,
}

impl RelationEditMode {
    pub const ALL: &'static [Self] = &[Self::Add, Self::Remove, Self::Replace];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "remove",
            Self::Replace => "replace",
        }
    }

    pub fn parse(value: &str) -> Result<Self, MetaDiagnostic> {
        Self::ALL
            .iter()
            .copied()
            .find(|candidate| candidate.as_str() == value)
            .ok_or_else(|| {
                invalid_operation("mode", format!("unsupported relation mode `{value}`"))
            })
    }
}

/// ADR-0072: закрытый вид добавляемого макета. Правописание значений — это
/// значения дескриптора `TemplateType` формата 8.3.27, поэтому разбор,
/// эмиссия и обратное чтение дескриптора разделяют один словарь.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaTemplateKind {
    HtmlDocument,
    TextDocument,
    SpreadsheetDocument,
    BinaryData,
    DataCompositionSchema,
}

impl MetaTemplateKind {
    pub const ALL: &'static [Self] = &[
        Self::HtmlDocument,
        Self::TextDocument,
        Self::SpreadsheetDocument,
        Self::BinaryData,
        Self::DataCompositionSchema,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HtmlDocument => "HTMLDocument",
            Self::TextDocument => "TextDocument",
            Self::SpreadsheetDocument => "SpreadsheetDocument",
            Self::BinaryData => "BinaryData",
            Self::DataCompositionSchema => "DataCompositionSchema",
        }
    }

    pub fn parse(value: &str) -> Result<Self, MetaDiagnostic> {
        Self::ALL
            .iter()
            .copied()
            .find(|candidate| candidate.as_str() == value)
            .ok_or_else(|| {
                MetaDiagnostic::error(
                    MetaDiagnosticCode::UnsupportedKind,
                    format!("unsupported template kind `{value}`"),
                )
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaEditOperationTag {
    SetProperties,
    Add,
    Update,
    Remove,
    EditRelations,
    AddHelp,
}

impl MetaEditOperationTag {
    pub const ALL: &'static [Self] = &[
        Self::SetProperties,
        Self::Add,
        Self::Update,
        Self::Remove,
        Self::EditRelations,
        Self::AddHelp,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SetProperties => "setProperties",
            Self::Add => "add",
            Self::Update => "update",
            Self::Remove => "remove",
            Self::EditRelations => "editRelations",
            Self::AddHelp => "addHelp",
        }
    }

    pub fn parse(value: &str) -> Result<Self, MetaDiagnostic> {
        Self::ALL
            .iter()
            .copied()
            .find(|candidate| candidate.as_str() == value)
            .ok_or_else(|| {
                invalid_operation(
                    "op",
                    format!("unsupported metadata edit operation `{value}`"),
                )
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaEditOperation {
    SetOwnerFillingValue {
        enabled: bool,
    },
    SetProperties {
        values: MetaPropertyChanges,
    },
    Add {
        collection: MetaCollection,
        scope: Option<MetaScope>,
        elements: Vec<MetaElementDefinition>,
    },
    Update {
        collection: MetaCollection,
        scope: Option<MetaScope>,
        elements: Vec<MetaElementUpdate>,
    },
    Remove {
        collection: MetaCollection,
        scope: Option<MetaScope>,
        names: Vec<String>,
    },
    /// A new member made from an existing one: every setting and translation
    /// of `name` under `new_name` with its own UUID.
    Copy {
        collection: MetaCollection,
        scope: Option<MetaScope>,
        name: String,
        new_name: String,
    },
    EditRelations {
        relation: MetaRelation,
        mode: RelationEditMode,
        targets: Vec<MetaRelationTarget>,
    },
    AddPredefinedItems {
        elements: Vec<MetaPredefinedItemAdd>,
    },
    UpdatePredefinedItems {
        elements: Vec<MetaPredefinedItemUpdate>,
    },
    RemovePredefinedItems {
        ids: Vec<String>,
    },
    /// ADR-0072: create the owner's embedded help facet — `Ext/Help.xml`,
    /// `Ext/Help/<lang>.html` and `IncludeHelpInContents` on the owner's
    /// forms. Create-only: a repeat is that operation's rejection.
    AddHelp {
        lang: String,
    },
}

impl MetaEditOperation {
    pub fn edits_external_root_properties(&self) -> bool {
        matches!(self, Self::SetProperties { values } if values.entries().iter().all(|(key,_)| matches!(key, crate::MetaPropertyKey::Synonym | crate::MetaPropertyKey::Comment)))
    }

    pub fn edits_attribute_or_section(&self) -> bool {
        match self {
            Self::Add { collection, .. }
            | Self::Update { collection, .. }
            | Self::Remove { collection, .. } => matches!(
                collection,
                MetaCollection::Attributes | MetaCollection::TabularSections
            ),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MetaPredefinedAccountType {
    #[serde(rename = "Active")]
    Active,
    #[serde(rename = "Passive")]
    Passive,
    #[serde(rename = "ActivePassive")]
    ActivePassive,
}

impl MetaPredefinedAccountType {
    pub const ALL: &'static [Self] = &[Self::Active, Self::Passive, Self::ActivePassive];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Passive => "Passive",
            Self::ActivePassive => "ActivePassive",
        }
    }

    pub fn parse(value: &str, field: &str) -> Result<Self, MetaDiagnostic> {
        Self::ALL
            .iter()
            .copied()
            .find(|candidate| candidate.as_str() == value)
            .ok_or_else(|| {
                invalid_operation(
                    field,
                    "accountType must be Active, Passive, or ActivePassive",
                )
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaPredefinedExtDimensionType {
    pub name: String,
    pub turnover: Option<bool>,
    pub accounting_flags: Option<BTreeMap<String, bool>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MetaPredefinedFields {
    pub code: Option<String>,
    pub description: Option<String>,
    pub is_folder: Option<bool>,
    pub r#type: Option<MetadataType>,
    pub account_type: Option<MetaPredefinedAccountType>,
    pub off_balance: Option<bool>,
    pub order: Option<String>,
    pub accounting_flags: Option<BTreeMap<String, bool>>,
    pub ext_dimension_types: Option<Vec<MetaPredefinedExtDimensionType>>,
    pub action_period_is_base: Option<bool>,
}

impl MetaPredefinedFields {
    pub fn is_empty(&self) -> bool {
        self.code.is_none()
            && self.description.is_none()
            && self.is_folder.is_none()
            && self.r#type.is_none()
            && self.account_type.is_none()
            && self.off_balance.is_none()
            && self.order.is_none()
            && self.accounting_flags.is_none()
            && self.ext_dimension_types.is_none()
            && self.action_period_is_base.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaPredefinedItemAdd {
    pub id: String,
    pub name: String,
    pub fields: MetaPredefinedFields,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaPredefinedItemUpdate {
    pub id: String,
    pub name: Option<String>,
    pub fields: MetaPredefinedFields,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaRelationTarget {
    Object(MetadataReference),
    Field(MetadataFieldPath),
    EventSource(MetaEventSource),
}

impl MetaRelationTarget {
    pub fn wire_value(&self) -> String {
        match self {
            Self::Object(reference) => reference.metadata_path.as_str().to_string(),
            Self::Field(path) => path.value.clone(),
            Self::EventSource(source) => source.identity_key(),
        }
    }

    pub fn dependency(&self) -> Option<&MetadataAddress> {
        match self {
            Self::Object(reference) => Some(&reference.metadata_path),
            Self::Field(path) => Some(&path.owner),
            Self::EventSource(source) => source.metadata_path(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataFieldKind {
    Attribute,
    StandardAttribute,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataFieldPath {
    pub owner: MetadataAddress,
    pub kind: MetadataFieldKind,
    pub name: String,
    value: String,
}

impl MetadataFieldPath {
    pub fn parse(value: &str) -> Result<Self, MetaDiagnostic> {
        let parts = value.split('.').collect::<Vec<_>>();
        if parts.len() != 4 {
            return Err(invalid_operation(
                "fieldPath",
                "field path must be Kind.Name.Attribute.Name or Kind.Name.StandardAttribute.Name",
            ));
        }
        validate_name(parts[3], "fieldPath")?;
        let owner = MetadataAddress::parse_logical(&format!("{}.{}", parts[0], parts[1]))
            .map_err(|_| invalid_operation("fieldPath", "field path owner is invalid"))?;
        let kind = match parts[2] {
            "Attribute" => MetadataFieldKind::Attribute,
            "StandardAttribute" => MetadataFieldKind::StandardAttribute,
            _ => {
                return Err(invalid_operation(
                    "fieldPath",
                    "field path kind must be Attribute or StandardAttribute",
                ))
            }
        };
        Ok(Self {
            owner,
            kind,
            name: parts[3].to_string(),
            value: value.to_string(),
        })
    }
}

/// Validate the static relation profile. Dynamic field existence is
/// intentionally not checked here: earlier operations in one atomic request
/// may create or rename an inputByString field, so that check belongs to the
/// final private post-image.
pub fn validate_metadata_relation_target_profile(
    owner_kind: MetadataKind,
    owner: &MetadataAddress,
    relation: MetaRelation,
    target: &MetaRelationTarget,
) -> Result<(), MetaDiagnostic> {
    if owner.segments().next() != Some(owner_kind.as_str()) {
        return Err(invalid_operation(
            "metadataPath",
            "metadata owner kind does not match its logical address",
        ));
    }
    let spec = metadata_relation_spec(owner_kind, relation).ok_or_else(|| {
        MetaDiagnostic::error(
            MetaDiagnosticCode::UnsupportedKind,
            format!(
                "relation `{}` is not supported for {}",
                relation.as_str(),
                owner_kind.as_str()
            ),
        )
        .with_field("relation")
    })?;

    match (spec.target_policy, target) {
        (
            MetaRelationTargetPolicy::MetadataKinds(allowed),
            MetaRelationTarget::Object(reference),
        ) => {
            let target_kind = reference
                .metadata_path
                .segments()
                .next()
                .and_then(|name| MetadataKind::parse(name).ok());
            if target_kind.is_some_and(|kind| allowed.contains(&kind)) {
                Ok(())
            } else {
                Err(invalid_operation(
                    "targets",
                    format!(
                        "relation `{}` target kind is not allowed for {}",
                        relation.as_str(),
                        owner_kind.as_str()
                    ),
                ))
            }
        }
        (MetaRelationTargetPolicy::SameOwnerField, MetaRelationTarget::Field(field)) => {
            if &field.owner == owner {
                Ok(())
            } else {
                Err(invalid_operation(
                    "targets",
                    "inputByString field must belong to the edited object",
                ))
            }
        }
        (MetaRelationTargetPolicy::EventSources, MetaRelationTarget::EventSource(source)) => {
            validate_metadata_event_source(source)
        }
        (MetaRelationTargetPolicy::EventSources, _) => Err(invalid_operation(
            "targets",
            "source relation requires typed event source targets",
        )),
        (_, MetaRelationTarget::EventSource(_)) => Err(invalid_operation(
            "targets",
            "typed event source target is only legal for the source relation",
        )),
        (MetaRelationTargetPolicy::SameOwnerField, MetaRelationTarget::Object(_)) => Err(
            invalid_operation("targets", "inputByString requires typed field paths"),
        ),
        (MetaRelationTargetPolicy::MetadataKinds(_), MetaRelationTarget::Field(_)) => {
            Err(invalid_operation(
                "targets",
                "metadata object relation requires metadata object targets",
            ))
        }
    }
}

fn validate_metadata_event_source(source: &MetaEventSource) -> Result<(), MetaDiagnostic> {
    match source {
        MetaEventSource::Family { .. } => Ok(()),
        source => {
            let Some(metadata_path) = source.metadata_path() else {
                return Ok(());
            };
            let segments = metadata_path.segments().collect::<Vec<_>>();
            let is_recalculation = matches!(source, MetaEventSource::RecordSet { .. })
                && segments.len() == 4
                && segments[0] == "CalculationRegister"
                && segments[2] == "Recalculation";
            if segments.len() != 2 && !is_recalculation {
                return Err(invalid_operation(
                    "targets",
                    "event source metadataPath must identify a top-level metadata object or calculation-register recalculation",
                ));
            }
            if segments
                .iter()
                .enumerate()
                .filter(|(index, _)| index % 2 == 1)
                .any(|(_, name)| !crate::identifier::is_1c_identifier(name))
            {
                return Err(invalid_operation(
                    "targets",
                    "event source metadataPath name must be a valid 1C identifier",
                ));
            }
            if matches!(source, MetaEventSource::DefinedType { .. })
                && segments.first().copied() != Some("DefinedType")
            {
                return Err(invalid_operation(
                    "targets",
                    format!(
                        "{} event source is incompatible with metadataPath `{}`",
                        source.as_str(),
                        metadata_path.as_str()
                    ),
                ));
            }
            if let Err(message) = source.event_source_class() {
                if !matches!(source, MetaEventSource::DefinedType { .. }) {
                    return Err(invalid_operation("targets", message));
                }
            }
            Ok(())
        }
    }
}

fn validate_relation_edit_shape(
    relation: MetaRelation,
    targets: &[MetaRelationTarget],
) -> Result<(), MetaDiagnostic> {
    if relation != MetaRelation::Source {
        return if targets.is_empty() {
            Err(invalid_operation(
                "targets",
                "relation targets must not be empty",
            ))
        } else {
            Ok(())
        };
    }
    if targets.is_empty() {
        return Err(invalid_operation(
            "targets",
            "source relation requires at least one logical event source",
        ));
    }
    let mut identities = HashSet::new();
    for (index, target) in targets.iter().enumerate() {
        let MetaRelationTarget::EventSource(source) = target else {
            return Err(invalid_operation(
                format!("targets[{index}]"),
                "source relation requires typed event source targets",
            ));
        };
        validate_metadata_event_source(source).map_err(|mut diagnostic| {
            if diagnostic.field.as_deref() == Some("targets") {
                diagnostic.field = Some(format!("targets[{index}]"));
            }
            diagnostic
        })?;
        if !identities.insert(source.identity_key()) {
            return Err(invalid_operation(
                format!("targets[{index}]"),
                "duplicate event source identity",
            ));
        }
    }
    Ok(())
}

/// The bilingual platform name belongs to every tabular section's standard
/// row attribute. Header attributes have a different namespace (#2057).
fn validate_tabular_attribute_name(
    collection: MetaCollection,
    tabular_section: bool,
    name: &str,
    field: &str,
) -> Result<(), MetaDiagnostic> {
    if collection == MetaCollection::Attributes
        && tabular_section
        && ["LineNumber", "НомерСтроки"]
            .iter()
            .any(|standard| metadata_name_eq(name, standard))
    {
        return Err(invalid_operation(field,
            format!("`{name}` is the standard LineNumber attribute of a tabular section; choose another name")));
    }
    Ok(())
}

// A newly created tabular section owns its declared attributes immediately;
// validate those names through the same namespace rule as attribute.add.
fn validate_added_element_names(
    collection: MetaCollection,
    tabular_section: bool,
    element: &MetaElementDefinition,
    field: &str,
) -> Result<(), MetaDiagnostic> {
    validate_tabular_attribute_name(
        collection,
        tabular_section,
        &element.name,
        &format!("{field}.name"),
    )?;
    if collection == MetaCollection::TabularSections {
        for (index, attribute) in element.attributes.iter().enumerate() {
            validate_added_element_names(
                MetaCollection::Attributes,
                true,
                attribute,
                &format!("{field}.attributes[{index}]"),
            )?;
        }
    }
    Ok(())
}

/// Validate every owner-dependent part of one already parsed typed operation.
/// This is the shared bridge for the public parser, schema and provider: it
/// rejects the complete operation before the provider mutates its private
/// working image.
pub fn validate_metadata_operation_capabilities(
    owner_kind: MetadataKind,
    owner: &MetadataAddress,
    operation: &MetaEditOperation,
) -> Result<(), MetaDiagnostic> {
    match operation {
        MetaEditOperation::SetOwnerFillingValue { .. } => {
            if owner_kind == MetadataKind::Catalog {
                Ok(())
            } else {
                Err(MetaDiagnostic::error(
                    MetaDiagnosticCode::UnsupportedKind,
                    "Owner filling is only supported for a catalog",
                ))
            }
        }
        MetaEditOperation::SetProperties { .. } => Ok(()),
        // ADR-0072: every owner kind carries an object directory with an Ext
        // facet, so help has no per-kind capability gate; existence checks
        // belong to the materializing writer.
        MetaEditOperation::AddHelp { .. } => Ok(()),
        // The first slice copies attributes of a catalog tabular section only.
        MetaEditOperation::Copy {
            collection,
            scope,
            new_name,
            ..
        } => {
            if owner_kind != MetadataKind::Catalog
                || *collection != MetaCollection::Attributes
                || scope.is_none()
            {
                return Err(MetaDiagnostic::error(
                    MetaDiagnosticCode::UnsupportedKind,
                    "only an attribute of a catalog tabular section can be copied",
                ));
            }
            validate_tabular_attribute_name(*collection, scope.is_some(), new_name, "values.name")
        }
        MetaEditOperation::Add {
            collection,
            scope,
            elements,
        } => {
            validate_metadata_kind_collection(owner_kind, *collection)?;
            for (index, element) in elements.iter().enumerate() {
                validate_added_element_names(
                    *collection,
                    scope.is_some(),
                    element,
                    &format!("elements[{index}]"),
                )?;
            }
            if *collection != MetaCollection::Templates {
                for (index, element) in elements.iter().enumerate() {
                    if element.template_type.is_some() {
                        return Err(MetaDiagnostic::error(
                            MetaDiagnosticCode::InvalidArguments,
                            "templateType is only valid for the templates collection",
                        )
                        .with_field(format!("elements[{index}].templateType")));
                    }
                }
            }
            for (index, element) in elements.iter().enumerate() {
                validate_dimension_flag_owner(
                    owner_kind,
                    *collection,
                    &format!("elements[{index}]"),
                    element.master,
                    element.main_filter,
                    element.deny_incomplete_values,
                    false,
                )?;
                validate_element_fill_value_capability(
                    owner_kind,
                    *collection,
                    if scope.is_some() {
                        MetaElementScope::TabularSection
                    } else {
                        MetaElementScope::TopLevel
                    },
                    element,
                    &format!("elements[{index}]"),
                )?;
            }
            Ok(())
        }
        MetaEditOperation::Update {
            collection,
            scope,
            elements,
        } => {
            validate_metadata_kind_collection(owner_kind, *collection)?;
            for (index, element) in elements.iter().enumerate() {
                if let Some(name) = &element.new_name {
                    validate_tabular_attribute_name(
                        *collection,
                        scope.is_some(),
                        name,
                        &format!("elements[{index}].newName"),
                    )?;
                }
                validate_dimension_flag_owner(
                    owner_kind,
                    *collection,
                    &format!("elements[{index}]"),
                    element.master,
                    element.main_filter,
                    element.deny_incomplete_values,
                    true,
                )?;
                if element.type_reduction_mode.is_some()
                    && (owner_kind != MetadataKind::InformationRegister
                        || *collection != MetaCollection::Dimensions
                        || scope.is_some())
                {
                    return Err(invalid_operation(format!("elements[{index}].typeReductionMode"), "typeReductionMode is available only for direct information register dimensions"));
                }
                if element.tabular_section_use.is_some()
                    && !tabular_section_use_is_allowed(owner_kind)
                {
                    return Err(invalid_operation(format!("elements[{index}].Use"), "Use is available only for Catalog and ChartOfCharacteristicTypes tabular sections"));
                }
                if *collection == MetaCollection::TabularSections
                    && element.required.is_some()
                    && !tabular_section_required_is_allowed(owner_kind)
                {
                    return Err(invalid_operation(
                        format!("elements[{index}].required"),
                        "required is not available for this tabular section owner",
                    ));
                }
            }
            let context = if scope.is_some() {
                MetaElementScope::TabularSection
            } else {
                MetaElementScope::TopLevel
            };
            for (index, element) in elements.iter().enumerate() {
                if element.tool_tip.is_some()
                    && !metadata_tool_tip_is_allowed(owner_kind, *collection, scope.is_some())
                {
                    return Err(invalid_operation(
                        format!("elements[{index}].toolTip"),
                        "toolTip is available only for catalog tabular-section attributes",
                    ));
                }
                if element.fill_value.is_some()
                    && !metadata_fill_value_is_allowed(owner_kind, *collection, context)
                {
                    return Err(invalid_operation(
                        format!("elements[{index}].fillValue"),
                        "fillValue is not available for this metadata field context",
                    ));
                }
                validate_metadata_element_value_profile(
                    element.r#type.as_ref(),
                    element.fill_value.as_ref(),
                    MetaValueProfileContext::Patch,
                )
                .map_err(|diagnostic| {
                    qualify_element_diagnostic(diagnostic, &format!("elements[{index}]"))
                })?;
            }
            Ok(())
        }
        MetaEditOperation::Remove { collection, .. } => {
            validate_metadata_kind_collection(owner_kind, *collection)
        }
        MetaEditOperation::EditRelations {
            relation, targets, ..
        } => {
            validate_relation_edit_shape(*relation, targets)?;
            // Validate availability even before inspecting targets so an empty
            // or forged operation cannot turn an absent Platform XML node into
            // a provider concern.
            if metadata_relation_spec(owner_kind, *relation).is_none() {
                return Err(MetaDiagnostic::error(
                    MetaDiagnosticCode::UnsupportedKind,
                    format!(
                        "relation `{}` is not supported for {}",
                        relation.as_str(),
                        owner_kind.as_str()
                    ),
                )
                .with_field("relation"));
            }
            for (index, target) in targets.iter().enumerate() {
                validate_metadata_relation_target_profile(owner_kind, owner, *relation, target)
                    .map_err(|mut diagnostic| {
                        if diagnostic.field.as_deref() == Some("targets") {
                            diagnostic.field = Some(format!("targets[{index}]"));
                        }
                        diagnostic
                    })?;
            }
            Ok(())
        }
        MetaEditOperation::AddPredefinedItems { elements } => {
            validate_metadata_kind_collection(owner_kind, MetaCollection::PredefinedItems)?;
            for (index, element) in elements.iter().enumerate() {
                validate_predefined_fields(
                    owner_kind,
                    &element.fields,
                    &format!("elements[{index}]"),
                )?;
            }
            Ok(())
        }
        MetaEditOperation::UpdatePredefinedItems { elements } => {
            validate_metadata_kind_collection(owner_kind, MetaCollection::PredefinedItems)?;
            for (index, element) in elements.iter().enumerate() {
                validate_predefined_fields(
                    owner_kind,
                    &element.fields,
                    &format!("elements[{index}]"),
                )?;
            }
            Ok(())
        }
        MetaEditOperation::RemovePredefinedItems { .. } => {
            validate_metadata_kind_collection(owner_kind, MetaCollection::PredefinedItems)
        }
    }
}

/// Поля предопределённого элемента сверх `id`, `name`, `code` и
/// `description`, которые принимает вид владельца. Один владелец для писателя
/// и для опубликованного контракта операций.
pub fn metadata_predefined_kind_fields(owner_kind: MetadataKind) -> &'static [&'static str] {
    match owner_kind {
        MetadataKind::Catalog => &["isFolder"],
        MetadataKind::ChartOfCharacteristicTypes => &["isFolder", "type"],
        MetadataKind::ChartOfAccounts => &[
            "accountType",
            "offBalance",
            "order",
            "accountingFlags",
            "extDimensionTypes",
        ],
        MetadataKind::ChartOfCalculationTypes => &["actionPeriodIsBase"],
        _ => &[],
    }
}

fn validate_predefined_fields(
    owner_kind: MetadataKind,
    fields: &MetaPredefinedFields,
    prefix: &str,
) -> Result<(), MetaDiagnostic> {
    let allowed = metadata_predefined_kind_fields(owner_kind);
    let unsupported = [
        (fields.is_folder.is_some(), "isFolder"),
        (fields.r#type.is_some(), "type"),
        (fields.account_type.is_some(), "accountType"),
        (fields.off_balance.is_some(), "offBalance"),
        (fields.order.is_some(), "order"),
        (fields.accounting_flags.is_some(), "accountingFlags"),
        (fields.ext_dimension_types.is_some(), "extDimensionTypes"),
        (fields.action_period_is_base.is_some(), "actionPeriodIsBase"),
    ]
    .into_iter()
    .find_map(|(present, field)| (present && !allowed.contains(&field)).then_some(field));
    if let Some(field) = unsupported {
        return Err(MetaDiagnostic::error(
            MetaDiagnosticCode::UnsupportedKind,
            format!(
                "predefined item field `{field}` is not supported for {}",
                owner_kind.as_str()
            ),
        )
        .with_field(format!("{prefix}.{field}")));
    }
    Ok(())
}

fn validate_element_fill_value_capability(
    owner_kind: MetadataKind,
    collection: MetaCollection,
    scope: MetaElementScope,
    element: &MetaElementDefinition,
    field: &str,
) -> Result<(), MetaDiagnostic> {
    if element.fill_value.is_some()
        && !metadata_fill_value_is_allowed(owner_kind, collection, scope)
    {
        return Err(invalid_operation(
            format!("{field}.fillValue"),
            "fillValue is not available for this metadata field context",
        ));
    }
    validate_metadata_element_value_profile(
        element.r#type.as_ref(),
        element.fill_value.as_ref(),
        MetaValueProfileContext::NewElement,
    )
    .map_err(|diagnostic| qualify_element_diagnostic(diagnostic, field))?;
    if collection == MetaCollection::TabularSections {
        for (index, attribute) in element.attributes.iter().enumerate() {
            validate_element_fill_value_capability(
                owner_kind,
                MetaCollection::Attributes,
                MetaElementScope::TabularSection,
                attribute,
                &format!("{field}.attributes[{index}]"),
            )?;
        }
    }
    Ok(())
}

fn qualify_element_diagnostic(mut diagnostic: MetaDiagnostic, field: &str) -> MetaDiagnostic {
    diagnostic.field = Some(match diagnostic.field.take() {
        Some(suffix) => format!("{field}.{suffix}"),
        None => field.to_string(),
    });
    diagnostic
}

impl MetaEditOperation {
    pub fn add(
        collection: MetaCollection,
        scope: Option<MetaScope>,
        inputs: Vec<MetaElementInput>,
    ) -> Result<Self, MetaDiagnostic> {
        validate_collection_scope(collection, &scope)?;
        if inputs.is_empty() {
            return Err(invalid_operation(
                "elements",
                "add elements must not be empty",
            ));
        }
        let elements = inputs
            .into_iter()
            .enumerate()
            .map(|(index, input)| {
                MetaElementDefinition::convert_at(collection, input, &format!("elements[{index}]"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        reject_duplicate_names(
            elements.iter().map(|element| element.name.as_str()),
            "elements",
        )?;
        Ok(Self::Add {
            collection,
            scope,
            elements,
        })
    }

    pub fn update(
        collection: MetaCollection,
        scope: Option<MetaScope>,
        inputs: Vec<MetaElementUpdateInput>,
    ) -> Result<Self, MetaDiagnostic> {
        validate_collection_scope(collection, &scope)?;
        if inputs.is_empty() {
            return Err(invalid_operation(
                "elements",
                "update elements must not be empty",
            ));
        }
        let elements = inputs
            .into_iter()
            .enumerate()
            .map(|(index, input)| {
                MetaElementUpdate::convert_at(collection, input, &format!("elements[{index}]"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        reject_duplicate_names(
            elements.iter().map(|element| element.name.as_str()),
            "elements",
        )?;
        Ok(Self::Update {
            collection,
            scope,
            elements,
        })
    }

    pub fn remove(
        collection: MetaCollection,
        scope: Option<MetaScope>,
        names: Vec<String>,
    ) -> Result<Self, MetaDiagnostic> {
        validate_collection_scope(collection, &scope)?;
        if names.is_empty() {
            return Err(invalid_operation("names", "remove names must not be empty"));
        }
        for (index, name) in names.iter().enumerate() {
            validate_name(name, &format!("names[{index}]"))?;
        }
        reject_duplicate_values(names.iter().map(String::as_str), "names")?;
        Ok(Self::Remove {
            collection,
            scope,
            names,
        })
    }

    pub fn add_predefined_items(
        mut elements: Vec<MetaPredefinedItemAdd>,
    ) -> Result<Self, MetaDiagnostic> {
        if elements.is_empty() {
            return Err(invalid_operation(
                "elements",
                "predefined item add elements must not be empty",
            ));
        }
        validate_predefined_ids(
            elements.iter().map(|element| element.id.as_str()),
            "elements",
        )?;
        for (index, element) in elements.iter().enumerate() {
            validate_name(&element.name, &format!("elements[{index}].name"))?;
            validate_predefined_fields_text(&element.fields, &format!("elements[{index}]"))?;
        }
        // Один канонический регистр UUID для каждого входа: и MCP-граница, и
        // внутренние вызовы пишут в файл и сравнивают no-op одинаково.
        for element in &mut elements {
            element.id = canonical_predefined_uuid(&element.id)
                .expect("validated predefined id stays canonical");
        }
        Ok(Self::AddPredefinedItems { elements })
    }

    pub fn update_predefined_items(
        mut elements: Vec<MetaPredefinedItemUpdate>,
    ) -> Result<Self, MetaDiagnostic> {
        if elements.is_empty() {
            return Err(invalid_operation(
                "elements",
                "predefined item update elements must not be empty",
            ));
        }
        validate_predefined_ids(
            elements.iter().map(|element| element.id.as_str()),
            "elements",
        )?;
        for (index, element) in elements.iter().enumerate() {
            if let Some(name) = &element.name {
                validate_name(name, &format!("elements[{index}].name"))?;
            }
            validate_predefined_fields_text(&element.fields, &format!("elements[{index}]"))?;
            if element.name.is_none() && element.fields.is_empty() {
                return Err(invalid_operation(
                    format!("elements[{index}]"),
                    "predefined item update requires at least one changed field",
                ));
            }
        }
        for element in &mut elements {
            element.id = canonical_predefined_uuid(&element.id)
                .expect("validated predefined id stays canonical");
        }
        Ok(Self::UpdatePredefinedItems { elements })
    }

    pub fn remove_predefined_items(mut ids: Vec<String>) -> Result<Self, MetaDiagnostic> {
        if ids.is_empty() {
            return Err(invalid_operation(
                "ids",
                "predefined item remove ids must not be empty",
            ));
        }
        validate_predefined_ids(ids.iter().map(String::as_str), "ids")?;
        for id in &mut ids {
            *id = canonical_predefined_uuid(id).expect("validated predefined id stays canonical");
        }
        Ok(Self::RemovePredefinedItems { ids })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn edit_relations(
        relation: MetaRelation,
        mode: RelationEditMode,
        targets: Vec<MetadataReference>,
    ) -> Result<Self, MetaDiagnostic> {
        Self::edit_relation_targets(
            relation,
            mode,
            targets
                .into_iter()
                .map(MetaRelationTarget::Object)
                .collect(),
        )
    }

    pub fn edit_relation_targets(
        relation: MetaRelation,
        mode: RelationEditMode,
        targets: Vec<MetaRelationTarget>,
    ) -> Result<Self, MetaDiagnostic> {
        validate_relation_edit_shape(relation, &targets)?;
        Ok(Self::EditRelations {
            relation,
            mode,
            targets,
        })
    }

    #[cfg(test)]
    pub fn validate_targets(&self, existing_names: &HashSet<String>) -> Result<(), MetaDiagnostic> {
        let existing_keys = existing_names
            .iter()
            .map(|name| metadata_name_key(name))
            .collect::<HashSet<_>>();
        match self {
            Self::AddHelp { .. } => {}
            Self::Add { elements, .. } => {
                for (index, element) in elements.iter().enumerate() {
                    if existing_keys.contains(&metadata_name_key(&element.name)) {
                        return Err(MetaDiagnostic::error(
                            MetaDiagnosticCode::AlreadyExists,
                            format!("element `{}` already exists", element.name),
                        )
                        .with_field(format!("elements[{index}].name")));
                    }
                }
            }
            Self::Update { elements, .. } => {
                for (index, element) in elements.iter().enumerate() {
                    if !existing_keys.contains(&metadata_name_key(&element.name)) {
                        return Err(missing_target(
                            &element.name,
                            format!("elements[{index}].name"),
                        ));
                    }
                }

                let mut final_names = existing_keys;
                for element in elements {
                    final_names.remove(&metadata_name_key(&element.name));
                }
                for (index, element) in elements.iter().enumerate() {
                    let final_name = element.new_name.as_ref().unwrap_or(&element.name);
                    if !final_names.insert(metadata_name_key(final_name)) {
                        return Err(MetaDiagnostic::error(
                            MetaDiagnosticCode::AlreadyExists,
                            format!("element `{final_name}` already exists after update"),
                        )
                        .with_field(format!("elements[{index}].newName")));
                    }
                }
            }
            Self::Copy { name, new_name, .. } => {
                if !existing_keys.contains(&metadata_name_key(name)) {
                    return Err(missing_target(name, "name".to_string()));
                }
                if existing_keys.contains(&metadata_name_key(new_name)) {
                    return Err(MetaDiagnostic::error(
                        MetaDiagnosticCode::AlreadyExists,
                        format!("element `{new_name}` already exists"),
                    )
                    .with_field("newName"));
                }
            }
            Self::Remove { names, .. } => {
                for (index, name) in names.iter().enumerate() {
                    if !existing_keys.contains(&metadata_name_key(name)) {
                        return Err(missing_target(name, format!("names[{index}]")));
                    }
                }
            }
            Self::SetOwnerFillingValue { .. }
            | Self::SetProperties { .. }
            | Self::EditRelations { .. } => {}
            Self::AddPredefinedItems { .. }
            | Self::UpdatePredefinedItems { .. }
            | Self::RemovePredefinedItems { .. } => {}
        }
        Ok(())
    }
}

/// Перевод строки в тексте XML-атрибута нормализуется парсером в пробел, а в
/// текстовом узле CR превращается в LF; Конфигуратор многострочных значений в
/// Predefined.xml не пишет. Разрыв строки поэтому отклоняется на входе, а не
/// молча искажается при записи или чтении.
fn validate_predefined_single_line(value: &str, field: String) -> Result<(), MetaDiagnostic> {
    if value.contains(['\r', '\n']) {
        return Err(invalid_operation(
            field,
            "predefined item text must not contain line breaks",
        ));
    }
    Ok(())
}

fn validate_predefined_fields_text(
    fields: &MetaPredefinedFields,
    prefix: &str,
) -> Result<(), MetaDiagnostic> {
    if let Some(code) = &fields.code {
        validate_predefined_single_line(code, format!("{prefix}.code"))?;
    }
    if let Some(description) = &fields.description {
        validate_predefined_single_line(description, format!("{prefix}.description"))?;
    }
    if let Some(order) = &fields.order {
        validate_predefined_single_line(order, format!("{prefix}.order"))?;
    }
    if let Some(flags) = &fields.accounting_flags {
        for name in flags.keys() {
            validate_predefined_single_line(name, format!("{prefix}.accountingFlags"))?;
        }
    }
    if let Some(dimensions) = &fields.ext_dimension_types {
        for (index, dimension) in dimensions.iter().enumerate() {
            validate_predefined_single_line(
                &dimension.name,
                format!("{prefix}.extDimensionTypes[{index}].name"),
            )?;
            if let Some(flags) = &dimension.accounting_flags {
                for name in flags.keys() {
                    validate_predefined_single_line(
                        name,
                        format!("{prefix}.extDimensionTypes[{index}].accountingFlags"),
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn validate_predefined_ids<'a>(
    ids: impl Iterator<Item = &'a str>,
    field: &str,
) -> Result<(), MetaDiagnostic> {
    let mut seen = HashSet::new();
    for (index, id) in ids.enumerate() {
        let canonical = canonical_predefined_uuid(id).ok_or_else(|| {
            invalid_operation(
                if field == "ids" {
                    format!("ids[{index}]")
                } else {
                    format!("elements[{index}].id")
                },
                "predefined item id must be a UUID",
            )
        })?;
        if !seen.insert(canonical) {
            return Err(invalid_operation(
                if field == "ids" {
                    format!("ids[{index}]")
                } else {
                    format!("elements[{index}].id")
                },
                "predefined item id is duplicated",
            ));
        }
    }
    Ok(())
}

/// Parse the one UUID spelling published by the predefinedItems schema.
///
/// `uuid::Uuid::parse_str` deliberately accepts compact and braced spellings,
/// while the MCP contract accepts only the canonical 8-4-4-4-12 lexeme. Keep
/// parser, domain validation and Platform XML validation on the same boundary.
pub fn canonical_predefined_uuid(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    if bytes.len() != 36
        || [8, 13, 18, 23]
            .into_iter()
            .any(|index| bytes[index] != b'-')
        || bytes
            .iter()
            .enumerate()
            .any(|(index, byte)| !matches!(index, 8 | 13 | 18 | 23) && !byte.is_ascii_hexdigit())
    {
        return None;
    }
    uuid::Uuid::parse_str(value)
        .ok()
        .map(|value| value.to_string())
}

fn reject_duplicate_names<'a>(
    names: impl Iterator<Item = &'a str>,
    field: &str,
) -> Result<(), MetaDiagnostic> {
    let mut seen = HashSet::new();
    for (index, name) in names.enumerate() {
        if !seen.insert(metadata_name_key(name)) {
            return Err(invalid_operation(
                format!("{field}[{index}].name"),
                "element name is duplicated",
            ));
        }
    }
    Ok(())
}

fn reject_duplicate_values<'a>(
    values: impl Iterator<Item = &'a str>,
    field: &str,
) -> Result<(), MetaDiagnostic> {
    let mut seen = HashSet::new();
    for (index, value) in values.enumerate() {
        if !seen.insert(metadata_name_key(value)) {
            return Err(invalid_operation(
                format!("{field}[{index}]"),
                "value is duplicated",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
fn missing_target(name: &str, field: impl Into<String>) -> MetaDiagnostic {
    MetaDiagnostic::error(
        MetaDiagnosticCode::TargetNotFound,
        format!("element `{name}` was not found"),
    )
    .with_field(field)
}

fn invalid_operation(field: impl Into<String>, message: impl Into<String>) -> MetaDiagnostic {
    MetaDiagnostic::error(MetaDiagnosticCode::InvalidArguments, message).with_field(field)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EventSourceClass;
    use crate::MetaDiagnosticCode;
    use std::collections::{BTreeMap, HashSet};

    fn predefined_fields_with(field: &str) -> MetaPredefinedFields {
        let mut fields = MetaPredefinedFields::default();
        match field {
            "isFolder" => fields.is_folder = Some(true),
            "type" => {
                fields.r#type = Some(
                    MetadataType::new(vec![MetadataTypeVariant::Boolean])
                        .expect("boolean is a valid metadata type"),
                );
            }
            "accountType" => fields.account_type = Some(MetaPredefinedAccountType::Active),
            "offBalance" => fields.off_balance = Some(true),
            "order" => fields.order = Some("10".to_string()),
            "accountingFlags" => {
                fields.accounting_flags = Some(BTreeMap::from([("Tax".to_string(), true)]));
            }
            "extDimensionTypes" => {
                fields.ext_dimension_types = Some(vec![MetaPredefinedExtDimensionType {
                    name: "Kinds".to_string(),
                    turnover: Some(true),
                    accounting_flags: None,
                }]);
            }
            "actionPeriodIsBase" => fields.action_period_is_base = Some(true),
            other => panic!("unknown predefined field fixture `{other}`"),
        }
        fields
    }

    #[test]
    fn predefined_text_fields_reject_line_breaks_before_any_write() {
        for (label, mutate) in [
            (
                "code",
                &(|fields: &mut MetaPredefinedFields| {
                    fields.code = Some("01\n02".to_string());
                }) as &dyn Fn(&mut MetaPredefinedFields),
            ),
            ("description", &|fields| {
                fields.description = Some("A\rB".to_string());
            }),
            ("order", &|fields| {
                fields.order = Some(" 01\r\n".to_string());
            }),
            ("accountingFlags", &|fields| {
                fields.accounting_flags = Some(BTreeMap::from([("Tax\nFree".to_string(), true)]));
            }),
            ("extDimensionTypes", &|fields| {
                fields.ext_dimension_types = Some(vec![MetaPredefinedExtDimensionType {
                    name: "Debit\nCredit".to_string(),
                    turnover: None,
                    accounting_flags: None,
                }]);
            }),
        ] {
            let mut fields = MetaPredefinedFields::default();
            mutate(&mut fields);
            let failure = MetaEditOperation::add_predefined_items(vec![MetaPredefinedItemAdd {
                id: "a7d2e6fc-3824-4b56-b4be-ae6be4944c0e".to_string(),
                name: "Main".to_string(),
                fields: fields.clone(),
            }])
            .expect_err(label);
            assert_eq!(
                failure.code,
                MetaDiagnosticCode::InvalidArguments,
                "{label}"
            );

            let failure =
                MetaEditOperation::update_predefined_items(vec![MetaPredefinedItemUpdate {
                    id: "a7d2e6fc-3824-4b56-b4be-ae6be4944c0e".to_string(),
                    name: None,
                    fields,
                }])
                .expect_err(label);
            assert_eq!(
                failure.code,
                MetaDiagnosticCode::InvalidArguments,
                "{label}"
            );
        }
    }

    #[test]
    fn predefined_constructors_canonicalize_uuid_case_for_every_entry_point() {
        let upper = "A7D2E6FC-3824-4B56-B4BE-AE6BE4944C0E";
        let canonical = "a7d2e6fc-3824-4b56-b4be-ae6be4944c0e";

        let MetaEditOperation::AddPredefinedItems { elements } =
            MetaEditOperation::add_predefined_items(vec![MetaPredefinedItemAdd {
                id: upper.to_string(),
                name: "Main".to_string(),
                fields: MetaPredefinedFields::default(),
            }])
            .unwrap()
        else {
            panic!("add constructor must build the add variant");
        };
        assert_eq!(elements[0].id, canonical);

        let MetaEditOperation::UpdatePredefinedItems { elements } =
            MetaEditOperation::update_predefined_items(vec![MetaPredefinedItemUpdate {
                id: upper.to_string(),
                name: Some("Main".to_string()),
                fields: MetaPredefinedFields::default(),
            }])
            .unwrap()
        else {
            panic!("update constructor must build the update variant");
        };
        assert_eq!(elements[0].id, canonical);

        let MetaEditOperation::RemovePredefinedItems { ids } =
            MetaEditOperation::remove_predefined_items(vec![upper.to_string()]).unwrap()
        else {
            panic!("remove constructor must build the remove variant");
        };
        assert_eq!(ids[0], canonical);
    }

    #[test]
    fn public_operation_vocabulary_is_owned_by_closed_domain_registries() {
        assert_eq!(
            MetaCollection::ALL
                .iter()
                .copied()
                .map(MetaCollection::as_str)
                .collect::<Vec<_>>(),
            [
                "attributes",
                "tabularSections",
                "dimensions",
                "resources",
                "enumValues",
                "columns",
                "forms",
                "templates",
                "commands",
                "predefinedItems",
            ]
        );
        assert_eq!(
            MetaRelation::ALL
                .iter()
                .copied()
                .map(MetaRelation::as_str)
                .collect::<Vec<_>>(),
            [
                "owners",
                "registerRecords",
                "basedOn",
                "inputByString",
                "source",
            ]
        );
        assert_eq!(
            RelationEditMode::ALL
                .iter()
                .copied()
                .map(RelationEditMode::as_str)
                .collect::<Vec<_>>(),
            ["add", "remove", "replace"]
        );
        assert_eq!(
            MetaEditOperationTag::ALL
                .iter()
                .copied()
                .map(MetaEditOperationTag::as_str)
                .collect::<Vec<_>>(),
            [
                "setProperties",
                "add",
                "update",
                "remove",
                "editRelations",
                "addHelp"
            ]
        );

        assert_eq!(
            MetaCollection::parse("attributes"),
            Ok(MetaCollection::Attributes)
        );
        assert_eq!(MetaRelation::parse("owners"), Ok(MetaRelation::Owners));
        assert_eq!(
            RelationEditMode::parse("replace"),
            Ok(RelationEditMode::Replace)
        );
        assert_eq!(
            MetaEditOperationTag::parse("setProperties"),
            Ok(MetaEditOperationTag::SetProperties)
        );
        for diagnostic in [
            MetaCollection::parse("attribute").unwrap_err(),
            MetaRelation::parse("owner").unwrap_err(),
            RelationEditMode::parse("set").unwrap_err(),
            MetaEditOperationTag::parse("patch").unwrap_err(),
        ] {
            assert_eq!(diagnostic.code, MetaDiagnosticCode::InvalidArguments);
        }
    }

    #[test]
    fn predefined_capability_matrix_rejects_every_foreign_owner_field() {
        let cases: &[(MetadataKind, &[&str])] = &[
            (
                MetadataKind::Catalog,
                &[
                    "type",
                    "accountType",
                    "offBalance",
                    "order",
                    "accountingFlags",
                    "extDimensionTypes",
                    "actionPeriodIsBase",
                ],
            ),
            (
                MetadataKind::ChartOfCharacteristicTypes,
                &[
                    "accountType",
                    "offBalance",
                    "order",
                    "accountingFlags",
                    "extDimensionTypes",
                    "actionPeriodIsBase",
                ],
            ),
            (
                MetadataKind::ChartOfAccounts,
                &["isFolder", "type", "actionPeriodIsBase"],
            ),
            (
                MetadataKind::ChartOfCalculationTypes,
                &[
                    "isFolder",
                    "type",
                    "accountType",
                    "offBalance",
                    "order",
                    "accountingFlags",
                    "extDimensionTypes",
                ],
            ),
        ];

        for &(owner_kind, unsupported_fields) in cases {
            for &field in unsupported_fields {
                let diagnostic = validate_predefined_fields(
                    owner_kind,
                    &predefined_fields_with(field),
                    "elements[3]",
                )
                .unwrap_err();
                assert_eq!(diagnostic.code, MetaDiagnosticCode::UnsupportedKind);
                assert_eq!(
                    diagnostic.field.as_deref(),
                    Some(format!("elements[3].{field}").as_str())
                );
                assert_eq!(
                    diagnostic.message,
                    format!(
                        "predefined item field `{field}` is not supported for {}",
                        owner_kind.as_str()
                    )
                );
            }
        }
    }

    #[test]
    fn predefined_ids_reject_case_only_uuid_duplicates() {
        let diagnostic = validate_predefined_ids(
            [
                "a7d2e6fc-3824-4b56-b4be-ae6be4944c0e",
                "A7D2E6FC-3824-4B56-B4BE-AE6BE4944C0E",
            ]
            .into_iter(),
            "elements",
        )
        .unwrap_err();

        assert_eq!(diagnostic.code, MetaDiagnosticCode::InvalidArguments);
        assert_eq!(diagnostic.field.as_deref(), Some("elements[1].id"));
        assert_eq!(diagnostic.message, "predefined item id is duplicated");
    }

    #[test]
    fn relation_capability_registry_correlates_owner_and_target_profiles() {
        use MetadataKind::*;

        let relation_names = |kind| {
            metadata_relation_specs(kind)
                .iter()
                .map(|spec| spec.relation.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            relation_names(Catalog),
            ["owners", "basedOn", "inputByString"]
        );
        assert_eq!(
            relation_names(Document),
            ["registerRecords", "basedOn", "inputByString"]
        );
        for kind in [
            ChartOfAccounts,
            ChartOfCharacteristicTypes,
            ChartOfCalculationTypes,
            BusinessProcess,
            Task,
            ExchangePlan,
        ] {
            assert_eq!(relation_names(kind), ["basedOn", "inputByString"]);
        }
        for kind in [
            Enum,
            Constant,
            InformationRegister,
            AccumulationRegister,
            AccountingRegister,
            CalculationRegister,
            DocumentJournal,
            Report,
            DataProcessor,
            CommonModule,
            ScheduledJob,
            HTTPService,
            WebService,
            DefinedType,
        ] {
            assert!(
                metadata_relation_specs(kind).is_empty(),
                "{}",
                kind.as_str()
            );
        }

        assert_eq!(
            relation_names(EventSubscription),
            ["source"],
            "EventSubscription owns the typed source relation"
        );

        assert_eq!(
            metadata_relation_spec(Catalog, MetaRelation::Owners)
                .unwrap()
                .target_policy,
            MetaRelationTargetPolicy::MetadataKinds(&[Catalog])
        );
        assert_eq!(
            metadata_relation_spec(Document, MetaRelation::RegisterRecords)
                .unwrap()
                .target_policy,
            MetaRelationTargetPolicy::MetadataKinds(&[
                InformationRegister,
                AccumulationRegister,
                AccountingRegister,
                CalculationRegister,
            ])
        );
        assert_eq!(
            metadata_relation_spec(Task, MetaRelation::BasedOn)
                .unwrap()
                .target_policy,
            MetaRelationTargetPolicy::MetadataKinds(&[
                Catalog,
                Document,
                ChartOfCharacteristicTypes,
                ChartOfAccounts,
                ChartOfCalculationTypes,
                ExchangePlan,
                BusinessProcess,
                Task,
            ])
        );
        assert_eq!(
            metadata_relation_spec(Task, MetaRelation::InputByString)
                .unwrap()
                .target_policy,
            MetaRelationTargetPolicy::SameOwnerField
        );
        assert_eq!(
            metadata_relation_spec(EventSubscription, MetaRelation::Source)
                .unwrap()
                .target_policy,
            MetaRelationTargetPolicy::EventSources
        );
    }

    #[test]
    fn event_source_relation_accepts_nonempty_add_remove_and_replace() {
        for mode in RelationEditMode::ALL {
            assert!(MetaEditOperation::edit_relation_targets(
                MetaRelation::Source,
                *mode,
                Vec::new()
            )
            .is_err());
            assert!(MetaEditOperation::edit_relation_targets(
                MetaRelation::Source,
                *mode,
                vec![MetaRelationTarget::EventSource(MetaEventSource::Family {
                    source_class: EventSourceClass::CatalogObject,
                })],
            )
            .is_ok());
        }
        assert!(MetaEditOperation::edit_relation_targets(
            MetaRelation::Owners,
            RelationEditMode::Replace,
            Vec::new(),
        )
        .is_err());
    }

    #[test]
    fn event_source_set_rejects_duplicate_logical_identities() {
        let address = MetadataAddress::parse_logical("Catalog.Items").unwrap();
        let duplicate = MetaEditOperation::edit_relation_targets(
            MetaRelation::Source,
            RelationEditMode::Replace,
            vec![
                MetaRelationTarget::EventSource(MetaEventSource::Object {
                    metadata_path: address.clone(),
                }),
                MetaRelationTarget::EventSource(MetaEventSource::Object {
                    metadata_path: address,
                }),
            ],
        )
        .unwrap_err();
        assert_eq!(duplicate.field.as_deref(), Some("targets[1]"));
    }

    #[test]
    fn event_source_profile_correlates_kind_and_metadata_path() {
        let owner = MetadataAddress::parse_logical("EventSubscription.Notify").unwrap();
        let source = |source| MetaRelationTarget::EventSource(source);
        let address =
            |path: &str| -> MetadataAddress { MetadataAddress::parse_logical(path).unwrap() };

        for event_source in [
            MetaEventSource::Object {
                metadata_path: address("Report.Sales"),
            },
            MetaEventSource::Manager {
                metadata_path: address("Constant.Setting"),
                source_class: Some(EventSourceClass::ConstantValueManager),
            },
            MetaEventSource::RecordSet {
                metadata_path: address("InformationRegister.Facts"),
            },
            MetaEventSource::DefinedType {
                metadata_path: address("DefinedType.Identifier"),
            },
            MetaEventSource::Family {
                source_class: EventSourceClass::CatalogObject,
            },
        ] {
            assert!(validate_metadata_relation_target_profile(
                MetadataKind::EventSubscription,
                &owner,
                MetaRelation::Source,
                &source(event_source),
            )
            .is_ok());
        }

        for event_source in [
            MetaEventSource::Object {
                metadata_path: address("Constant.Setting"),
            },
            MetaEventSource::Manager {
                metadata_path: address("CommonModule.Utility"),
                source_class: None,
            },
            MetaEventSource::RecordSet {
                metadata_path: address("Catalog.Items"),
            },
            MetaEventSource::DefinedType {
                metadata_path: address("Catalog.Items"),
            },
        ] {
            assert!(validate_metadata_relation_target_profile(
                MetadataKind::EventSubscription,
                &owner,
                MetaRelation::Source,
                &source(event_source),
            )
            .is_err());
        }

        for invalid_name in ["Bad Name", "1Bad", "Bad:Name", "Bad-Name"] {
            let invalid_path = format!("Catalog.{invalid_name}");
            let event_source = MetaEventSource::Object {
                metadata_path: address(&invalid_path),
            };
            let error = validate_metadata_relation_target_profile(
                MetadataKind::EventSubscription,
                &owner,
                MetaRelation::Source,
                &source(event_source),
            )
            .unwrap_err();
            assert!(error.message.contains("1C identifier"), "{error:?}");
        }
    }

    #[test]
    fn relation_capability_validation_rejects_cross_kind_and_cross_owner_targets() {
        let catalog = MetadataAddress::parse_logical("Catalog.Items").unwrap();
        let document = MetadataAddress::parse_logical("Document.Order").unwrap();
        let object_target = |path: &str| {
            MetaRelationTarget::Object(MetadataReference {
                metadata_path: MetadataAddress::parse_logical(path).unwrap(),
            })
        };

        assert!(validate_metadata_relation_target_profile(
            MetadataKind::Catalog,
            &catalog,
            MetaRelation::Owners,
            &object_target("Catalog.Parent"),
        )
        .is_ok());
        assert!(validate_metadata_relation_target_profile(
            MetadataKind::Catalog,
            &catalog,
            MetaRelation::Owners,
            &object_target("Document.Parent"),
        )
        .is_err());
        assert!(validate_metadata_relation_target_profile(
            MetadataKind::Document,
            &document,
            MetaRelation::RegisterRecords,
            &object_target("InformationRegister.Facts"),
        )
        .is_ok());
        assert!(validate_metadata_relation_target_profile(
            MetadataKind::Document,
            &document,
            MetaRelation::RegisterRecords,
            &object_target("Catalog.Items"),
        )
        .is_err());
        for based_on in [
            "Catalog.Items",
            "Document.Quote",
            "ChartOfCharacteristicTypes.Properties",
            "ChartOfAccounts.Main",
            "ChartOfCalculationTypes.Accruals",
            "ExchangePlan.Distributed",
            "BusinessProcess.Approval",
            "Task.Review",
        ] {
            assert!(
                validate_metadata_relation_target_profile(
                    MetadataKind::Document,
                    &document,
                    MetaRelation::BasedOn,
                    &object_target(based_on),
                )
                .is_ok(),
                "{based_on}"
            );
        }
        assert!(validate_metadata_relation_target_profile(
            MetadataKind::Document,
            &document,
            MetaRelation::BasedOn,
            &object_target("CommonModule.Utility"),
        )
        .is_err());

        let own_field = MetaRelationTarget::Field(
            MetadataFieldPath::parse("Document.Order.StandardAttribute.Number").unwrap(),
        );
        let foreign_field = MetaRelationTarget::Field(
            MetadataFieldPath::parse("Document.Quote.StandardAttribute.Number").unwrap(),
        );
        assert!(validate_metadata_relation_target_profile(
            MetadataKind::Document,
            &document,
            MetaRelation::InputByString,
            &own_field,
        )
        .is_ok());
        assert!(validate_metadata_relation_target_profile(
            MetadataKind::Document,
            &document,
            MetaRelation::InputByString,
            &foreign_field,
        )
        .is_err());
        assert!(validate_metadata_relation_target_profile(
            MetadataKind::Enum,
            &MetadataAddress::parse_logical("Enum.State",).unwrap(),
            MetaRelation::BasedOn,
            &object_target("Enum.Other"),
        )
        .is_err());
    }

    #[test]
    fn platform_tabular_name_cases_match_validation() {
        let manifest: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/platform_8_3_27/tabular_standard_names/manifest.json"
        ))
        .unwrap();
        for case in manifest["cases"].as_array().unwrap() {
            let kind = MetadataKind::parse(case["owner"].as_str().unwrap()).unwrap();
            let owner =
                MetadataAddress::parse_logical(&format!("{}.Items", kind.as_str())).unwrap();
            let scope = (case["scope"] == "tabularSection").then(|| MetaScope {
                tabular_section: "Lines".into(),
            });
            let op = MetaEditOperation::add(
                MetaCollection::Attributes,
                scope,
                vec![MetaElementInput::named(case["name"].as_str().unwrap())],
            )
            .unwrap();
            assert_eq!(
                validate_metadata_operation_capabilities(kind, &owner, &op).is_ok(),
                case["returncode"] == 0,
                "{}",
                case["id"]
            );
        }
    }

    /// rule: INV.SOURCE.METADATA-MUTATION-VALIDITY
    #[test]
    fn tabular_standard_attribute_names_are_rejected_by_all_name_constructors() {
        let owner = MetadataAddress::parse_logical("Catalog.Items").unwrap();
        for name in ["НомерСтроки", "LineNumber", "нОмЕрСтРоКи", "linenumber"]
        {
            let scope = Some(MetaScope {
                tabular_section: "Lines".into(),
            });
            for (operation, path) in [
                (
                    MetaEditOperation::add(
                        MetaCollection::Attributes,
                        scope.clone(),
                        vec![MetaElementInput::named(name)],
                    )
                    .unwrap(),
                    "elements[0].name",
                ),
                (
                    MetaEditOperation::Copy {
                        collection: MetaCollection::Attributes,
                        scope: scope.clone(),
                        name: "Source".into(),
                        new_name: name.into(),
                    },
                    "values.name",
                ),
                (
                    MetaEditOperation::update(
                        MetaCollection::Attributes,
                        scope,
                        vec![MetaElementUpdateInput {
                            name: "Source".into(),
                            new_name: Some(name.into()),
                            ..Default::default()
                        }],
                    )
                    .unwrap(),
                    "elements[0].newName",
                ),
            ] {
                let error = validate_metadata_operation_capabilities(
                    MetadataKind::Catalog,
                    &owner,
                    &operation,
                )
                .unwrap_err();
                assert_eq!(error.code, MetaDiagnosticCode::InvalidArguments);
                assert_eq!(error.field.as_deref(), Some(path));
                assert!(error.message.contains("LineNumber"), "{error:?}");
            }
            let nested = MetaEditOperation::add(
                MetaCollection::TabularSections,
                None,
                vec![MetaElementInput {
                    name: "NewLines".into(),
                    attributes: Some(vec![MetaElementInput::named(name)]),
                    ..Default::default()
                }],
            )
            .unwrap();
            for (kind, path) in [
                (MetadataKind::Catalog, "Catalog.Items"),
                (MetadataKind::Document, "Document.Order"),
            ] {
                let owner = MetadataAddress::parse_logical(path).unwrap();
                let error =
                    validate_metadata_operation_capabilities(kind, &owner, &nested).unwrap_err();
                assert_eq!(error.code, MetaDiagnosticCode::InvalidArguments);
                assert_eq!(
                    error.field.as_deref(),
                    Some("elements[0].attributes[0].name")
                );
            }
            let header = MetaEditOperation::add(
                MetaCollection::Attributes,
                None,
                vec![MetaElementInput::named(name)],
            )
            .unwrap();
            assert!(validate_metadata_operation_capabilities(
                MetadataKind::Catalog,
                &owner,
                &header
            )
            .is_ok());
        }
        let ordinary = MetaEditOperation::add(
            MetaCollection::Attributes,
            Some(MetaScope {
                tabular_section: "Lines".into(),
            }),
            vec![MetaElementInput::named("LineNumberText")],
        )
        .unwrap();
        assert!(
            validate_metadata_operation_capabilities(MetadataKind::Catalog, &owner, &ordinary)
                .is_ok()
        );
    }

    #[test]
    fn fill_value_capability_registry_is_owner_collection_and_scope_specific() {
        use MetaCollection::*;
        use MetaElementScope::*;
        use MetadataKind::*;

        for kind in [
            Catalog,
            Document,
            InformationRegister,
            BusinessProcess,
            Task,
            ExchangePlan,
        ] {
            assert!(metadata_fill_value_is_allowed(kind, Attributes, TopLevel));
        }
        for kind in [
            ChartOfAccounts,
            ChartOfCharacteristicTypes,
            ChartOfCalculationTypes,
            AccumulationRegister,
            AccountingRegister,
            CalculationRegister,
            Report,
            DataProcessor,
        ] {
            assert!(!metadata_fill_value_is_allowed(kind, Attributes, TopLevel));
        }
        for kind in MetadataKind::ALL {
            assert_eq!(
                metadata_fill_value_is_allowed(*kind, Attributes, TabularSection),
                matches!(kind, Report | DataProcessor),
                "{}",
                kind.as_str()
            );
            assert_eq!(
                metadata_fill_value_is_allowed(*kind, Dimensions, TopLevel),
                *kind == InformationRegister,
                "{} dimensions",
                kind.as_str()
            );
            assert_eq!(
                metadata_fill_value_is_allowed(*kind, Resources, TopLevel),
                *kind == InformationRegister,
                "{} resources",
                kind.as_str()
            );
        }
    }

    #[test]
    fn typed_value_profile_registry_and_context_rules_are_closed() {
        use MetadataKind::*;

        assert_eq!(
            metadata_reference_type_kinds(),
            &[
                Catalog,
                Document,
                Enum,
                ChartOfAccounts,
                ChartOfCharacteristicTypes,
                ChartOfCalculationTypes,
                BusinessProcess,
                Task,
                ExchangePlan,
            ]
        );

        let fill = MetaFillValue::Boolean(true);
        let error = validate_metadata_element_value_profile(
            None,
            Some(&fill),
            MetaValueProfileContext::NewElement,
        )
        .unwrap_err();
        assert_eq!(error.field.as_deref(), Some("fillValue"));
        assert!(validate_metadata_element_value_profile(
            None,
            Some(&fill),
            MetaValueProfileContext::Patch,
        )
        .is_ok());
        let error = validate_metadata_element_value_profile(
            None,
            Some(&MetaFillValue::Number("1e3".into())),
            MetaValueProfileContext::Patch,
        )
        .unwrap_err();
        assert_eq!(error.field.as_deref(), Some("fillValue"));

        let string_type = MetadataType::new(vec![MetadataTypeVariant::String {
            length: 3,
            allowed_length: crate::StringLengthMode::Variable,
        }])
        .unwrap();
        let error = validate_metadata_element_value_profile(
            Some(&string_type),
            Some(&MetaFillValue::String("LONG".into())),
            MetaValueProfileContext::NewElement,
        )
        .unwrap_err();
        assert_eq!(error.field.as_deref(), Some("fillValue"));

        let address = |value| MetadataAddress::parse_logical(value).unwrap();
        for (variant, field) in [
            (
                MetadataTypeVariant::Reference {
                    metadata_path: address("Report.Sales"),
                },
                "type.variants[0].metadataPath",
            ),
            (
                MetadataTypeVariant::DefinedType {
                    metadata_path: address("Catalog.Items"),
                },
                "type.variants[0].metadataPath",
            ),
        ] {
            let metadata_type = MetadataType::new(vec![variant]).unwrap();
            let error = validate_metadata_element_value_profile(
                Some(&metadata_type),
                None,
                MetaValueProfileContext::Patch,
            )
            .unwrap_err();
            assert_eq!(error.field.as_deref(), Some(field));
        }
    }

    #[test]
    fn xs_datetime_timezone_stops_at_exactly_fourteen_hours() {
        for timezone in ["+13:59", "-13:59", "+14:00", "-14:00"] {
            assert!(
                metadata_xs_datetime_is_valid(&format!("2026-01-01T12:00:00{timezone}")),
                "valid XSD timezone was rejected: {timezone}"
            );
        }
        for timezone in ["+14:01", "-14:01", "+14:59", "-14:59"] {
            assert!(
                !metadata_xs_datetime_is_valid(&format!("2026-01-01T12:00:00{timezone}")),
                "timezone beyond the XSD boundary was accepted: {timezone}"
            );
        }
    }

    #[test]
    fn xs_datetime_rejects_non_ascii_without_panicking() {
        assert!(!metadata_xs_datetime_is_valid("2026-01-01T12:00:00Ω12345"));
    }

    #[test]
    fn position_requires_exactly_one_anchor() {
        assert!(MetaPosition::new(None, None).is_err());
        assert!(MetaPosition::new(Some("A".into()), Some("B".into())).is_err());
        assert!(MetaPosition::new(Some("A".into()), None).is_ok());
        assert!(MetaPosition::new(None, Some("B".into())).is_ok());
    }

    #[test]
    fn only_attributes_allow_a_tabular_section_scope() {
        let scope = Some(MetaScope {
            tabular_section: "Lines".into(),
        });
        assert!(validate_collection_scope(MetaCollection::Attributes, &scope).is_ok());
        assert!(validate_collection_scope(MetaCollection::Attributes, &None).is_ok());
        for collection in [
            MetaCollection::TabularSections,
            MetaCollection::Dimensions,
            MetaCollection::Resources,
            MetaCollection::EnumValues,
            MetaCollection::Columns,
            MetaCollection::Forms,
            MetaCollection::Templates,
            MetaCollection::Commands,
        ] {
            assert!(validate_collection_scope(collection, &scope).is_err());
        }
    }

    #[test]
    fn nested_attributes_are_legal_only_on_new_tabular_sections() {
        let nested = vec![MetaElementInput::named("Quantity")];
        assert!(MetaElementDefinition::convert(
            MetaCollection::TabularSections,
            MetaElementInput {
                name: "Lines".into(),
                attributes: Some(nested.clone()),
                ..MetaElementInput::default()
            },
        )
        .is_ok());
        assert!(MetaElementDefinition::convert(
            MetaCollection::Attributes,
            MetaElementInput {
                name: "Item".into(),
                attributes: Some(nested),
                ..MetaElementInput::default()
            },
        )
        .is_err());
    }

    #[test]
    fn new_tabular_section_rejects_duplicate_nested_attribute_names() {
        let result = MetaEditOperation::add(
            MetaCollection::TabularSections,
            None,
            vec![MetaElementInput {
                name: "Lines".into(),
                attributes: Some(vec![
                    MetaElementInput::named("Quantity"),
                    MetaElementInput::named("Quantity"),
                ]),
                ..MetaElementInput::default()
            }],
        );

        assert_eq!(
            result.unwrap_err().code,
            MetaDiagnosticCode::InvalidArguments
        );
    }

    #[test]
    fn element_names_must_be_valid_1c_identifiers_at_every_depth() {
        let nested = MetaEditOperation::add(
            MetaCollection::TabularSections,
            None,
            vec![MetaElementInput {
                name: "Lines".into(),
                attributes: Some(vec![MetaElementInput::named("Товар Цена")]),
                ..MetaElementInput::default()
            }],
        )
        .unwrap_err();
        assert_eq!(nested.code, MetaDiagnosticCode::InvalidArguments);
        assert_eq!(
            nested.field.as_deref(),
            Some("elements[0].attributes[0].name")
        );

        let rename = MetaEditOperation::update(
            MetaCollection::Attributes,
            None,
            vec![MetaElementUpdateInput {
                name: "Товар".into(),
                new_name: Some("1Товар".into()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap_err();
        assert_eq!(rename.code, MetaDiagnosticCode::InvalidArguments);
        assert_eq!(rename.field.as_deref(), Some("elements[0].newName"));
    }

    #[test]
    fn add_rejects_duplicates_while_update_and_remove_reject_missing_targets() {
        let existing = HashSet::from(["Existing".to_string()]);
        let add = MetaEditOperation::add(
            MetaCollection::Attributes,
            None,
            vec![MetaElementInput::named("Existing")],
        )
        .unwrap();
        assert_eq!(
            add.validate_targets(&existing).unwrap_err().code,
            MetaDiagnosticCode::AlreadyExists
        );

        let update = MetaEditOperation::update(
            MetaCollection::Attributes,
            None,
            vec![MetaElementUpdateInput {
                name: "Missing".into(),
                new_name: Some("Renamed".into()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap();
        assert_eq!(
            update.validate_targets(&existing).unwrap_err().code,
            MetaDiagnosticCode::TargetNotFound
        );

        let remove =
            MetaEditOperation::remove(MetaCollection::Attributes, None, vec!["Missing".into()])
                .unwrap();
        assert_eq!(
            remove.validate_targets(&existing).unwrap_err().code,
            MetaDiagnosticCode::TargetNotFound
        );
    }

    #[test]
    fn target_validation_matches_metadata_names_case_insensitively() {
        let existing = HashSet::from(["Товар".to_string()]);
        let duplicate = MetaEditOperation::add(
            MetaCollection::Attributes,
            None,
            vec![MetaElementInput::named("товар")],
        )
        .unwrap()
        .validate_targets(&existing)
        .unwrap_err();
        assert_eq!(duplicate.code, MetaDiagnosticCode::AlreadyExists);

        let update = MetaEditOperation::update(
            MetaCollection::Attributes,
            None,
            vec![MetaElementUpdateInput {
                name: "тОвАр".into(),
                comment: Some("changed".into()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap();
        assert!(update.validate_targets(&existing).is_ok());

        let remove =
            MetaEditOperation::remove(MetaCollection::Attributes, None, vec!["ТОВАР".into()])
                .unwrap();
        assert!(remove.validate_targets(&existing).is_ok());
    }

    #[test]
    fn target_validation_reports_exact_array_item_paths() {
        let existing = HashSet::from(["A".to_string(), "B".to_string(), "Occupied".to_string()]);

        let add = MetaEditOperation::add(
            MetaCollection::Attributes,
            None,
            vec![
                MetaElementInput::named("Fresh"),
                MetaElementInput::named("A"),
            ],
        )
        .unwrap();
        let error = add.validate_targets(&existing).unwrap_err();
        assert_eq!(error.code, MetaDiagnosticCode::AlreadyExists);
        assert_eq!(error.field.as_deref(), Some("elements[1].name"));

        let update = MetaEditOperation::update(
            MetaCollection::Attributes,
            None,
            vec![
                MetaElementUpdateInput {
                    name: "A".into(),
                    comment: Some("changed".into()),
                    ..MetaElementUpdateInput::default()
                },
                MetaElementUpdateInput {
                    name: "Missing".into(),
                    comment: Some("changed".into()),
                    ..MetaElementUpdateInput::default()
                },
            ],
        )
        .unwrap();
        let error = update.validate_targets(&existing).unwrap_err();
        assert_eq!(error.code, MetaDiagnosticCode::TargetNotFound);
        assert_eq!(error.field.as_deref(), Some("elements[1].name"));

        let rename = MetaEditOperation::update(
            MetaCollection::Attributes,
            None,
            vec![
                MetaElementUpdateInput {
                    name: "A".into(),
                    new_name: Some("Fresh".into()),
                    ..MetaElementUpdateInput::default()
                },
                MetaElementUpdateInput {
                    name: "B".into(),
                    new_name: Some("Occupied".into()),
                    ..MetaElementUpdateInput::default()
                },
            ],
        )
        .unwrap();
        let error = rename.validate_targets(&existing).unwrap_err();
        assert_eq!(error.code, MetaDiagnosticCode::AlreadyExists);
        assert_eq!(error.field.as_deref(), Some("elements[1].newName"));

        let remove = MetaEditOperation::remove(
            MetaCollection::Attributes,
            None,
            vec!["A".into(), "Missing".into()],
        )
        .unwrap();
        let error = remove.validate_targets(&existing).unwrap_err();
        assert_eq!(error.code, MetaDiagnosticCode::TargetNotFound);
        assert_eq!(error.field.as_deref(), Some("names[1]"));
    }

    #[test]
    fn update_and_remove_reject_empty_changes() {
        assert!(MetaEditOperation::update(
            MetaCollection::Attributes,
            None,
            vec![MetaElementUpdateInput {
                name: "Existing".into(),
                ..MetaElementUpdateInput::default()
            }],
        )
        .is_err());
        assert!(MetaEditOperation::update(
            MetaCollection::Attributes,
            None,
            vec![MetaElementUpdateInput {
                name: "Existing".into(),
                new_name: Some("Existing".into()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .is_err());
        assert!(MetaEditOperation::remove(MetaCollection::Attributes, None, vec![]).is_err());
    }

    #[test]
    fn update_rejects_duplicate_final_names_after_all_renames() {
        let existing = HashSet::from(["A".to_string(), "B".to_string()]);
        let update = MetaEditOperation::update(
            MetaCollection::Attributes,
            None,
            vec![
                MetaElementUpdateInput {
                    name: "A".into(),
                    new_name: Some("X".into()),
                    ..MetaElementUpdateInput::default()
                },
                MetaElementUpdateInput {
                    name: "B".into(),
                    new_name: Some("X".into()),
                    ..MetaElementUpdateInput::default()
                },
            ],
        )
        .unwrap();

        assert_eq!(
            update.validate_targets(&existing).unwrap_err().code,
            MetaDiagnosticCode::AlreadyExists
        );
    }

    #[test]
    fn update_allows_a_destination_vacated_by_another_rename() {
        let existing = HashSet::from(["A".to_string(), "B".to_string()]);
        let update = MetaEditOperation::update(
            MetaCollection::Attributes,
            None,
            vec![
                MetaElementUpdateInput {
                    name: "A".into(),
                    new_name: Some("B".into()),
                    ..MetaElementUpdateInput::default()
                },
                MetaElementUpdateInput {
                    name: "B".into(),
                    new_name: Some("C".into()),
                    ..MetaElementUpdateInput::default()
                },
            ],
        )
        .unwrap();

        assert!(update.validate_targets(&existing).is_ok());
    }
}

#[cfg(test)]
mod dimension_flag_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dimension_flags_conversion_false_and_owner_matrix() {
        let owner_address = MetadataAddress::parse_logical("InformationRegister.Prices").unwrap();
        for key in ["master", "mainFilter", "denyIncompleteValues"] {
            let mut value = json!({"name":"Item"});
            value[key] = json!(false);
            let input = crate::request::parse_element_input(&value, "elements[0]", false).unwrap();
            let update_input = crate::request::parse_element_update(&value, "elements[0]").unwrap();
            let added =
                MetaElementDefinition::convert(MetaCollection::Dimensions, input.clone()).unwrap();
            let updated = MetaElementUpdate::convert_at(
                MetaCollection::Dimensions,
                update_input.clone(),
                "elements[0]",
            )
            .unwrap();
            match key {
                "master" => {
                    assert_eq!(added.master, Some(false));
                    assert_eq!(updated.master, Some(false));
                }
                "mainFilter" => {
                    assert_eq!(added.main_filter, Some(false));
                    assert_eq!(updated.main_filter, Some(false));
                }
                _ => {
                    assert_eq!(added.deny_incomplete_values, Some(false));
                    assert_eq!(updated.deny_incomplete_values, Some(false));
                }
            }
            for collection in [MetaCollection::Attributes, MetaCollection::Resources] {
                assert!(MetaElementDefinition::convert(collection, input.clone()).is_err());
                assert!(MetaElementUpdate::convert_at(
                    collection,
                    update_input.clone(),
                    "elements[0]"
                )
                .is_err());
            }
            for owner in [
                MetadataKind::InformationRegister,
                MetadataKind::AccumulationRegister,
                MetadataKind::AccountingRegister,
                MetadataKind::CalculationRegister,
            ] {
                let add = MetaEditOperation::Add {
                    collection: MetaCollection::Dimensions,
                    scope: None,
                    elements: vec![added.clone()],
                };
                let set = MetaEditOperation::Update {
                    collection: MetaCollection::Dimensions,
                    scope: None,
                    elements: vec![updated.clone()],
                };
                assert_eq!(
                    validate_metadata_operation_capabilities(owner, &owner_address, &add).is_ok(),
                    owner == MetadataKind::InformationRegister,
                    "add {owner:?} {key}"
                );
                assert_eq!(
                    validate_metadata_operation_capabilities(owner, &owner_address, &set).is_ok(),
                    owner == MetadataKind::InformationRegister || key == "denyIncompleteValues",
                    "set {owner:?} {key}"
                );
            }
        }
    }
}

#[cfg(test)]
mod reduction_tests {
    use super::*;
    use crate::contracts::{metadata_member_add, metadata_member_set, MetadataSite};
    #[test]
    fn reduction_contract_and_model_keep_the_owner_collection_and_input_matrix_closed() {
        for owner in MetadataKind::ALL {
            for in_section in [false, true] {
                let site = Some(MetadataSite {
                    tabular_section_properties: false,
                    owner: *owner,
                    in_section,
                });
                for collection in [
                    MetaCollection::Dimensions,
                    MetaCollection::Resources,
                    MetaCollection::Attributes,
                ] {
                    let expected = *owner == MetadataKind::InformationRegister
                        && collection == MetaCollection::Dimensions
                        && !in_section;
                    let schema = metadata_member_set(collection, site).schema;
                    assert_eq!(
                        schema["properties"]["values"]["properties"]
                            .get("typeReductionMode")
                            .is_some(),
                        expected,
                        "{owner:?} {collection:?} {in_section}"
                    );
                    assert!(
                        metadata_member_add(collection, site).schema["properties"]["items"]
                            ["items"]["properties"]
                            .get("typeReductionMode")
                            .is_none()
                    );
                }
            }
        }
        for value in ["Deny", "TransformValues"] {
            let input = crate::request::parse_element_update(
                &serde_json::json!({"name":"Item", "typeReductionMode": value}),
                "element",
            )
            .unwrap();
            let element =
                MetaElementUpdate::convert_at(MetaCollection::Dimensions, input.clone(), "element")
                    .unwrap();
            assert_eq!(element.type_reduction_mode.as_deref(), Some(value));
            assert!(
                MetaElementUpdate::convert_at(MetaCollection::Resources, input, "element").is_err()
            );
            for kind in [
                MetadataKind::InformationRegister,
                MetadataKind::AccumulationRegister,
            ] {
                let owner =
                    MetadataAddress::parse_logical(&format!("{}.Facts", kind.as_str())).unwrap();
                let op = MetaEditOperation::Update {
                    collection: MetaCollection::Dimensions,
                    scope: None,
                    elements: vec![element.clone()],
                };
                assert_eq!(
                    validate_metadata_operation_capabilities(kind, &owner, &op).is_ok(),
                    kind == MetadataKind::InformationRegister
                );
            }
        }
        for value in [
            serde_json::json!("DeleteData"),
            serde_json::json!("deny"),
            serde_json::json!("Future"),
            serde_json::json!(""),
            serde_json::json!(false),
            serde_json::json!(null),
            serde_json::json!(1),
        ] {
            assert!(crate::request::parse_element_update(
                &serde_json::json!({"name":"Item", "typeReductionMode":value}),
                "element"
            )
            .is_err());
        }
        for key in ["TypeReductionMode", "unknown"] {
            assert!(crate::request::parse_element_update(
                &serde_json::json!({"name":"Item", key:"Deny"}),
                "element"
            )
            .is_err());
        }
    }
}
