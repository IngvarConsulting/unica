//! Convert the addressed property profile into a descriptor-specific intent.

use crate::descriptor_operations::{
    DescriptorProperty, DescriptorPropertyKind, PropertiesOperation, PropertiesSite,
};
use crate::request::{json_u32, parse_property_changes_for_site};
use crate::{MetaPropertyChanges, MetaPropertyValueKind, METADATA_PROPERTY_SPECS};
use serde_json::{Map, Value};
use std::collections::HashSet;
use unica_operation_contract::{ArgumentShape, ContractError, OperationContract};

/// Every language of a multilingual property, written as the whole value
/// (#2163).
pub type LocalizedValue = Vec<crate::LocalizedItem>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolePropertyChanges {
    pub synonym: Option<LocalizedValue>,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsystemPropertyChanges {
    pub synonym: Option<LocalizedValue>,
    pub comment: Option<String>,
    pub explanation: Option<LocalizedValue>,
    pub include_help_in_contents: Option<bool>,
    pub include_in_command_interface: Option<bool>,
    pub use_one_command: Option<bool>,
}

/// One supplied root property value, typed by its profile kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DescriptorPropertyValue {
    Text(String),
    /// Every language of a multilingual property.
    Languages(Vec<crate::LocalizedItem>),
    Boolean(bool),
    /// The parts given, each by its platform name, in the platform order.
    Parts(Vec<(&'static str, String)>),
    /// Distinct values of a closed enumeration, in the order given.
    List(Vec<String>),
    Mobile(crate::configuration::ConfigurationMobileList),
    PermissionMessages(
        Vec<crate::configuration::MobilePermissionMessage<Vec<crate::LocalizedItem>>>,
    ),
    References(Vec<String>),
    Reference(Option<String>),
}

/// Form descriptor property changes in profile order; each property appears
/// once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormDescriptorPropertyChanges {
    /// A common form, not a form of a metadata object.
    pub common: bool,
    pub changes: Vec<(DescriptorProperty, DescriptorPropertyValue)>,
}

/// Root property changes in profile order; each property appears once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigurationPropertyChanges {
    pub changes: Vec<(DescriptorProperty, DescriptorPropertyValue)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsReferencePropertyChanges {
    pub location_url: String,
    pub comment: Option<String>,
}

pub const ENABLE_TOTALS_SLICE_FIRST: &str = "EnableTotalsSliceFirst";
pub const ENABLE_TOTALS_SLICE_LAST: &str = "EnableTotalsSliceLast";
pub const REGISTER_SLICE_TOTALS_FIELDS: [&str; 2] =
    [ENABLE_TOTALS_SLICE_FIRST, ENABLE_TOTALS_SLICE_LAST];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RegisterSliceTotals {
    pub first: Option<bool>,
    pub last: Option<bool>,
}

impl RegisterSliceTotals {
    pub fn fields(self) -> [(&'static str, Option<bool>); 2] {
        [
            (ENABLE_TOTALS_SLICE_FIRST, self.first),
            (ENABLE_TOTALS_SLICE_LAST, self.last),
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertiesIntent {
    ExternalDataSource(crate::external_data_source::Changes),
    DocumentNumerator(crate::document_numerator::DocumentNumeratorChanges),
    Metadata(MetaPropertyChanges),
    RegisterSliceTotals(RegisterSliceTotals),
    LanguageCode {
        code: String,
        comment: Option<String>,
    },
    CatalogOwner {
        fill_from_filling_value: bool,
    },
    CommentOnly {
        kind: unica_address::address::NodeKind,
        comment: String,
    },
    FunctionalOption(FunctionalOptionPropertyChanges),
    CommonCommand {
        group: String,
        comment: Option<String>,
    },
    Role(RolePropertyChanges),
    WSReference(WsReferencePropertyChanges),
    Subsystem(SubsystemPropertyChanges),
    Configuration(ConfigurationPropertyChanges),
    FormDescriptor(FormDescriptorPropertyChanges),
    StyleItem(StyleItemPropertyChanges),
    PaletteColor(PaletteColorPropertyChanges),
    Queue(QueuePropertyChanges),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionalOptionPropertyChanges {
    pub comment: Option<String>,
    pub location: Option<String>,
    pub privileged_get_mode: Option<bool>,
}

/// A palette colour is written `#RRGGBB`.
pub const PALETTE_COLOR_PATTERN: &str = "^#[0-9A-Fa-f]{6}$";

/// The Color and Comment of a palette colour; at least one is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteColorPropertyChanges {
    pub color: Option<String>,
    pub comment: Option<String>,
}

/// The processing properties and Comment of a queue; at least one is set.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueuePropertyChanges {
    pub transactioned: Option<bool>,
    pub auto_processing: Option<bool>,
    pub processing_portion_size: Option<u32>,
    pub comment: Option<String>,
}

impl QueuePropertyChanges {
    /// The descriptor properties to write, in the order the export puts
    /// them, with the text the platform writes for each.
    pub fn descriptor_values(&self) -> Vec<(&'static str, String)> {
        [
            (
                "Transactioned",
                self.transactioned.map(|value| value.to_string()),
            ),
            (
                "ProcessingPortionSize",
                self.processing_portion_size.map(|value| value.to_string()),
            ),
            (
                "AutoProcessing",
                self.auto_processing.map(|value| value.to_string()),
            ),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key, value)))
        .collect()
    }
}

fn is_palette_color(raw: &str) -> bool {
    raw.strip_prefix('#')
        .is_some_and(|digits| digits.len() == 6 && digits.chars().all(|c| c.is_ascii_hexdigit()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleItemPropertyChanges {
    pub color: crate::style_color::StyleItemColor,
    pub comment: Option<String>,
}

type DecodeResult<T> = Result<T, ContractError>;

fn invalid(path: impl Into<String>, message: impl Into<String>) -> ContractError {
    ContractError {
        enum_value: false,
        path: path.into(),
        message: message.into(),
    }
}

struct PropertyArgumentReader<'a> {
    object: &'a Map<String, Value>,
    shape: ArgumentShape<'a>,
    path: String,
    consumed: HashSet<String>,
    consumed_groups: HashSet<String>,
}

impl<'a> PropertyArgumentReader<'a> {
    fn new(value: &'a Value, shape: ArgumentShape<'a>, path: &str) -> DecodeResult<Self> {
        shape.validate_type(value, path)?;
        Ok(Self {
            object: value
                .as_object()
                .ok_or_else(|| invalid(path, "expected an argument object"))?,
            shape,
            path: path.into(),
            consumed: HashSet::new(),
            consumed_groups: HashSet::new(),
        })
    }

    fn field(&mut self, name: &str, unsigned: bool) -> DecodeResult<Option<&'a Value>> {
        let path = format!("{}.{name}", self.path);
        let shape = self
            .shape
            .property(name)
            .ok_or_else(|| invalid(&path, "domain field has no declared argument shape"))?;
        self.consumed.insert(name.into());
        if let Some(value) = self.object.get(name) {
            if unsigned {
                // The existing u32 converter preserves 0/0.0/0e0. Validate
                // this one scalar's shape using the converted integer, while
                // keeping the original input for Metadata's typed converter.
                let number = json_u32(value).ok_or_else(|| {
                    invalid(&path, "property value must be an unsigned 32-bit integer")
                })?;
                shape.validate_field(&Value::from(number), &path)?;
            } else {
                shape.validate_field(value, &path)?;
            }
            Ok(Some(value))
        } else {
            if shape.has_default() {
                return Err(invalid(&path, "declared default has no domain decoder"));
            }
            Ok(None)
        }
    }

    fn alias(&mut self, field: DescriptorProperty) -> DecodeResult<Option<(&'a Value, String)>> {
        let names = field.names();
        let canonical = names[0];
        let group = self
            .shape
            .alias_groups()
            .find(|group| group.contains(&canonical));
        if group.as_deref() != Some(names) {
            return Err(invalid(
                format!("{}.{canonical}", self.path),
                "property alias group disagrees with its domain decoder",
            ));
        }
        self.consumed_groups.insert(canonical.into());
        if names
            .iter()
            .filter(|name| self.object.contains_key(**name))
            .count()
            > 1
        {
            return Err(invalid(
                format!("{}.{}", self.path, names[1]),
                format!(
                    "property `{canonical}` takes one spelling; choose either `{}` or `{}`",
                    names[0], names[1]
                ),
            ));
        }
        let mut selected = None;
        for name in names {
            if let Some(value) = self.field(name, false)? {
                selected = Some((value, format!("{}.{name}", self.path)));
            }
        }
        Ok(selected)
    }

    fn string(&mut self, field: DescriptorProperty) -> DecodeResult<Option<String>> {
        if field.kind() != DescriptorPropertyKind::String {
            return Err(invalid(
                &self.path,
                "property kind disagrees with its string decoder",
            ));
        }
        self.alias(field)?
            .map(|(value, path)| {
                value
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| invalid(path, "property value must be a string"))
            })
            .transpose()
    }

    fn localized(&mut self, field: DescriptorProperty) -> DecodeResult<Option<LocalizedValue>> {
        if !field.localized() {
            return Err(invalid(
                &self.path,
                "property kind disagrees with its multilingual decoder",
            ));
        }
        self.alias(field)?
            .map(|(value, path)| {
                let text = value
                    .as_str()
                    .ok_or_else(|| invalid(&path, crate::LOCALIZED_VALUE_FORM))?;
                crate::parse_nstr(text).map_err(|message| invalid(path, message))
            })
            .transpose()
    }

    fn boolean(&mut self, field: DescriptorProperty) -> DecodeResult<Option<bool>> {
        if field.kind() != DescriptorPropertyKind::Boolean {
            return Err(invalid(
                &self.path,
                "property kind disagrees with its boolean decoder",
            ));
        }
        self.alias(field)?
            .map(|(value, path)| {
                value
                    .as_bool()
                    .ok_or_else(|| invalid(path, "property value must be a boolean"))
            })
            .transpose()
    }

    fn enumerated(
        &mut self,
        field: DescriptorProperty,
        allowed: &[&str],
    ) -> DecodeResult<Option<String>> {
        if field.kind() != DescriptorPropertyKind::Enum {
            return Err(invalid(
                &self.path,
                "property kind disagrees with its enumeration decoder",
            ));
        }
        self.alias(field)?
            .map(|(value, path)| {
                let value = value
                    .as_str()
                    .ok_or_else(|| invalid(&path, "property value must be a string"))?;
                if allowed.contains(&value) {
                    Ok(value.to_string())
                } else {
                    Err(invalid(
                        path,
                        format!(
                            "`{value}` is not a value of `{}`; expected one of: {}",
                            field.names()[0],
                            allowed.join(", ")
                        ),
                    ))
                }
            })
            .transpose()
    }

    fn parts(
        &mut self,
        field: DescriptorProperty,
        allowed: &[&str],
    ) -> DecodeResult<Option<Vec<(&'static str, String)>>> {
        if field.kind() != DescriptorPropertyKind::Parts {
            return Err(invalid(
                &self.path,
                "property kind disagrees with its parts decoder",
            ));
        }
        let Some((value, path)) = self.alias(field)? else {
            return Ok(None);
        };
        let object = value
            .as_object()
            .ok_or_else(|| invalid(&path, "property value must be an object"))?;
        for name in object.keys() {
            if !field.parts().iter().flatten().any(|part| part == name) {
                return Err(invalid(
                    format!("{path}.{name}"),
                    format!("unknown part `{name}` of `{}`", field.names()[0]),
                ));
            }
        }
        let mut parts = Vec::new();
        for names in field.parts() {
            let given = names
                .iter()
                .filter_map(|name| object.get(*name).map(|value| (*name, value)))
                .collect::<Vec<_>>();
            match given.as_slice() {
                [] => {}
                [(name, value)] => {
                    let part_path = format!("{path}.{name}");
                    let value = value
                        .as_str()
                        .ok_or_else(|| invalid(&part_path, "part value must be a string"))?;
                    if !allowed.contains(&value) {
                        return Err(invalid(
                            part_path,
                            format!(
                                "`{value}` is not a value of `{}.{}`; expected one of: {}",
                                field.names()[0],
                                names[0],
                                allowed.join(", ")
                            ),
                        ));
                    }
                    parts.push((names[0], value.to_string()));
                }
                _ => {
                    return Err(invalid(
                        format!("{path}.{}", names[1]),
                        format!(
                            "part `{}` takes one spelling; choose either `{}` or `{}`",
                            names[0], names[0], names[1]
                        ),
                    ))
                }
            }
        }
        if parts.is_empty() {
            return Err(invalid(path, "name at least one part"));
        }
        Ok(Some(parts))
    }

    fn list(
        &mut self,
        field: DescriptorProperty,
        allowed: &[&str],
    ) -> DecodeResult<Option<Vec<String>>> {
        if field.kind() != DescriptorPropertyKind::List {
            return Err(invalid(
                &self.path,
                "property kind disagrees with its list decoder",
            ));
        }
        let Some((value, path)) = self.alias(field)? else {
            return Ok(None);
        };
        let items = value
            .as_array()
            .ok_or_else(|| invalid(&path, "property value must be an array"))?;
        let mut values = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let item_path = format!("{path}[{index}]");
            let item = item
                .as_str()
                .ok_or_else(|| invalid(&item_path, "item must be a string"))?;
            if !allowed.contains(&item) {
                return Err(invalid(
                    item_path,
                    format!(
                        "`{item}` is not a value of `{}`; expected one of: {}",
                        field.names()[0],
                        allowed.join(", ")
                    ),
                ));
            }
            if values.iter().any(|seen| seen == item) {
                return Err(invalid(
                    item_path,
                    format!("`{item}` is listed twice in `{}`", field.names()[0]),
                ));
            }
            values.push(item.to_string());
        }
        Ok(Some(values))
    }

    fn reference(
        &mut self,
        field: DescriptorProperty,
    ) -> DecodeResult<Option<DescriptorPropertyValue>> {
        let Some((value, path)) = self.alias(field)? else {
            return Ok(None);
        };
        let value = value
            .as_str()
            .ok_or_else(|| invalid(&path, "property value must be an address string"))?;
        if field == DescriptorProperty::DefaultLanguage && value.is_empty() {
            return Err(invalid(
                &path,
                "DefaultLanguage requires a language address",
            ));
        }
        Ok(Some(DescriptorPropertyValue::Reference(
            (!value.is_empty()).then(|| value.to_string()),
        )))
    }

    fn permission_messages(
        &mut self,
        field: DescriptorProperty,
    ) -> DecodeResult<Option<DescriptorPropertyValue>> {
        use crate::configuration::{MobilePermissionMessage, MOBILE_PERMISSION_CODES};
        let Some((value, path)) = self.alias(field)? else {
            return Ok(None);
        };
        let items = value
            .as_array()
            .ok_or_else(|| invalid(&path, "property value must be an array"))?;
        let mut messages = Vec::with_capacity(items.len());
        let mut seen = std::collections::HashSet::new();
        for (index, item) in items.iter().enumerate() {
            let path = format!("{path}[{index}]");
            let entry: MobilePermissionMessage = serde_json::from_value(item.clone())
                .map_err(|error| invalid(&path, error.to_string()))?;
            if !MOBILE_PERMISSION_CODES.contains(&entry.permission.as_str()) {
                return Err(invalid(
                    format!("{path}.permission"),
                    "unknown mobile permission",
                ));
            }
            if !seen.insert(entry.permission.clone()) {
                return Err(invalid(
                    format!("{path}.permission"),
                    "permission is listed twice",
                ));
            }
            messages.push(MobilePermissionMessage {
                permission: entry.permission,
                description: crate::parse_nstr(&entry.description)
                    .map_err(|error| invalid(format!("{path}.description"), error))?,
            });
        }
        Ok(Some(DescriptorPropertyValue::PermissionMessages(messages)))
    }

    fn mobile_list(
        &mut self,
        field: DescriptorProperty,
    ) -> DecodeResult<Option<crate::configuration::ConfigurationMobileList>> {
        use crate::configuration::{ConfigurationMobileList, IncomingShareRequestType};
        let Some((value, path)) = self.alias(field)? else {
            return Ok(None);
        };
        let items = value
            .as_array()
            .ok_or_else(|| invalid(&path, "property value must be an array"))?;
        if field == DescriptorProperty::MobileApplicationUrls {
            let items = items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    let item_path = format!("{path}[{index}]");
                    let item = item
                        .as_str()
                        .ok_or_else(|| invalid(&item_path, "a URL must be a string"))?;
                    if !item.chars().all(crate::properties::is_xml_text_character) {
                        return Err(invalid(
                            &item_path,
                            "text contains a character not allowed in XML 1.0",
                        ));
                    }
                    Ok(item.to_string())
                })
                .collect::<DecodeResult<Vec<_>>>()?;
            return Ok(Some(ConfigurationMobileList::Urls(items)));
        }
        let items = items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let item_path = format!("{path}[{index}]");
                let entry: IncomingShareRequestType = serde_json::from_value(item.clone())
                    .map_err(|error| invalid(&item_path, error.to_string()))?;
                for (key, text) in [
                    ("mime", &entry.mime),
                    ("uti", &entry.uti),
                    ("ext", &entry.ext),
                ] {
                    if !text.chars().all(crate::properties::is_xml_text_character) {
                        return Err(invalid(
                            format!("{item_path}.{key}"),
                            "text contains a character not allowed in XML 1.0",
                        ));
                    }
                }
                if entry.processing_variant > 1 {
                    return Err(invalid(
                        format!("{item_path}.processingVariant"),
                        "expected 0 or 1",
                    ));
                }
                Ok(entry)
            })
            .collect::<DecodeResult<Vec<_>>>()?;
        Ok(Some(ConfigurationMobileList::ShareTypes(items)))
    }

    fn reference_list(&mut self, field: DescriptorProperty) -> DecodeResult<Option<Vec<String>>> {
        let Some((value, path)) = self.alias(field)? else {
            return Ok(None);
        };
        let items = value
            .as_array()
            .ok_or_else(|| invalid(&path, "property value must be an array"))?;
        let mut references = Vec::with_capacity(items.len());
        let mut seen = std::collections::HashSet::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let item_path = format!("{path}[{index}]");
            let reference = item
                .as_str()
                .filter(|value| !value.is_empty())
                .ok_or_else(|| invalid(&item_path, "item must be a nonempty address string"))?;
            if !seen.insert(reference) {
                return Err(invalid(item_path, "reference is listed twice"));
            }
            references.push(reference.to_string());
        }
        Ok(Some(references))
    }

    fn finish<T>(self, decoded: T) -> DecodeResult<T> {
        for name in self.object.keys() {
            if self.shape.property(name).is_none() {
                return Err(invalid(
                    format!("{}.{name}", self.path),
                    format!("unknown field `{name}`"),
                ));
            }
        }
        for name in self.shape.property_names() {
            if !self.consumed.contains(name) {
                return Err(invalid(
                    format!("{}.{name}", self.path),
                    "declared argument has no domain decoder",
                ));
            }
        }
        for name in self.shape.required_names() {
            if !self.object.contains_key(name) {
                return Err(invalid(
                    format!("{}.{name}", self.path),
                    format!("`{name}` is required"),
                ));
            }
        }
        for group in self.shape.alias_groups() {
            if group
                .first()
                .is_none_or(|name| !self.consumed_groups.contains(*name))
            {
                return Err(invalid(
                    &self.path,
                    "declared alias group has no domain decoder",
                ));
            }
        }
        if let Some(minimum) = self.shape.minimum_properties() {
            if (self.object.len() as u64) < minimum {
                return Err(invalid(&self.path, "property changes must not be empty"));
            }
        }
        Ok(decoded)
    }
}

pub fn decode_properties(
    operation: PropertiesOperation,
    site: PropertiesSite,
    args: &Value,
    path: &str,
) -> DecodeResult<PropertiesIntent> {
    let contract = operation.contract(site);
    decode_with_contract(operation, site, args, path, &contract)
}

fn decode_with_contract(
    operation: PropertiesOperation,
    site: PropertiesSite,
    args: &Value,
    path: &str,
    contract: &OperationContract,
) -> DecodeResult<PropertiesIntent> {
    match operation {
        PropertiesOperation::Set => {
            let mut reader =
                PropertyArgumentReader::new(args, ArgumentShape::new(&contract.schema), path)?;
            let values_path = format!("{path}.values");
            let values = reader
                .field("values", false)?
                .ok_or_else(|| invalid(&values_path, "values must be an object"))?;
            if let Some((name, message)) = values
                .as_object()
                .and_then(|values| site.unwritten_refusal(values))
            {
                return Err(invalid(format!("{values_path}.{name}"), message));
            }
            if site == PropertiesSite::CommentOnly(unica_address::address::NodeKind::Language)
                && values.get("LanguageCode").is_some()
            {
                return Err(invalid(
                    format!("{values_path}.LanguageCode"),
                    "an extension adopts its language: LanguageCode is set in the main configuration; only Comment changes here",
                ));
            }
            let shape = reader
                .shape
                .property("values")
                .expect("declared values field");
            let mut values_reader = PropertyArgumentReader::new(values, shape, &values_path)?;
            if let PropertiesSite::ExternalDataSource(kind) = site {
                let changes = crate::external_data_source::decode_values(
                    kind,
                    values_reader.object,
                    &values_path,
                )?;
                return reader.finish(PropertiesIntent::ExternalDataSource(changes));
            }
            if values_reader.object.is_empty() {
                return Err(invalid(&values_path, "property changes must not be empty"));
            }
            let intent = match site {
                PropertiesSite::ExternalDataSource(_) => {
                    unreachable!("external source properties decoded above")
                }
                PropertiesSite::CatalogOwner => {
                    let value = values_reader
                        .field("FillFromFillingValue", false)?
                        .and_then(Value::as_bool)
                        .ok_or_else(|| {
                            invalid(
                                format!("{values_path}.FillFromFillingValue"),
                                "FillFromFillingValue must be a boolean",
                            )
                        })?;
                    PropertiesIntent::CatalogOwner {
                        fill_from_filling_value: value,
                    }
                }
                PropertiesSite::CommentOnly(kind) => PropertiesIntent::CommentOnly {
                    kind,
                    comment: values_reader
                        .string(DescriptorProperty::Comment)?
                        .ok_or_else(|| invalid(&values_path, "Comment is required"))?,
                },
                PropertiesSite::DocumentNumerator => {
                    use crate::document_numerator::DocumentNumeratorChanges;
                    PropertiesIntent::DocumentNumerator(DocumentNumeratorChanges {
                        number_type: values_reader
                            .field("NumberType", false)?
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        number_length: values_reader
                            .field("NumberLength", true)?
                            .and_then(json_u32),
                        number_allowed_length: values_reader
                            .field("NumberAllowedLength", false)?
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        number_periodicity: values_reader
                            .field("NumberPeriodicity", false)?
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        check_unique: values_reader
                            .field("CheckUnique", false)?
                            .and_then(Value::as_bool),
                        comment: values_reader.string(DescriptorProperty::Comment)?,
                    })
                }
                PropertiesSite::Queue => {
                    let comment = values_reader.string(DescriptorProperty::Comment)?;
                    let transactioned = values_reader
                        .field("Transactioned", false)?
                        .and_then(Value::as_bool);
                    let auto_processing = values_reader
                        .field("AutoProcessing", false)?
                        .and_then(Value::as_bool);
                    let processing_portion_size =
                        match values_reader.field("ProcessingPortionSize", true)? {
                            Some(value) => {
                                Some(json_u32(value).filter(|size| *size > 0).ok_or_else(|| {
                                    invalid(
                                        format!("{values_path}.ProcessingPortionSize"),
                                        "ProcessingPortionSize must be a whole number above zero",
                                    )
                                })?)
                            }
                            None => None,
                        };
                    let changes = QueuePropertyChanges {
                        transactioned,
                        auto_processing,
                        processing_portion_size,
                        comment,
                    };
                    if changes == QueuePropertyChanges::default() {
                        return Err(invalid(
                            &values_path,
                            "Transactioned, AutoProcessing, ProcessingPortionSize or Comment is required",
                        ));
                    }
                    PropertiesIntent::Queue(changes)
                }
                PropertiesSite::PaletteColor => {
                    let comment = values_reader.string(DescriptorProperty::Comment)?;
                    let color = match values_reader.field("Color", false)? {
                        Some(value) => Some(
                            value
                                .as_str()
                                .filter(|raw| is_palette_color(raw))
                                .map(str::to_owned)
                                .ok_or_else(|| {
                                    invalid(format!("{values_path}.Color"), "Color must be #RRGGBB")
                                })?,
                        ),
                        None => None,
                    };
                    if color.is_none() && comment.is_none() {
                        return Err(invalid(&values_path, "Color or Comment is required"));
                    }
                    PropertiesIntent::PaletteColor(PaletteColorPropertyChanges { color, comment })
                }
                PropertiesSite::StyleItem => {
                    let comment = values_reader.string(DescriptorProperty::Comment)?;
                    let value = values_reader.field("Value", false)?;
                    if let Some(value) = value {
                        let color = value
                            .as_str()
                            .and_then(crate::style_color::StyleItemColor::parse_argument)
                            .ok_or_else(|| {
                                invalid(
                                    format!("{values_path}.Value"),
                                    "Value must be a supported RGB, web or builtin style color",
                                )
                            })?;
                        PropertiesIntent::StyleItem(StyleItemPropertyChanges { color, comment })
                    } else {
                        PropertiesIntent::CommentOnly {
                            kind: unica_address::address::NodeKind::StyleItem,
                            comment: comment.ok_or_else(|| {
                                invalid(&values_path, "Comment or Value is required")
                            })?,
                        }
                    }
                }
                PropertiesSite::Metadata { kind, source_kind } => {
                    let addressed_quick_choice = crate::has_addressed_quick_choice(kind)
                        && source_kind == unica_source_contract::SourceSetKind::Configuration;
                    let mut read = |key| {
                        if values_reader.shape.property(key).is_some() {
                            values_reader
                                .field(key, false)
                                .map(|value| value.and_then(Value::as_bool))
                        } else {
                            Ok(None)
                        }
                    };
                    let totals = RegisterSliceTotals {
                        first: read(ENABLE_TOTALS_SLICE_FIRST)?,
                        last: read(ENABLE_TOTALS_SLICE_LAST)?,
                    };
                    let intent = if totals != RegisterSliceTotals::default() {
                        if values_reader
                            .object
                            .keys()
                            .any(|name| !REGISTER_SLICE_TOTALS_FIELDS.contains(&name.as_str()))
                        {
                            return Err(invalid(&values_path, "set slice totals in a separate props.set operation from other register properties"));
                        }
                        PropertiesIntent::RegisterSliceTotals(totals)
                    } else {
                        // Preserve the existing conversion diagnostics and structured Type model.
                        let changes = parse_property_changes_for_site(
                            values_reader.object,
                            kind,
                            addressed_quick_choice,
                        )
                        .map_err(|error| {
                            invalid(
                                format!("{path}.{}", error.field.as_deref().unwrap_or("values")),
                                error.message,
                            )
                        })?;
                        if addressed_quick_choice
                            && values_reader.object.contains_key("QuickChoice")
                            && values_reader
                                .object
                                .get("ChoiceMode")
                                .is_some_and(|mode| mode != "BothWays")
                        {
                            return Err(invalid(
                                format!("{values_path}.ChoiceMode"),
                                "ChoiceMode must stay BothWays when QuickChoice is supplied",
                            ));
                        }
                        PropertiesIntent::Metadata(changes)
                    };
                    for spec in METADATA_PROPERTY_SPECS.iter().filter(|spec| {
                        spec.allowed_kinds.contains(&kind)
                            || (addressed_quick_choice
                                && spec.key == crate::MetaPropertyKey::QuickChoice)
                    }) {
                        if values_reader.shape.property(spec.public_name).is_some() {
                            values_reader.field(
                                spec.public_name,
                                spec.value_kind == MetaPropertyValueKind::UnsignedInteger,
                            )?;
                        }
                    }
                    intent
                }
                PropertiesSite::Language => {
                    let comment = values_reader.string(DescriptorProperty::Comment)?;
                    match values_reader.field("LanguageCode", false)? {
                        Some(value) => {
                            let code = value.as_str().ok_or_else(|| {
                                invalid(
                                    format!("{values_path}.LanguageCode"),
                                    "LanguageCode must be a string",
                                )
                            })?;
                            crate::language_code::validate_language_code(code).map_err(
                                |message| invalid(format!("{values_path}.LanguageCode"), message),
                            )?;
                            PropertiesIntent::LanguageCode {
                                code: code.to_string(),
                                comment,
                            }
                        }
                        None => PropertiesIntent::CommentOnly {
                            kind: unica_address::address::NodeKind::Language,
                            comment: comment.ok_or_else(|| {
                                invalid(&values_path, "Comment or LanguageCode is required")
                            })?,
                        },
                    }
                }
                PropertiesSite::WSReference => {
                    let comment = values_reader.string(DescriptorProperty::Comment)?;
                    let location_url = values_reader.string(DescriptorProperty::LocationUrl)?;
                    match location_url {
                        Some(location_url) => {
                            PropertiesIntent::WSReference(WsReferencePropertyChanges {
                                location_url,
                                comment,
                            })
                        }
                        None => PropertiesIntent::CommentOnly {
                            kind: unica_address::address::NodeKind::WsReference,
                            comment: comment.ok_or_else(|| {
                                invalid(&values_path, "Comment or LocationURL is required")
                            })?,
                        },
                    }
                }
                PropertiesSite::FunctionalOption => {
                    let changes = FunctionalOptionPropertyChanges {
                        comment: values_reader.string(DescriptorProperty::Comment)?,
                        location: values_reader.string(DescriptorProperty::Location)?,
                        privileged_get_mode: values_reader
                            .boolean(DescriptorProperty::PrivilegedGetMode)?,
                    };
                    if changes.location.is_none() && changes.privileged_get_mode.is_none() {
                        PropertiesIntent::CommentOnly {
                            kind: unica_address::address::NodeKind::FunctionalOption,
                            comment: changes
                                .comment
                                .ok_or_else(|| invalid(&values_path, "Comment is required"))?,
                        }
                    } else {
                        PropertiesIntent::FunctionalOption(changes)
                    }
                }
                PropertiesSite::CommonCommand => {
                    let comment = values_reader.string(DescriptorProperty::Comment)?;
                    match values_reader.field("Group", false)? {
                        Some(value) => {
                            let group = value
                                .as_str()
                                .filter(|value| crate::member_read_profile::command_group(value))
                                .ok_or_else(|| {
                                    invalid(
                                        format!("{values_path}.Group"),
                                        "Group must be a standard group or CommandGroup.Name",
                                    )
                                })?;
                            PropertiesIntent::CommonCommand {
                                group: group.to_string(),
                                comment,
                            }
                        }
                        None => PropertiesIntent::CommentOnly {
                            kind: unica_address::address::NodeKind::CommonCommand,
                            comment: comment.ok_or_else(|| {
                                invalid(&values_path, "Group or Comment is required")
                            })?,
                        },
                    }
                }
                PropertiesSite::Role => PropertiesIntent::Role(RolePropertyChanges {
                    synonym: values_reader.localized(DescriptorProperty::Synonym)?,
                    comment: values_reader.string(DescriptorProperty::Comment)?,
                }),
                PropertiesSite::Subsystem => {
                    PropertiesIntent::Subsystem(SubsystemPropertyChanges {
                        synonym: values_reader.localized(DescriptorProperty::Synonym)?,
                        comment: values_reader.string(DescriptorProperty::Comment)?,
                        explanation: values_reader.localized(DescriptorProperty::Explanation)?,
                        include_help_in_contents: values_reader
                            .boolean(DescriptorProperty::IncludeHelpInContents)?,
                        include_in_command_interface: values_reader
                            .boolean(DescriptorProperty::IncludeInCommandInterface)?,
                        use_one_command: values_reader
                            .boolean(DescriptorProperty::UseOneCommand)?,
                    })
                }
                PropertiesSite::Configuration { line, .. } => {
                    let mut changes = Vec::new();
                    for field in site.descriptor_fields() {
                        let value = match field.kind() {
                            DescriptorPropertyKind::String if field.localized() => values_reader
                                .localized(field)?
                                .map(DescriptorPropertyValue::Languages),
                            DescriptorPropertyKind::String => values_reader
                                .string(field)?
                                .map(DescriptorPropertyValue::Text),
                            DescriptorPropertyKind::Enum => values_reader
                                .enumerated(field, &field.allowed_values_in(line))?
                                .map(DescriptorPropertyValue::Text),
                            DescriptorPropertyKind::Boolean => values_reader
                                .boolean(field)?
                                .map(DescriptorPropertyValue::Boolean),
                            DescriptorPropertyKind::Parts => values_reader
                                .parts(field, &field.allowed_values_in(line))?
                                .map(DescriptorPropertyValue::Parts),
                            DescriptorPropertyKind::List => values_reader
                                .list(field, &field.allowed_values_in(line))?
                                .map(DescriptorPropertyValue::List),
                            DescriptorPropertyKind::Reference => values_reader.reference(field)?,
                            DescriptorPropertyKind::PermissionMessages => {
                                values_reader.permission_messages(field)?
                            }
                            DescriptorPropertyKind::MobileList => values_reader
                                .mobile_list(field)?
                                .map(DescriptorPropertyValue::Mobile),
                            DescriptorPropertyKind::ReferenceList => values_reader
                                .reference_list(field)?
                                .map(DescriptorPropertyValue::References),
                        };
                        if let Some(value) = value {
                            changes.push((field, value));
                        }
                    }
                    PropertiesIntent::Configuration(ConfigurationPropertyChanges { changes })
                }
                PropertiesSite::FormDescriptor { common, .. } => {
                    let mut changes = Vec::new();
                    for field in site.descriptor_fields() {
                        let value = match field.kind() {
                            DescriptorPropertyKind::String => values_reader
                                .string(field)?
                                .map(DescriptorPropertyValue::Text),
                            DescriptorPropertyKind::Enum => values_reader
                                .enumerated(field, field.allowed_values())?
                                .map(DescriptorPropertyValue::Text),
                            DescriptorPropertyKind::Boolean => values_reader
                                .boolean(field)?
                                .map(DescriptorPropertyValue::Boolean),
                            DescriptorPropertyKind::List => values_reader
                                .list(field, field.allowed_values())?
                                .map(DescriptorPropertyValue::List),
                            DescriptorPropertyKind::Parts
                            | DescriptorPropertyKind::PermissionMessages
                            | DescriptorPropertyKind::MobileList
                            | DescriptorPropertyKind::ReferenceList
                            | DescriptorPropertyKind::Reference => {
                                return Err(invalid(
                                    &values_path,
                                    "form descriptor has no composite property",
                                ))
                            }
                        };
                        if let Some(value) = value {
                            changes.push((field, value));
                        }
                    }
                    PropertiesIntent::FormDescriptor(FormDescriptorPropertyChanges {
                        common,
                        changes,
                    })
                }
            };
            reader.finish(values_reader.finish(intent)?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::parse_property_changes;
    use crate::{MetaPropertyKey, MetaPropertyValue, MetadataKind, MetadataTypeVariant};
    use serde_json::json;

    fn decode(site: PropertiesSite, args: Value) -> DecodeResult<PropertiesIntent> {
        decode_properties(PropertiesOperation::Set, site, &args, "ops[7].args")
    }

    /// rule: INV.SOURCE.LOCALIZED-STRING-NSTR
    #[test]
    fn mobile_permission_messages_refuse_ambiguous_permissions_and_invalid_translations_at_the_caller_path(
    ) {
        let site = PropertiesSite::Configuration {
            extension: false,
            line: None,
        };
        for (value, path) in [
            (
                json!([{"permission":"Location","description":"ru = 'Да'"},{"permission":"Location","description":""}]),
                "[1].permission",
            ),
            (
                json!([{"permission":"WiFiPrinters","description":""}]),
                "[0].permission",
            ),
            (
                json!([{"permission":"Camera","description":"ru = 'x'; RU = 'y'"}]),
                "[0].description",
            ),
            (
                json!([{"permission":"Camera","description":"en = unquoted"}]),
                "[0].description",
            ),
            (
                json!([{"permission":"Camera","description":"","extra":true}]),
                "[0]",
            ),
        ] {
            let error = decode(
                site,
                json!({"values":{"mobileApplicationPermissionMessages":value}}),
            )
            .unwrap_err();
            assert_eq!(
                error.path,
                format!("ops[7].args.values.mobileApplicationPermissionMessages{path}")
            );
        }
        let extension = PropertiesSite::Configuration {
            extension: true,
            line: None,
        };
        let schema = PropertiesOperation::Set.contract(extension).schema;
        assert!(schema["properties"]["values"]["properties"]
            .get("mobileApplicationPermissionMessages")
            .is_none());
    }

    #[test]
    fn configuration_single_references_distinguish_omission_from_clear() {
        let site = PropertiesSite::Configuration {
            extension: false,
            line: None,
        };
        let PropertiesIntent::Configuration(changes) = decode(
            site,
            json!({"values": {
                "defaultStyle": "main:Style.Probe",
                "DefaultInterface": "",
            }}),
        )
        .unwrap() else {
            panic!("expected configuration properties");
        };
        assert!(changes.changes.contains(&(
            DescriptorProperty::DefaultStyle,
            DescriptorPropertyValue::Reference(Some("main:Style.Probe".into())),
        )));
        assert!(changes.changes.contains(&(
            DescriptorProperty::DefaultInterface,
            DescriptorPropertyValue::Reference(None),
        )));
        assert!(!changes
            .changes
            .iter()
            .any(|(field, _)| *field == DescriptorProperty::DefaultReportAppearanceTemplate));
    }

    #[test]
    fn language_code_has_a_closed_descriptor_profile() {
        let at = unica_address::address::QualifiedAddress::parse("main:Language.English").unwrap();
        let site =
            PropertiesSite::from_address(&at, unica_source_contract::SourceSetKind::Configuration)
                .expect("Language must have a property profile");
        let schema = PropertiesOperation::Set.contract(site).schema;
        let properties = schema["properties"]["values"]["properties"]
            .as_object()
            .unwrap();
        let mut names = properties.keys().cloned().collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, ["Comment", "LanguageCode", "comment"]);
        assert_eq!(properties["LanguageCode"]["type"], "string");
        for code in ["de", "zz", "en-US"] {
            assert!(matches!(
                decode(site, serde_json::json!({"values":{"LanguageCode":code}})),
                Ok(PropertiesIntent::LanguageCode { comment: None, .. })
            ));
        }
        for value in [
            serde_json::json!(""),
            serde_json::json!("bad?code"),
            serde_json::json!(true),
        ] {
            assert!(decode(site, serde_json::json!({"values":{"LanguageCode":value}})).is_err());
        }
        assert!(matches!(
            decode(site, serde_json::json!({"values":{"comment":"Назначение"}})),
            Ok(PropertiesIntent::CommentOnly { kind: unica_address::address::NodeKind::Language, comment })
                if comment == "Назначение"
        ));
        assert!(matches!(
            decode(site, serde_json::json!({"values":{"Comment":"","LanguageCode":"de"}})),
            Ok(PropertiesIntent::LanguageCode { code, comment: Some(comment) })
                if code == "de" && comment.is_empty()
        ));
        for values in [
            serde_json::json!({"Comment":"A","comment":"A"}),
            serde_json::json!({"Comment":null}),
            serde_json::json!({"Synonym":"Label"}),
            serde_json::json!({}),
        ] {
            assert!(
                decode(site, serde_json::json!({"values":values})).is_err(),
                "{values}"
            );
        }
    }

    #[test]
    fn an_extension_language_refuses_language_code_with_the_main_configuration_reason() {
        let site = PropertiesSite::CommentOnly(unica_address::address::NodeKind::Language);
        let error = decode(site, serde_json::json!({"values":{"LanguageCode":"de"}}))
            .expect_err("an adopted language has no LanguageCode write");
        assert_eq!(error.path, "ops[7].args.values.LanguageCode");
        assert!(
            error.message.contains("set in the main configuration"),
            "{}",
            error.message
        );
        assert!(matches!(
            decode(site, serde_json::json!({"values":{"Comment":"x"}})),
            Ok(PropertiesIntent::CommentOnly { .. })
        ));
    }

    #[test]
    fn register_slice_totals_are_a_closed_canonical_intent_alongside_existing_properties() {
        use unica_source_contract::SourceSetKind;
        let kind = crate::MetadataKind::InformationRegister;
        let site = PropertiesSite::Metadata {
            kind,
            source_kind: SourceSetKind::Configuration,
        };
        let contract = PropertiesOperation::Set.contract(site);
        let schema = jsonschema::validator_for(&contract.schema).unwrap();
        let flags = json!({"values":{"EnableTotalsSliceFirst":false,"EnableTotalsSliceLast":true}});
        assert!(schema.is_valid(&flags));
        assert_eq!(
            decode(site, flags).unwrap(),
            PropertiesIntent::RegisterSliceTotals(RegisterSliceTotals {
                first: Some(false),
                last: Some(true)
            })
        );
        let old = json!({"values":{"Periodicity":"Month","WriteMode":"Independent"}});
        assert!(schema.is_valid(&old));
        assert!(matches!(
            decode(site, old),
            Ok(PropertiesIntent::Metadata(_))
        ));
        for arguments in [
            json!({"values":{"EnableTotalsSliceFirst":true,"Periodicity":"Month"}}),
            json!({"values":{"EnableTotalsSliceFirst":null}}),
            json!({"values":{"EnableTotalsSliceFirst":0}}),
            json!({"values":{"EnableTotalsSliceFirst":"true"}}),
        ] {
            assert!(!schema.is_valid(&arguments), "{arguments}");
            assert!(decode(site, arguments).is_err());
        }
        let extension = PropertiesSite::Metadata {
            kind,
            source_kind: SourceSetKind::Extension,
        };
        assert!(decode(extension, json!({"values":{"EnableTotalsSliceFirst":true}})).is_err());
        assert!(parse_property_changes(
            json!({"EnableTotalsSliceFirst":true}).as_object().unwrap(),
            kind
        )
        .is_err());
    }

    #[test]
    fn owner_filling_decoder_requires_exact_boolean_and_rejects_unknown_properties() {
        for enabled in [false, true] {
            assert_eq!(
                decode(
                    PropertiesSite::CatalogOwner,
                    json!({"values":{"FillFromFillingValue":enabled}})
                )
                .unwrap(),
                PropertiesIntent::CatalogOwner {
                    fill_from_filling_value: enabled
                }
            );
        }
        for values in [
            json!({}),
            json!({"FillFromFillingValue":"true"}),
            json!({"FillFromFillingValue":null}),
            json!({"FillFromFillingValue":false,"FillValue":true}),
        ] {
            assert!(decode(PropertiesSite::CatalogOwner, json!({"values":values})).is_err());
        }
    }

    #[test]
    fn document_numerator_properties_have_a_closed_addressed_write_profile() {
        let address = unica_address::address::QualifiedAddress::resolve_input(
            "main:DocumentNumerator.Sales",
            &["main"],
        )
        .unwrap();
        let site = PropertiesSite::from_address(
            &address,
            unica_source_contract::SourceSetKind::Configuration,
        )
        .expect("an existing document numerator has a property write profile");
        for values in [
            json!({"NumberType":"Number"}),
            json!({"NumberLength":9}),
            json!({"NumberAllowedLength":"Variable"}),
            json!({"NumberPeriodicity":"Month"}),
            json!({"CheckUnique":false}),
            json!({"Comment":""}),
            json!({"comment":"Текст & < >
"}),
        ] {
            decode(site, json!({"values":values})).unwrap();
        }
        // Comment is the sixth field of the same closed profile and travels
        // together with the numerator scalars in one intent.
        let PropertiesIntent::DocumentNumerator(changes) = decode(
            site,
            json!({"values":{"Comment":"Назначение","CheckUnique":true}}),
        )
        .unwrap() else {
            panic!("a document numerator decodes to its own intent");
        };
        assert_eq!(changes.comment.as_deref(), Some("Назначение"));
        assert_eq!(changes.check_unique, Some(true));
        let schema = PropertiesOperation::Set.contract(site).schema;
        let mut names = schema["properties"]["values"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(
            names,
            [
                "CheckUnique",
                "Comment",
                "NumberAllowedLength",
                "NumberLength",
                "NumberPeriodicity",
                "NumberType",
                "comment"
            ]
        );
        for values in [
            json!({"Comment":"A","comment":"A"}),
            json!({"Comment":null}),
            json!({"Comment":1}),
            json!({"Synonym":"Label"}),
            json!({"Name":"Renamed"}),
            json!({"NumberType":"Unknown"}),
            json!({"NumberLength":-1}),
            json!({"CheckUnique":"false"}),
            json!({}),
        ] {
            assert!(decode(site, json!({"values":values})).is_err());
        }
    }

    #[test]
    fn every_current_metadata_property_uses_its_owner_schema_and_typed_value() {
        for kind in MetadataKind::ALL {
            let site = PropertiesSite::Metadata {
                kind: *kind,
                source_kind: unica_source_contract::SourceSetKind::Configuration,
            };
            let contract = PropertiesOperation::Set.contract(site);
            let oracle = jsonschema::validator_for(&contract.schema).unwrap();
            for spec in METADATA_PROPERTY_SPECS
                .iter()
                .filter(|spec| spec.allowed_kinds.contains(kind))
            {
                let (input, expected) = match spec.value_kind {
                    MetaPropertyValueKind::Type => (
                        json!({"variants":[{"kind":"boolean"}]}),
                        MetaPropertyValue::Type(crate::MetadataType {
                            variants: vec![MetadataTypeVariant::Boolean],
                        }),
                    ),
                    MetaPropertyValueKind::Boolean => {
                        (json!(false), MetaPropertyValue::Boolean(false))
                    }
                    MetaPropertyValueKind::UnsignedInteger => {
                        (json!(0.0), MetaPropertyValue::UnsignedInteger(0))
                    }
                    MetaPropertyValueKind::String if spec.key.is_localized() => (
                        json!("ru = 'property text'"),
                        MetaPropertyValue::Localized(vec![crate::LocalizedItem {
                            language: "ru".into(),
                            content: "property text".into(),
                        }]),
                    ),
                    MetaPropertyValueKind::String => {
                        let text = spec.enum_values.first().copied().unwrap_or(match spec.key {
                            MetaPropertyKey::Event => "OnWrite",
                            MetaPropertyKey::Handler => "CommonModule.Events.OnWrite",
                            _ => "property text",
                        });
                        (json!(text), MetaPropertyValue::String(text.into()))
                    }
                };
                let args = json!({"values":{spec.public_name:input}});
                assert!(
                    oracle.is_valid(&args),
                    "{kind:?} {}: {args}",
                    spec.public_name
                );
                let PropertiesIntent::Metadata(changes) = decode(site, args).unwrap() else {
                    panic!("metadata property must retain its typed Metadata intent");
                };
                assert_eq!(
                    changes.entries(),
                    &[(spec.key, expected)],
                    "{kind:?} {}",
                    spec.public_name
                );
            }
        }
    }

    /// #2163: a multilingual descriptor property takes its whole value as
    /// one NStr string; plain text without a language is refused.
    #[test]
    fn descriptor_localized_properties_take_the_whole_nstr_value() {
        let items = vec![
            crate::LocalizedItem {
                language: "ru".into(),
                content: "Продажи".into(),
            },
            crate::LocalizedItem {
                language: "en".into(),
                content: "Sales".into(),
            },
        ];
        let full = "ru = 'Продажи'; en = 'Sales'";
        assert_eq!(
            decode(
                PropertiesSite::Subsystem,
                json!({"values":{"Synonym":full, "Explanation":""}})
            )
            .unwrap(),
            PropertiesIntent::Subsystem(SubsystemPropertyChanges {
                synonym: Some(items.clone()),
                comment: None,
                explanation: Some(Vec::new()),
                include_help_in_contents: None,
                include_in_command_interface: None,
                use_one_command: None,
            })
        );
        let PropertiesIntent::Configuration(changes) = decode(
            PropertiesSite::Configuration {
                extension: false,
                line: None,
            },
            json!({"values":{"BriefInformation":full, "Vendor":"V"}}),
        )
        .unwrap() else {
            panic!("the root keeps its Configuration intent");
        };
        assert!(changes.changes.iter().any(|(property, value)| {
            *property == DescriptorProperty::BriefInformation
                && *value == DescriptorPropertyValue::Languages(items.clone())
        }));
        for value in [json!("Продажи"), json!("ru = 'А'; ru = 'Б'"), json!(["ru"])] {
            let error =
                decode(PropertiesSite::Role, json!({"values":{"Synonym":value}})).unwrap_err();
            assert_eq!(error.path, "ops[7].args.values.Synonym", "{value}");
        }
    }

    #[test]
    fn descriptor_aliases_keep_independent_values_false_and_empty_strings() {
        assert_eq!(
            decode(
                PropertiesSite::Role,
                json!({"values":{"synonym":"ru = 'S'","Comment":""}})
            )
            .unwrap(),
            PropertiesIntent::Role(RolePropertyChanges {
                synonym: Some(vec![crate::LocalizedItem {
                    language: "ru".into(),
                    content: "S".into()
                }]),
                comment: Some(String::new())
            })
        );
        assert_eq!(
            decode(PropertiesSite::Subsystem, json!({"values":{
                "Synonym":"ru = 'S'", "comment":"C", "explanation":"",
                "includeHelpInContents":false, "IncludeInCommandInterface":true, "useOneCommand":false
            }})).unwrap(),
            PropertiesIntent::Subsystem(SubsystemPropertyChanges {
                synonym: Some(vec![crate::LocalizedItem { language: "ru".into(), content: "S".into() }]), comment: Some("C".into()), explanation: Some(Vec::new()),
                include_help_in_contents: Some(false), include_in_command_interface: Some(true), use_one_command: Some(false),
            })
        );
        for site in [
            PropertiesSite::Role,
            PropertiesSite::Subsystem,
            PropertiesSite::Configuration {
                extension: false,
                line: None,
            },
            PropertiesSite::Configuration {
                extension: true,
                line: None,
            },
            PropertiesSite::FormDescriptor {
                common: false,
                extension: false,
                line: Some(unica_source_contract::format_identity::PlatformLine::new(
                    8, 5, 1,
                )),
            },
            PropertiesSite::FormDescriptor {
                common: true,
                extension: false,
                line: None,
            },
            PropertiesSite::FormDescriptor {
                common: true,
                extension: true,
                line: None,
            },
        ] {
            for field in site.descriptor_fields() {
                for spelling in field.names() {
                    let value = match field.kind() {
                        DescriptorPropertyKind::String => json!(""),
                        DescriptorPropertyKind::Boolean => json!(false),
                        DescriptorPropertyKind::Enum => json!(field.allowed_values()[0]),
                        DescriptorPropertyKind::Parts => {
                            json!({field.parts()[0][0]: field.allowed_values()[0]})
                        }
                        DescriptorPropertyKind::List => json!([field.allowed_values()[0]]),
                        DescriptorPropertyKind::MobileList
                        | DescriptorPropertyKind::PermissionMessages
                        | DescriptorPropertyKind::ReferenceList => json!([]),
                        DescriptorPropertyKind::Reference
                            if field == DescriptorProperty::DefaultLanguage =>
                        {
                            json!("main:Language.English")
                        }
                        DescriptorPropertyKind::Reference => json!(""),
                    };
                    assert!(
                        decode(site, json!({"values":{*spelling:value}})).is_ok(),
                        "{site:?}: {spelling}"
                    );
                }
            }
        }
    }

    #[test]
    fn collisions_types_and_closed_fields_report_the_original_caller_path() {
        for site in [
            PropertiesSite::Role,
            PropertiesSite::Subsystem,
            PropertiesSite::Configuration {
                extension: false,
                line: None,
            },
            PropertiesSite::Configuration {
                extension: true,
                line: None,
            },
            PropertiesSite::FormDescriptor {
                common: false,
                extension: false,
                line: Some(unica_source_contract::format_identity::PlatformLine::new(
                    8, 5, 1,
                )),
            },
            PropertiesSite::FormDescriptor {
                common: true,
                extension: false,
                line: None,
            },
            PropertiesSite::FormDescriptor {
                common: true,
                extension: true,
                line: None,
            },
        ] {
            for field in site.descriptor_fields() {
                let names = field.names();
                for equal in [true, false] {
                    let value = match field.kind() {
                        DescriptorPropertyKind::String => json!("value"),
                        DescriptorPropertyKind::Boolean => json!(true),
                        DescriptorPropertyKind::Enum => json!(field.allowed_values()[0]),
                        DescriptorPropertyKind::Parts => {
                            json!({field.parts()[0][0]: field.allowed_values()[0]})
                        }
                        DescriptorPropertyKind::List => json!([field.allowed_values()[0]]),
                        DescriptorPropertyKind::MobileList
                        | DescriptorPropertyKind::PermissionMessages
                        | DescriptorPropertyKind::ReferenceList => json!([]),
                        DescriptorPropertyKind::Reference
                            if field == DescriptorProperty::DefaultLanguage =>
                        {
                            json!("main:Language.English")
                        }
                        DescriptorPropertyKind::Reference => json!(""),
                    };
                    let other = if equal { value.clone() } else { json!(false) };
                    let error = decode(site, json!({"values":{names[0]:value,names[1]:other}}))
                        .unwrap_err();
                    assert_eq!(error.path, format!("ops[7].args.values.{}", names[1]));
                    assert!(error.message.contains("one spelling"));
                }
                for spelling in names {
                    let invalid = match field.kind() {
                        DescriptorPropertyKind::String => json!(false),
                        DescriptorPropertyKind::Boolean => json!("false"),
                        DescriptorPropertyKind::Enum => json!("NotAPlatformValue"),
                        DescriptorPropertyKind::Parts => json!("Error"),
                        DescriptorPropertyKind::List => json!("PlatformApplication"),
                        DescriptorPropertyKind::MobileList
                        | DescriptorPropertyKind::PermissionMessages => json!("value"),
                        DescriptorPropertyKind::ReferenceList => json!("main:Role.Reader"),
                        DescriptorPropertyKind::Reference => json!(null),
                    };
                    assert_eq!(
                        decode(site, json!({"values":{*spelling:invalid}}))
                            .unwrap_err()
                            .path,
                        format!("ops[7].args.values.{spelling}")
                    );
                }
            }
            for args in [
                json!({}),
                json!({"values":null}),
                json!({"values":[]}),
                json!({"values":{}}),
            ] {
                assert_eq!(decode(site, args).unwrap_err().path, "ops[7].args.values");
            }
            assert_eq!(
                decode(site, json!({"values":{"Comment":"x"},"unknown":true}))
                    .unwrap_err()
                    .path,
                "ops[7].args.unknown"
            );
        }
        assert_eq!(
            decode(
                PropertiesSite::Role,
                json!({"values":{"UseOneCommand":false}})
            )
            .unwrap_err()
            .path,
            "ops[7].args.values.UseOneCommand"
        );
    }

    #[test]
    fn metadata_numeric_spellings_and_structured_reference_types_survive_conversion() {
        let site = PropertiesSite::Metadata {
            kind: MetadataKind::Catalog,
            source_kind: unica_source_contract::SourceSetKind::Configuration,
        };
        for spelling in ["0", "0.0", "0e0", "4294967295", "4294967295.0"] {
            let number: Value = serde_json::from_str(spelling).unwrap();
            let PropertiesIntent::Metadata(changes) =
                decode(site, json!({"values":{"CodeLength":number}})).unwrap()
            else {
                unreachable!()
            };
            assert_eq!(
                changes.entries(),
                &[(
                    MetaPropertyKey::CodeLength,
                    MetaPropertyValue::UnsignedInteger(if spelling.starts_with('0') {
                        0
                    } else {
                        u32::MAX
                    })
                )]
            );
        }
        for spelling in ["-1", "0.5", "4294967296", "1e100"] {
            let number: Value = serde_json::from_str(spelling).unwrap();
            assert_eq!(
                decode(site, json!({"values":{"CodeLength":number}}))
                    .unwrap_err()
                    .path,
                "ops[7].args.values.CodeLength"
            );
        }
        let args = json!({"values":{"Type":{"variants":[{"kind":"reference","metadataPath":"Catalog.Items"}]}}});
        let PropertiesIntent::Metadata(changes) = decode(
            PropertiesSite::Metadata {
                kind: MetadataKind::Constant,
                source_kind: unica_source_contract::SourceSetKind::Configuration,
            },
            args,
        )
        .unwrap() else {
            unreachable!()
        };
        let MetaPropertyValue::Type(ty) = &changes.entries()[0].1 else {
            panic!("Type must stay structured")
        };
        assert!(
            matches!(&ty.variants[0], MetadataTypeVariant::Reference { metadata_path } if metadata_path.as_str() == "Catalog.Items")
        );
        assert_eq!(
            decode(
                PropertiesSite::Metadata {
                    kind: MetadataKind::Constant,
                    source_kind: unica_source_contract::SourceSetKind::Configuration
                },
                json!({"values":{"Type":{"variants":[{"kind":"boolean","extra":true}]}}})
            )
            .unwrap_err()
            .path,
            "ops[7].args.values.Type.variants[0].extra"
        );
    }

    #[test]
    fn declared_optional_fields_defaults_and_alias_groups_cannot_escape_consumption() {
        let site = PropertiesSite::Role;
        let args = json!({"values":{"Comment":"x"}});
        assert!(decode(site, args.clone()).is_ok());
        let baseline = PropertiesOperation::Set.contract(site);
        let mut mutations = Vec::new();
        let mut schema = baseline.schema.clone();
        schema["properties"]["forgotten"] = json!({"type":"boolean"});
        mutations.push((schema, "ops[7].args.forgotten"));
        let mut schema = baseline.schema.clone();
        schema["properties"]["values"]["properties"]["Forgotten"] = json!({"type":"boolean"});
        mutations.push((schema, "ops[7].args.values.Forgotten"));
        let mut schema = baseline.schema.clone();
        schema["properties"]["values"]["properties"]["Comment"]["type"] = json!("boolean");
        mutations.push((schema, "ops[7].args.values.Comment"));
        let mut schema = baseline.schema.clone();
        schema["properties"]["values"]["properties"]["Comment"]["enum"] = json!(["different"]);
        mutations.push((schema, "ops[7].args.values.Comment"));
        let mut schema = baseline.schema.clone();
        schema["properties"]["values"]["required"] = json!(["Synonym"]);
        mutations.push((schema, "ops[7].args.values.Synonym"));
        let mut schema = baseline.schema.clone();
        schema["properties"]["values"]["properties"]["Synonym"]["default"] =
            json!("ignored default");
        mutations.push((schema, "ops[7].args.values.Synonym"));
        let mut schema = baseline.schema.clone();
        schema["properties"]["values"]["x-unica-alias-groups"] =
            json!([["Synonym", "synonym", "Comment", "comment"]]);
        mutations.push((schema, "ops[7].args.values.Synonym"));
        let mut schema = baseline.schema.clone();
        schema["properties"]["values"]["x-unica-alias-groups"][0] =
            json!(["Synonym", "synonym", "newAlias"]);
        mutations.push((schema, "ops[7].args.values.Synonym"));
        for (schema, expected_path) in mutations {
            let contract = OperationContract {
                schema,
                ..PropertiesOperation::Set.contract(site)
            };
            let error = decode_with_contract(
                PropertiesOperation::Set,
                site,
                &args,
                "ops[7].args",
                &contract,
            )
            .unwrap_err();
            assert_eq!(error.path, expected_path, "{}", error.message);
        }
    }
}
