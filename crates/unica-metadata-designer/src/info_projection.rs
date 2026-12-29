#[cfg(any(test, feature = "test-support"))]
use roxmltree::Document;
use unica_address::source_target::MetadataAddress;
#[cfg(any(test, feature = "test-support"))]
use unica_metadata::META_INFO_PROPERTY_NAMES;
use unica_metadata::{
    DateFractions, MetaCalculationSchedule, MetaCharacteristic, MetaCharacteristicTypes,
    MetaCharacteristicValues, MetaDiagnostic, MetaDiagnosticCode, MetaExpandedName, MetaHttpMethod,
    MetaHttpUrlTemplate, MetaInfoDeclarations, MetaInfoDetails, MetaInfoPropertyValueKind,
    MetaLocalizedText, MetaObservedProperty, MetaObservedPropertyValue, MetaPicture,
    MetaScheduledMethod, MetaStandardAttribute, MetaStandardTabularSection, MetaTransferDirection,
    MetaWebServiceOperation, MetaWebServiceParameter, MetaXdtoPackage, MetadataKind, NumberSign,
    ObservedMetadataType, ObservedMetadataTypeVariant, StringLengthMode,
    META_INFO_PROPERTY_PROFILE,
};
use unica_xml_format::names::xml_ncname_is_valid;

const DATA_CORE_NAMESPACE: &str = "http://v8.1c.ru/8.1/data/core";
const CURRENT_CONFIG_NAMESPACE: &str = "http://v8.1c.ru/8.1/data/enterprise/current-config";
pub const MD_CLASSES_NAMESPACE: &str = "http://v8.1c.ru/8.3/MDClasses";
pub const READABLE_NAMESPACE: &str = "http://v8.1c.ru/8.3/xcf/readable";
const XML_SCHEMA_NAMESPACE: &str = "http://www.w3.org/2001/XMLSchema";
const XML_SCHEMA_INSTANCE_NAMESPACE: &str = "http://www.w3.org/2001/XMLSchema-instance";

pub fn invalid_observed_type(message: impl Into<String>) -> MetaDiagnostic {
    MetaDiagnostic::error(MetaDiagnosticCode::ValidationFailed, message).with_field("type")
}

pub fn unsupported_observed_type(message: impl Into<String>) -> MetaDiagnostic {
    MetaDiagnostic::error(MetaDiagnosticCode::ProviderUnavailable, message).with_field("type")
}

pub fn direct_child_with_namespace<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    namespace: &str,
    local_name: &str,
) -> Option<roxmltree::Node<'a, 'input>> {
    node.children().find(|child| {
        child.is_element()
            && child.tag_name().namespace() == Some(namespace)
            && child.tag_name().name() == local_name
    })
}

pub fn direct_children_with_namespace<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    namespace: &str,
    local_name: &str,
) -> Vec<roxmltree::Node<'a, 'input>> {
    node.children()
        .filter(|child| {
            child.is_element()
                && child.tag_name().namespace() == Some(namespace)
                && child.tag_name().name() == local_name
        })
        .collect()
}

pub fn direct_md_child<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    local_name: &str,
) -> Option<roxmltree::Node<'a, 'input>> {
    direct_child_with_namespace(node, MD_CLASSES_NAMESPACE, local_name)
}

pub fn direct_md_child_text(node: roxmltree::Node<'_, '_>, local_name: &str) -> Option<String> {
    direct_md_child(node, local_name).map(direct_text_content)
}

pub fn unique_direct_md_child<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    local_name: &str,
) -> Option<roxmltree::Node<'a, 'input>> {
    let children = direct_children_with_namespace(node, MD_CLASSES_NAMESPACE, local_name);
    let [child] = children.as_slice() else {
        return None;
    };
    Some(*child)
}

pub fn unique_direct_md_text(node: roxmltree::Node<'_, '_>, local_name: &str) -> Option<String> {
    let child = unique_direct_md_child(node, local_name)?;
    strict_text_leaf_is_valid(child).then(|| direct_text_content(child))
}

/// Parse a writer-side metadata type fragment into the read-side algebra.
///
/// Existing writer callers pass one of three historical fragment shapes:
/// `Properties`, its direct `Type` container, or the direct `v8:*` children of
/// that container. The wrapper supplies only the namespaces inherited from the
/// descriptor root; the node parser below still validates exact expanded names
/// and container shape.
#[cfg(any(test, feature = "test-support"))]
pub fn parse_observed_metadata_type(
    properties_text: &str,
) -> Result<ObservedMetadataType, MetaDiagnostic> {
    const WRAPPER_START: &str = r#"<Root xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config">"#;
    let wrapped = format!("{WRAPPER_START}{properties_text}</Root>");
    let document = Document::parse(&wrapped)
        .map_err(|_| invalid_observed_type("metadata element properties are not valid XML"))?;
    let root = document.root_element();
    let elements = root
        .children()
        .filter(roxmltree::Node::is_element)
        .collect::<Vec<_>>();
    match elements.as_slice() {
        [properties]
            if properties.tag_name().namespace() == Some(MD_CLASSES_NAMESPACE)
                && properties.tag_name().name() == "Properties" =>
        {
            parse_observed_metadata_type_node(*properties)
        }
        [type_container]
            if type_container.tag_name().namespace() == Some(MD_CLASSES_NAMESPACE)
                && type_container.tag_name().name() == "Type" =>
        {
            parse_observed_metadata_type_container_node(*type_container)
        }
        [] => Err(invalid_observed_type(
            "metadata element properties are missing",
        )),
        _ => parse_observed_metadata_type_container_node(root),
    }
}

pub fn parse_observed_metadata_type_node(
    properties: roxmltree::Node<'_, '_>,
) -> Result<ObservedMetadataType, MetaDiagnostic> {
    let type_containers = direct_children_with_namespace(properties, MD_CLASSES_NAMESPACE, "Type");
    let [type_container] = type_containers.as_slice() else {
        return Err(invalid_observed_type(
            "metadata properties must contain exactly one direct Type",
        ));
    };
    parse_observed_metadata_type_container_node(*type_container)
}

pub fn parse_observed_metadata_type_container_node(
    type_container: roxmltree::Node<'_, '_>,
) -> Result<ObservedMetadataType, MetaDiagnostic> {
    if type_container.attributes().len() != 0 || !node_has_only_whitespace_text(type_container) {
        return Err(invalid_observed_type(
            "existing metadata Type container is malformed",
        ));
    }
    parse_observed_metadata_type_contents_node(type_container, false)
}

pub fn parse_observed_predefined_type_node(
    type_container: roxmltree::Node<'_, '_>,
) -> Result<ObservedMetadataType, MetaDiagnostic> {
    if !node_has_only_whitespace_text(type_container) {
        return Err(invalid_observed_type(
            "existing predefined Type container is malformed",
        ));
    }
    parse_observed_metadata_type_contents_node(type_container, true)
}

pub fn parse_observed_metadata_type_contents_node(
    type_container: roxmltree::Node<'_, '_>,
    allow_predefined_extensions: bool,
) -> Result<ObservedMetadataType, MetaDiagnostic> {
    let allowed_type_children = [
        "Type",
        "TypeSet",
        "TypeId",
        "StringQualifiers",
        "NumberQualifiers",
        "DateQualifiers",
        "BinaryDataQualifiers",
    ];
    if !allow_predefined_extensions
        && type_container
            .children()
            .filter(roxmltree::Node::is_element)
            .any(|child| {
                child.tag_name().namespace() != Some(DATA_CORE_NAMESPACE)
                    || !allowed_type_children.contains(&child.tag_name().name())
            })
    {
        return Err(unsupported_observed_type(
            "existing metadata Type contains an unsupported child",
        ));
    }

    let qualifier_text = |container: &str, name: &str| -> Option<String> {
        direct_child_with_namespace(type_container, DATA_CORE_NAMESPACE, container)
            .and_then(|node| direct_child_with_namespace(node, DATA_CORE_NAMESPACE, name))
            .map(direct_text_content)
    };
    let qualifier_u32 = |container: &str, name: &str| -> Result<u32, MetaDiagnostic> {
        qualifier_text(container, name).map_or(Ok(0), |value| {
            value.parse().map_err(|_| {
                invalid_observed_type(format!(
                    "existing metadata type has malformed {container}.{name}"
                ))
            })
        })
    };

    let mut seen_qualifier_containers = std::collections::HashSet::new();
    for container in type_container.children().filter(|node| {
        node.is_element()
            && node.tag_name().namespace() == Some(DATA_CORE_NAMESPACE)
            && matches!(
                node.tag_name().name(),
                "StringQualifiers" | "NumberQualifiers" | "DateQualifiers" | "BinaryDataQualifiers"
            )
    }) {
        let allowed = match container.tag_name().name() {
            "StringQualifiers" | "BinaryDataQualifiers" => &["Length", "AllowedLength"][..],
            "NumberQualifiers" => &["Digits", "FractionDigits", "AllowedSign"][..],
            "DateQualifiers" => &["DateFractions"][..],
            _ => unreachable!(),
        };
        let mut seen = std::collections::HashSet::new();
        if container.attributes().len() != 0
            || !node_has_only_whitespace_text(container)
            || !seen_qualifier_containers.insert(container.tag_name().name())
            || container
                .children()
                .filter(roxmltree::Node::is_element)
                .any(|child| {
                    child.tag_name().namespace() != Some(DATA_CORE_NAMESPACE)
                        || !allowed.contains(&child.tag_name().name())
                        || !seen.insert(child.tag_name().name())
                        || child.attributes().len() != 0
                        || child.children().any(|nested| nested.is_element())
                })
        {
            return Err(invalid_observed_type(
                "existing metadata type qualifier structure is malformed",
            ));
        }
        if seen.len() != allowed.len() {
            return Err(invalid_observed_type(
                "existing metadata type qualifier is incomplete",
            ));
        }
    }

    let mut variants = Vec::new();
    let mut expected_qualifiers = std::collections::HashSet::new();
    for node in type_container.children().filter(|node| {
        node.is_element()
            && node.tag_name().namespace() == Some(DATA_CORE_NAMESPACE)
            && matches!(node.tag_name().name(), "Type" | "TypeSet" | "TypeId")
    }) {
        if node.attributes().len() != 0 || node.children().any(|child| child.is_element()) {
            return Err(invalid_observed_type(
                "existing metadata type QName must contain text only",
            ));
        }
        let value = direct_text_content(node);
        if node.tag_name().name() == "TypeId" {
            // An extension names a type of the extended configuration by the
            // UUID of its generated type (#1361); keep it verbatim.
            let type_id = value.trim();
            if !crate::validation::is_guid(type_id) {
                return Err(invalid_observed_type(
                    "existing metadata type identifier is not a UUID",
                ));
            }
            if variants.iter().any(|variant| {
                matches!(variant, ObservedMetadataTypeVariant::TypeId { type_id: seen }
                    if seen.eq_ignore_ascii_case(type_id))
            }) {
                return Err(invalid_observed_type(
                    "existing metadata type identifier is duplicated",
                ));
            }
            variants.push(ObservedMetadataTypeVariant::TypeId {
                type_id: type_id.to_string(),
            });
            continue;
        }
        let (namespace, local_name) = expand_observed_type_qname(node, value.trim())?;
        match (namespace.as_str(), local_name.as_str()) {
            (XML_SCHEMA_NAMESPACE, "string") => {
                expected_qualifiers.insert("StringQualifiers");
            }
            (XML_SCHEMA_NAMESPACE, "decimal") => {
                expected_qualifiers.insert("NumberQualifiers");
            }
            (XML_SCHEMA_NAMESPACE, "dateTime") => {
                expected_qualifiers.insert("DateQualifiers");
            }
            (XML_SCHEMA_NAMESPACE, "binary" | "base64Binary") => {
                expected_qualifiers.insert("BinaryDataQualifiers");
            }
            _ => {}
        }
        let variant = if node.tag_name().name() == "TypeSet" {
            if namespace != CURRENT_CONFIG_NAMESPACE {
                return Err(invalid_observed_type(
                    "existing defined type uses an unsupported namespace",
                ));
            }
            if local_name == "ExchangePlanRef" {
                variants.push(ObservedMetadataTypeVariant::ReferenceFamily {
                    type_name: local_name,
                    namespace_uri: namespace,
                });
                continue;
            }
            if let Some(chart) = local_name.strip_prefix("Characteristic.") {
                // `cfg:Characteristic.X` is the type set of a chart of
                // characteristic types: read it, never rewrite it.
                let metadata_path =
                    MetadataAddress::parse_logical(&format!("ChartOfCharacteristicTypes.{chart}"))
                        .map_err(|_| {
                            invalid_observed_type(
                                "existing characteristic type set is not a metadata address",
                            )
                        })?;
                variants.push(ObservedMetadataTypeVariant::CharacteristicTypes { metadata_path });
                continue;
            }
            let metadata_path =
                MetadataAddress::parse_logical(&local_name).map_err(
                    |_| invalid_observed_type(format!(
                        "TypeSet QName {{{namespace}}}{local_name} is not supported by this format profile; complete type composition is unavailable"
                    )),
                )?;
            if metadata_path.segments().next() != Some("DefinedType")
                || metadata_path.segments().count() != 2
            {
                return Err(invalid_observed_type(
                    "existing type set does not target a defined type",
                ));
            }
            ObservedMetadataTypeVariant::DefinedType { metadata_path }
        } else {
            match (namespace.as_str(), local_name.as_str()) {
                (XML_SCHEMA_NAMESPACE, "string") => ObservedMetadataTypeVariant::String {
                    length: qualifier_u32("StringQualifiers", "Length")?,
                    allowed_length: match qualifier_text("StringQualifiers", "AllowedLength")
                        .as_deref()
                    {
                        Some("Fixed") => StringLengthMode::Fixed,
                        Some("Variable") | None => StringLengthMode::Variable,
                        Some(_) => {
                            return Err(invalid_observed_type(
                                "existing string length mode is unsupported",
                            ))
                        }
                    },
                },
                (XML_SCHEMA_NAMESPACE, "decimal") => ObservedMetadataTypeVariant::Number {
                    digits: qualifier_u32("NumberQualifiers", "Digits")?,
                    fraction: qualifier_u32("NumberQualifiers", "FractionDigits")?,
                    sign: match qualifier_text("NumberQualifiers", "AllowedSign").as_deref() {
                        Some("Nonnegative") => NumberSign::NonNegative,
                        Some("Any") | None => NumberSign::Any,
                        Some(_) => {
                            return Err(invalid_observed_type(
                                "existing number sign mode is unsupported",
                            ))
                        }
                    },
                },
                (XML_SCHEMA_NAMESPACE, "boolean") => ObservedMetadataTypeVariant::Boolean,
                (XML_SCHEMA_NAMESPACE, "dateTime") => ObservedMetadataTypeVariant::Date {
                    fractions: match qualifier_text("DateQualifiers", "DateFractions").as_deref() {
                        Some("Date") => DateFractions::Date,
                        Some("Time") => DateFractions::Time,
                        Some("DateTime") | None => DateFractions::DateTime,
                        Some(_) => {
                            return Err(invalid_observed_type(
                                "existing date fractions mode is unsupported",
                            ))
                        }
                    },
                },
                (XML_SCHEMA_NAMESPACE, "binary" | "base64Binary") => {
                    ObservedMetadataTypeVariant::BinaryData {
                        length: qualifier_u32("BinaryDataQualifiers", "Length")?,
                        allowed_length: match qualifier_text(
                            "BinaryDataQualifiers",
                            "AllowedLength",
                        )
                        .as_deref()
                        {
                            Some("Fixed") => StringLengthMode::Fixed,
                            Some("Variable") | None => StringLengthMode::Variable,
                            Some(_) => {
                                return Err(invalid_observed_type(
                                    "existing binary length mode is unsupported",
                                ))
                            }
                        },
                    }
                }
                (DATA_CORE_NAMESPACE, "ValueStorage") => ObservedMetadataTypeVariant::ValueStorage,
                (DATA_CORE_NAMESPACE, "FixedStructure") => {
                    ObservedMetadataTypeVariant::FixedStructure
                }
                (DATA_CORE_NAMESPACE, "UUID") => ObservedMetadataTypeVariant::Uuid,
                (CURRENT_CONFIG_NAMESPACE, raw) => parse_generated_observed_type(raw)?,
                _ => {
                    return Err(invalid_observed_type(format!(
                        "Type QName {{{namespace}}}{local_name} is not supported by this format profile; complete type composition is unavailable"
                    )))
                }
            }
        };
        variants.push(variant);
    }
    // Platform 8.3.27 emits the default string type without an explicit
    // qualifier container for newly-created attributes. When a qualifier is
    // present it must be complete and belong to a matching primitive; an
    // omitted container means that primitive's canonical default values.
    if !seen_qualifier_containers.is_subset(&expected_qualifiers) {
        return Err(invalid_observed_type(
            "existing metadata type qualifiers do not match its primitive variants",
        ));
    }
    ObservedMetadataType::new(variants)
}

// The generated class remains distinct from the metadata address it names.
// Only the read algebra grows; managers and unknown classes remain unmodelled.
fn parse_generated_observed_type(raw: &str) -> Result<ObservedMetadataTypeVariant, MetaDiagnostic> {
    let unsupported = || {
        invalid_observed_type(format!(
        "Type QName {{{CURRENT_CONFIG_NAMESPACE}}}{raw} is not supported by this format profile; complete type composition is unavailable"
    ))
    };
    let (generated, name) = raw.split_once('.').ok_or_else(unsupported)?;
    let (kind, class) = if let Some(kind) = generated.strip_suffix("Ref") {
        (kind, "reference")
    } else if let Some(kind) = generated.strip_suffix("Object") {
        (kind, "object")
    } else if let Some(kind) = generated.strip_suffix("RecordSet") {
        (kind, "recordSet")
    } else {
        return Err(unsupported());
    };
    let metadata_path =
        MetadataAddress::parse_logical(&format!("{kind}.{name}")).map_err(|_| unsupported())?;
    if class != "reference" {
        let kind = MetadataKind::parse(kind).map_err(|_| unsupported())?;
        if !unica_metadata::identifier::is_1c_identifier(name)
            || !crate::layout::metadata_kind_value_types(kind).contains(&generated)
        {
            return Err(unsupported());
        }
    }
    Ok(match class {
        "object" => ObservedMetadataTypeVariant::Object { metadata_path },
        "recordSet" => ObservedMetadataTypeVariant::RecordSet { metadata_path },
        _ => ObservedMetadataTypeVariant::Reference { metadata_path },
    })
}

pub fn observed_type_is_strict_but_unmodelled(properties: roxmltree::Node<'_, '_>) -> bool {
    let containers = direct_children_with_namespace(properties, MD_CLASSES_NAMESPACE, "Type");
    let [container] = containers.as_slice() else {
        return false;
    };
    observed_type_container_is_strict_but_unmodelled(*container)
}

/// Тот же признак для контейнера типа с другим именем свойства,
/// например `CommandParameterType` общей команды.
pub fn observed_type_container_is_strict_but_unmodelled(
    container: roxmltree::Node<'_, '_>,
) -> bool {
    if container.attributes().len() != 0 || !node_has_only_whitespace_text(container) {
        return false;
    }
    let allowed_children = [
        "Type",
        "TypeSet",
        "StringQualifiers",
        "NumberQualifiers",
        "DateQualifiers",
        "BinaryDataQualifiers",
    ];
    if container
        .children()
        .filter(roxmltree::Node::is_element)
        .any(|child| {
            child.tag_name().namespace() != Some(DATA_CORE_NAMESPACE)
                || !allowed_children.contains(&child.tag_name().name())
        })
    {
        return false;
    }

    let mut seen_qualifiers = std::collections::HashSet::new();
    for qualifier in container.children().filter(|node| {
        node.is_element()
            && matches!(
                node.tag_name().name(),
                "StringQualifiers" | "NumberQualifiers" | "DateQualifiers" | "BinaryDataQualifiers"
            )
    }) {
        let allowed = match qualifier.tag_name().name() {
            "StringQualifiers" | "BinaryDataQualifiers" => &["Length", "AllowedLength"][..],
            "NumberQualifiers" => &["Digits", "FractionDigits", "AllowedSign"][..],
            "DateQualifiers" => &["DateFractions"][..],
            _ => return false,
        };
        let mut seen_children = std::collections::HashSet::new();
        if qualifier.attributes().len() != 0
            || !node_has_only_whitespace_text(qualifier)
            || !seen_qualifiers.insert(qualifier.tag_name().name())
            || qualifier
                .children()
                .filter(roxmltree::Node::is_element)
                .any(|leaf| {
                    leaf.tag_name().namespace() != Some(DATA_CORE_NAMESPACE)
                        || !allowed.contains(&leaf.tag_name().name())
                        || !seen_children.insert(leaf.tag_name().name())
                        || leaf.attributes().len() != 0
                        || leaf.children().any(|nested| nested.is_element())
                })
        {
            return false;
        }
        if seen_children.len() != allowed.len() {
            return false;
        }
        if qualifier
            .children()
            .filter(roxmltree::Node::is_element)
            .any(|leaf| {
                let value = direct_text_content(leaf);
                match leaf.tag_name().name() {
                    "Length" | "Digits" | "FractionDigits" => value.parse::<u32>().is_err(),
                    "AllowedLength" => !matches!(value.as_str(), "Fixed" | "Variable"),
                    "AllowedSign" => !matches!(value.as_str(), "Nonnegative" | "Any"),
                    "DateFractions" => !matches!(value.as_str(), "Date" | "Time" | "DateTime"),
                    _ => true,
                }
            })
        {
            return false;
        }
        let value = |name: &str| {
            direct_child_with_namespace(qualifier, DATA_CORE_NAMESPACE, name)
                .map(direct_text_content)
                .unwrap_or_default()
        };
        let semantically_invalid = match qualifier.tag_name().name() {
            "StringQualifiers" => {
                let length = value("Length").parse::<u32>().unwrap_or(u32::MAX);
                let allowed = value("AllowedLength");
                length > 1024 || (allowed == "Fixed" && length == 0)
            }
            "NumberQualifiers" => {
                let digits = value("Digits").parse::<u32>().unwrap_or(u32::MAX);
                let fraction = value("FractionDigits").parse::<u32>().unwrap_or(u32::MAX);
                digits > 38 || fraction > digits
            }
            "BinaryDataQualifiers" => value("AllowedLength") == "Fixed" && value("Length") == "0",
            "DateQualifiers" => false,
            _ => true,
        };
        if semantically_invalid {
            return false;
        }
    }

    let mut saw_variant = false;
    let mut variant_count = 0usize;
    let mut saw_value_storage = false;
    let mut saw_unknown = false;
    let mut seen_variants = std::collections::HashSet::new();
    let mut expected_qualifiers = std::collections::HashSet::new();
    for node in container.children().filter(|node| {
        node.is_element()
            && node.tag_name().namespace() == Some(DATA_CORE_NAMESPACE)
            && matches!(node.tag_name().name(), "Type" | "TypeSet")
    }) {
        saw_variant = true;
        variant_count += 1;
        if node.attributes().len() != 0 || node.children().any(|child| child.is_element()) {
            return false;
        }
        let value = direct_text_content(node);
        let Ok((namespace, local)) = expand_observed_type_qname(node, value.trim()) else {
            return false;
        };
        let canonical_local = match (namespace.as_str(), local.as_str()) {
            (XML_SCHEMA_NAMESPACE, "base64Binary") => "binary",
            _ => local.as_str(),
        };
        if !seen_variants.insert((
            node.tag_name().name(),
            namespace.clone(),
            canonical_local.to_string(),
        )) {
            return false;
        }
        if node.tag_name().name() == "TypeSet" {
            if namespace != CURRENT_CONFIG_NAMESPACE {
                return false;
            }
            if local == "ExchangePlanRef" {
                continue;
            }
            // Набор типов платформы (`AnyIBRef`, `CatalogRef`, `DocumentObject`,
            // `ConstantValueManager`…) синтаксически допустим, но не моделируется.
            if platform_type_set(&local) {
                saw_unknown = true;
                continue;
            }
            let Ok(address) = MetadataAddress::parse_logical(&local) else {
                return false;
            };
            if address.segments().next() != Some("DefinedType") || address.segments().count() != 2 {
                return false;
            }
            continue;
        }
        match (namespace.as_str(), local.as_str()) {
            (XML_SCHEMA_NAMESPACE, "string") => {
                expected_qualifiers.insert("StringQualifiers");
            }
            (XML_SCHEMA_NAMESPACE, "decimal") => {
                expected_qualifiers.insert("NumberQualifiers");
            }
            (XML_SCHEMA_NAMESPACE, "dateTime") => {
                expected_qualifiers.insert("DateQualifiers");
            }
            (XML_SCHEMA_NAMESPACE, "binary" | "base64Binary") => {
                expected_qualifiers.insert("BinaryDataQualifiers");
            }
            _ => {}
        }
        if namespace == CURRENT_CONFIG_NAMESPACE {
            if let Some((generated, name)) = local.split_once('.') {
                if (generated.ends_with("Object") || generated.ends_with("RecordSet"))
                    && !unica_metadata::identifier::is_1c_identifier(name)
                {
                    return false;
                }
            }
        }
        let known = match (namespace.as_str(), local.as_str()) {
            (
                XML_SCHEMA_NAMESPACE,
                "string" | "decimal" | "boolean" | "dateTime" | "binary" | "base64Binary",
            ) => true,
            (DATA_CORE_NAMESPACE, "ValueStorage") => {
                saw_value_storage = true;
                true
            }
            (DATA_CORE_NAMESPACE, "UUID") => true,
            (CURRENT_CONFIG_NAMESPACE, raw) => parse_generated_observed_type(raw).is_ok(),
            (XML_SCHEMA_NAMESPACE | DATA_CORE_NAMESPACE, _) => false,
            _ => return false,
        };
        saw_unknown |= !known;
    }
    saw_variant
        && saw_unknown
        && !(saw_value_storage && variant_count != 1)
        && seen_qualifiers.is_subset(&expected_qualifiers)
}

/// Наборы типов платформы без имени объекта, сверенные с выгрузкой 8.3.27:
/// все ссылки базы, ссылки, объекты или наборы записей одного вида, менеджер
/// значения константы.
const PLATFORM_TYPE_SETS: &[&str] = &[
    "AnyRef",
    "AnyIBRef",
    "CatalogRef",
    "DocumentRef",
    "EnumRef",
    "ExchangePlanRef",
    "ChartOfCharacteristicTypesRef",
    "ChartOfAccountsRef",
    "ChartOfCalculationTypesRef",
    "BusinessProcessRef",
    "TaskRef",
    "CatalogObject",
    "DocumentObject",
    "ExchangePlanObject",
    "ChartOfCharacteristicTypesObject",
    "ChartOfAccountsObject",
    "ChartOfCalculationTypesObject",
    "BusinessProcessObject",
    "TaskObject",
    "InformationRegisterRecordSet",
    "AccumulationRegisterRecordSet",
    "AccountingRegisterRecordSet",
    "CalculationRegisterRecordSet",
    "SequenceRecordSet",
    "RecalculationRecordSet",
    "ConstantValueManager",
];

fn platform_type_set(local: &str) -> bool {
    PLATFORM_TYPE_SETS.contains(&local)
}

pub fn expand_observed_type_qname(
    node: roxmltree::Node<'_, '_>,
    raw: &str,
) -> Result<(String, String), MetaDiagnostic> {
    let (prefix, local_name) = raw.split_once(':').ok_or_else(|| {
        invalid_observed_type("existing metadata type is not a namespace-qualified name")
    })?;
    if !xml_ncname_is_valid(prefix) || !xml_ncname_is_valid(local_name) {
        return Err(invalid_observed_type(
            "existing metadata type qualified name is malformed",
        ));
    }
    let namespace = node.lookup_namespace_uri(Some(prefix)).ok_or_else(|| {
        invalid_observed_type("existing metadata type namespace prefix is not declared")
    })?;
    Ok((namespace.to_string(), local_name.to_string()))
}

pub fn project_meta_info_details(
    kind: MetadataKind,
    properties: Option<roxmltree::Node<'_, '_>>,
    child_objects: Option<roxmltree::Node<'_, '_>>,
    target: &MetadataAddress,
    diagnostics: &mut Vec<MetaDiagnostic>,
) -> MetaInfoDetails {
    let mut observed_type = || {
        let properties = properties?;
        let type_node = direct_md_child(properties, "Type")?;
        if node_is_empty_placeholder(type_node) {
            return None;
        }
        match parse_observed_metadata_type_node(properties) {
            Ok(value) => Some(value),
            Err(diagnostic) => {
                let diagnostic = if observed_type_is_strict_but_unmodelled(properties) {
                    MetaDiagnostic::warning(
                        MetaDiagnosticCode::ValidationWarning,
                        format!(
                            "metadata type composition is incomplete: {}",
                            diagnostic.message
                        ),
                    )
                } else {
                    MetaDiagnostic::error(diagnostic.code, diagnostic.message)
                };
                diagnostics.push(
                    diagnostic
                        .with_metadata_path(target.clone())
                        .with_field("details.type"),
                );
                None
            }
        }
    };

    let diagnostic = |error: ProjectionError, diagnostics: &mut Vec<MetaDiagnostic>| {
        diagnostics.push(
            MetaDiagnostic::error(error.code, error.message)
                .with_metadata_path(target.clone())
                .with_field(error.field),
        );
    };

    match kind {
        MetadataKind::Constant => MetaInfoDetails::Constant {
            r#type: observed_type(),
        },
        MetadataKind::DefinedType => MetaInfoDetails::DefinedType {
            r#type: observed_type(),
        },
        MetadataKind::ChartOfCharacteristicTypes => MetaInfoDetails::ChartOfCharacteristicTypes {
            r#type: observed_type(),
        },
        MetadataKind::ChartOfCalculationTypes => {
            let base_calculation_types = properties
                .and_then(|node| unique_direct_md_child(node, "BaseCalculationTypes"))
                .map(|node| {
                    parse_metadata_object_refs(
                        node,
                        "details.baseCalculationTypes",
                        "ChartOfCalculationTypes",
                    )
                });
            let base_calculation_types = match base_calculation_types {
                Some(Ok(value)) => Some(value),
                Some(Err(error)) => {
                    diagnostic(error, diagnostics);
                    None
                }
                None => None,
            };
            MetaInfoDetails::ChartOfCalculationTypes {
                base_calculation_types,
            }
        }
        MetadataKind::DocumentJournal => {
            let registered_documents = properties
                .and_then(|node| unique_direct_md_child(node, "RegisteredDocuments"))
                .map(|node| {
                    parse_metadata_object_refs(node, "details.registeredDocuments", "Document")
                });
            let registered_documents = match registered_documents {
                Some(Ok(value)) => Some(value),
                Some(Err(error)) => {
                    diagnostic(error, diagnostics);
                    None
                }
                None => None,
            };
            MetaInfoDetails::DocumentJournal {
                registered_documents,
            }
        }
        MetadataKind::ScheduledJob => {
            let method = properties
                .and_then(|node| unique_direct_md_text(node, "MethodName"))
                .filter(|value| !value.trim().is_empty())
                .and_then(|value| {
                    let parts = value.split('.').collect::<Vec<_>>();
                    let (module, method) = match parts.as_slice() {
                        ["CommonModule", module, method] => (*module, *method),
                        _ => {
                            diagnostic(
                                ProjectionError::malformed(
                                    "details.method",
                                    "scheduled job method must name a common module and procedure",
                                ),
                                diagnostics,
                            );
                            return None;
                        }
                    };
                    if !unica_metadata::identifier::is_1c_identifier(module)
                        || !unica_metadata::identifier::is_1c_identifier(method)
                    {
                        diagnostic(
                            ProjectionError::malformed(
                                "details.method",
                                "scheduled job method contains an invalid identifier",
                            ),
                            diagnostics,
                        );
                        return None;
                    }
                    let metadata_path =
                        MetadataAddress::parse_logical(&format!("CommonModule.{module}")).ok()?;
                    Some(MetaScheduledMethod {
                        metadata_path,
                        method: method.to_string(),
                    })
                });
            MetaInfoDetails::ScheduledJob { method }
        }
        MetadataKind::CalculationRegister => {
            let schedule = properties.and_then(|properties| {
                let values = [
                    unique_direct_md_text(properties, "Schedule"),
                    unique_direct_md_text(properties, "ScheduleValue"),
                    unique_direct_md_text(properties, "ScheduleDate"),
                ];
                if values
                    .iter()
                    .all(|value| value.as_deref().is_none_or(str::is_empty))
                {
                    return None;
                }
                let [Some(register), Some(value_field), Some(date_field)] = values else {
                    diagnostic(
                        ProjectionError::malformed(
                            "details.schedule",
                            "calculation register schedule must contain all three logical targets",
                        ),
                        diagnostics,
                    );
                    return None;
                };
                let Ok(register_address) = MetadataAddress::parse_logical(&register,
                ) else {
                    diagnostic(
                        ProjectionError::malformed(
                            "details.schedule.register",
                            "calculation register schedule target is not a metadata address",
                        ),
                        diagnostics,
                    );
                    return None;
                };
                if register_address.segments().next() != Some("InformationRegister")
                    || !schedule_field_matches(&register, &value_field, "Resource")
                    || !schedule_field_matches(&register, &date_field, "Dimension")
                {
                    diagnostic(
                        ProjectionError::malformed(
                            "details.schedule",
                            "calculation register schedule fields do not belong to the schedule register",
                        ),
                        diagnostics,
                    );
                    return None;
                }
                Some(MetaCalculationSchedule {
                    register: register_address,
                    value_field,
                    date_field,
                })
            });
            MetaInfoDetails::CalculationRegister { schedule }
        }
        MetadataKind::HTTPService => {
            let url_templates = child_objects.map(|child_objects| {
                ensure_only_direct_md_children(
                    child_objects,
                    &["URLTemplate"],
                    "details.urlTemplates",
                )?;
                direct_children_with_namespace(child_objects, MD_CLASSES_NAMESPACE, "URLTemplate")
                    .into_iter()
                    .enumerate()
                    .map(|(index, node)| parse_http_template(node, index))
                    .collect::<Result<Vec<_>, _>>()
            });
            let url_templates = match url_templates {
                Some(Ok(value)) => Some(value),
                Some(Err(error)) => {
                    diagnostic(error, diagnostics);
                    None
                }
                None => None,
            };
            MetaInfoDetails::HTTPService { url_templates }
        }
        MetadataKind::WebService => {
            let xdto_packages = properties
                .and_then(|node| unique_direct_md_child(node, "XDTOPackages"))
                .map(parse_xdto_packages);
            let xdto_packages = match xdto_packages {
                Some(Ok(value)) => Some(value),
                Some(Err(error)) => {
                    diagnostic(error, diagnostics);
                    None
                }
                None => None,
            };
            let operations = child_objects.map(|child_objects| {
                ensure_only_direct_md_children(
                    child_objects,
                    &["Operation"],
                    "details.operations",
                )?;
                direct_children_with_namespace(child_objects, MD_CLASSES_NAMESPACE, "Operation")
                    .into_iter()
                    .enumerate()
                    .map(|(index, node)| parse_web_operation(node, index))
                    .collect::<Result<Vec<_>, _>>()
            });
            let operations = match operations {
                Some(Ok(value)) => Some(value),
                Some(Err(error)) => {
                    diagnostic(error, diagnostics);
                    None
                }
                None => None,
            };
            MetaInfoDetails::WebService {
                xdto_packages,
                operations,
            }
        }
        MetadataKind::CommandGroup => {
            let picture = properties
                .map(|node| direct_meta_info_property(node, kind.as_str(), "Picture"))
                .transpose()
                .map(Option::flatten)
                .map_err(|error| error.message)
                .and_then(|node| {
                    node.map(parse_picture_node)
                        .transpose()
                        .map(Option::flatten)
                });
            let picture = match picture {
                Ok(picture) => picture,
                Err(message) => {
                    diagnostics.push(
                        MetaDiagnostic::error(MetaDiagnosticCode::ValidationFailed, message)
                            .with_metadata_path(target.clone())
                            .with_field("details.picture"),
                    );
                    None
                }
            };
            MetaInfoDetails::CommandGroup { picture }
        }
        _ => MetaInfoDetails::empty(kind),
    }
}

pub fn project_meta_info_declarations(
    kind: MetadataKind,
    properties: Option<roxmltree::Node<'_, '_>>,
    target: &MetadataAddress,
    diagnostics: &mut Vec<MetaDiagnostic>,
) -> MetaInfoDeclarations {
    let Some(properties) = properties else {
        return MetaInfoDeclarations::default();
    };

    let profile = MetaInfoKindProfile::new(kind);
    let standard_attributes = if profile.property_route("StandardAttributes")
        == Some(MetaInfoPropertyRoute::Declarations)
    {
        Some(project_declaration(
            properties,
            "StandardAttributes",
            "standardAttributes",
            parse_standard_attributes,
            target,
            diagnostics,
        ))
    } else {
        None
    };
    let characteristics =
        if profile.property_route("Characteristics") == Some(MetaInfoPropertyRoute::Declarations) {
            Some(project_declaration(
                properties,
                "Characteristics",
                "characteristics",
                parse_characteristics,
                target,
                diagnostics,
            ))
        } else {
            None
        };
    let standard_tabular_sections = if profile.property_route("StandardTabularSections")
        == Some(MetaInfoPropertyRoute::Declarations)
    {
        Some(project_declaration(
            properties,
            "StandardTabularSections",
            "standardTabularSections",
            parse_standard_tabular_sections,
            target,
            diagnostics,
        ))
    } else {
        None
    };
    MetaInfoDeclarations {
        standard_attributes,
        characteristics,
        standard_tabular_sections,
    }
}

pub(crate) fn implicit_document_standard_attributes(
    kind: MetadataKind,
    properties: Option<roxmltree::Node<'_, '_>>,
    source: Option<unica_source_contract::SourceSetKind>,
) -> Option<Vec<MetaStandardAttribute>> {
    let properties = properties?;
    if kind != MetadataKind::Document
        || source != Some(unica_source_contract::SourceSetKind::Configuration)
        || properties
            .children()
            .filter(roxmltree::Node::is_element)
            .any(|child| {
                matches!(
                    child.tag_name().name(),
                    "StandardAttributes" | "ObjectBelonging" | "ExtendedConfigurationObject"
                )
            })
    {
        return None;
    }
    // Standard document fields exist even when the platform omits property
    // overrides. The registry supplies their names, never property defaults.
    Some(
        crate::template_catalog::metadata_standard_attribute_names(kind.as_str())
            .iter()
            .map(|name| MetaStandardAttribute {
                name: (*name).to_owned(),
                properties: Vec::new(),
            })
            .collect(),
    )
}

pub fn project_declaration<T>(
    properties: roxmltree::Node<'_, '_>,
    name: &str,
    public_field: &str,
    parser: fn(roxmltree::Node<'_, '_>) -> Result<T, ProjectionError>,
    target: &MetadataAddress,
    diagnostics: &mut Vec<MetaDiagnostic>,
) -> Option<T> {
    let node = unique_direct_md_child(properties, name)?;
    match parser(node) {
        Ok(value) => Some(value),
        Err(error) => {
            diagnostics.push(
                MetaDiagnostic::error(error.code, error.message)
                    .with_metadata_path(target.clone())
                    .with_field(if error.field.is_empty() {
                        public_field.to_string()
                    } else {
                        error.field
                    }),
            );
            None
        }
    }
}

pub fn schedule_field_matches(register: &str, field: &str, expected_kind: &str) -> bool {
    let Some(rest) = field
        .strip_prefix(register)
        .and_then(|value| value.strip_prefix('.'))
    else {
        return false;
    };
    let Some((kind, name)) = rest.split_once('.') else {
        return false;
    };
    kind == expected_kind
        && unica_metadata::identifier::is_1c_identifier(name)
        && !name.contains('.')
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionError {
    pub field: String,
    pub message: String,
    pub code: MetaDiagnosticCode,
}

impl ProjectionError {
    fn malformed(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
            code: MetaDiagnosticCode::ValidationFailed,
        }
    }

    fn unsupported(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
            code: MetaDiagnosticCode::ProviderUnavailable,
        }
    }
}

impl From<(String, String)> for ProjectionError {
    fn from((field, message): (String, String)) -> Self {
        Self::malformed(field, message)
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn validate_meta_info_profile(
    kind: MetadataKind,
    properties: Option<roxmltree::Node<'_, '_>>,
    child_objects: Option<roxmltree::Node<'_, '_>>,
) -> Result<(), ProjectionError> {
    match meta_info_profile_errors(kind, properties, child_objects)
        .into_iter()
        .next()
    {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

pub fn meta_info_profile_errors(
    kind: MetadataKind,
    properties: Option<roxmltree::Node<'_, '_>>,
    child_objects: Option<roxmltree::Node<'_, '_>>,
) -> Vec<ProjectionError> {
    let mut errors = Vec::new();
    if child_objects.is_some() && !super::format_contract::kind_declares_child_objects(kind) {
        errors.push(ProjectionError::unsupported(
            "collections",
            format!(
                "{} does not declare a ChildObjects container in platform 8.3.27",
                kind.as_str()
            ),
        ));
    }
    if let Some(properties) = properties {
        let mut seen_properties = std::collections::HashSet::new();
        for child in properties.children().filter(roxmltree::Node::is_element) {
            let name = child.tag_name().name();
            if child.tag_name().namespace() != Some(MD_CLASSES_NAMESPACE) {
                errors.push(ProjectionError::unsupported(
                    format!("properties.{name}"),
                    format!(
                        "{} contains a foreign-namespace property `{name}`",
                        kind.as_str()
                    ),
                ));
                continue;
            }
            if !seen_properties.insert(name) {
                errors.push(ProjectionError::unsupported(
                    format!("properties.{name}"),
                    format!("{} contains a duplicate property `{name}`", kind.as_str()),
                ));
                continue;
            }
            if META_INFO_PROPERTY_PROFILE.resolve(kind, name).is_some() {
                if let Err(error) = observe_meta_info_property(properties, kind, name) {
                    errors.push(error);
                }
            } else {
                match MetaInfoKindProfile::new(kind).property_route(name) {
                    Some(MetaInfoPropertyRoute::Ignored(
                        MetaInfoIgnoredReason::ProvenEmptyPlaceholder,
                    )) if !node_is_empty_placeholder(child) => {
                        errors.push(ProjectionError::unsupported(
                            format!("properties.{name}"),
                            format!(
                                "{} contains unsupported semantic content in `{name}`",
                                kind.as_str()
                            ),
                        ))
                    }
                    Some(MetaInfoPropertyRoute::Identity)
                        if matches!(
                            name,
                            "ObjectBelonging"
                                | "ExtendedConfigurationObject"
                                | "ActionOnConfigurationObjectMissing"
                        ) =>
                    {
                        if let Err(error) = observe_meta_borrowing_property(properties, kind, name)
                        {
                            errors.push(error);
                        }
                    }
                    Some(MetaInfoPropertyRoute::Identity)
                    | Some(MetaInfoPropertyRoute::Details)
                        if matches!(
                            name,
                            "Name" | "MethodName" | "Schedule" | "ScheduleValue" | "ScheduleDate"
                        ) && !strict_text_leaf_is_valid(child) =>
                    {
                        errors.push(ProjectionError::malformed(
                            format!("properties.{name}"),
                            format!("{} contains malformed text in `{name}`", kind.as_str()),
                        ));
                    }
                    Some(_) => {}
                    None => errors.push(ProjectionError::unsupported(
                        format!("properties.{name}"),
                        format!(
                            "{} contains an unclassified property `{name}`",
                            kind.as_str(),
                        ),
                    )),
                }
            }
        }
    }
    if let Some(child_objects) = child_objects {
        for child in child_objects.children().filter(roxmltree::Node::is_element) {
            let name = child.tag_name().name();
            if child.tag_name().namespace() != Some(MD_CLASSES_NAMESPACE)
                || MetaInfoKindProfile::new(kind).child_route(name).is_none()
            {
                errors.push(ProjectionError::unsupported(
                    format!("collections.{name}"),
                    format!(
                        "{} contains an unclassified child object `{name}`",
                        kind.as_str()
                    ),
                ));
            }
        }
    }
    errors
}

pub fn project_optional_collection_item_properties(
    node: roxmltree::Node<'_, '_>,
    field: &str,
) -> Result<Vec<MetaObservedProperty>, ProjectionError> {
    let tag = node.tag_name().name();
    if !matches!(
        tag,
        "Recalculation" | "AccountingFlag" | "ExtDimensionAccountingFlag" | "AddressingAttribute"
    ) {
        return Ok(Vec::new());
    }
    if node.tag_name().namespace() != Some(MD_CLASSES_NAMESPACE)
        || node.attributes().len() > 1
        || node.attributes().any(|attribute| {
            attribute.namespace().is_some()
                || attribute.name() != "uuid"
                || uuid::Uuid::parse_str(attribute.value()).is_err()
        })
    {
        return Err(ProjectionError::unsupported(
            field,
            "metadata collection item has an unknown name, namespace, or attribute",
        ));
    }
    let element_children = node
        .children()
        .filter(roxmltree::Node::is_element)
        .collect::<Vec<_>>();
    if element_children.is_empty() {
        let value = direct_text_content(node);
        if tag != "Recalculation"
            || value.trim().is_empty()
            || !unica_metadata::identifier::is_1c_identifier(value.trim())
        {
            return Err(ProjectionError::malformed(
                format!("{field}.name"),
                "metadata collection reference has no proved identity",
            ));
        }
        return Ok(Vec::new());
    }
    let [properties] = element_children.as_slice() else {
        return Err(ProjectionError::unsupported(
            field,
            "metadata collection item contains unknown or duplicate nested structure",
        ));
    };
    if properties.tag_name().namespace() != Some(MD_CLASSES_NAMESPACE)
        || properties.tag_name().name() != "Properties"
        || properties.attributes().len() != 0
        || !node_has_only_whitespace_text(node)
        || !node_has_only_whitespace_text(*properties)
    {
        return Err(ProjectionError::unsupported(
            field,
            "metadata collection item Properties has unsupported structure",
        ));
    }
    let allowed = match tag {
        "Recalculation" => &["Name", "Synonym", "Comment"][..],
        "AddressingAttribute" => &[
            "Name",
            "Synonym",
            "Comment",
            "Type",
            "AddressingDimension",
            "PasswordMode",
            "Format",
            "EditFormat",
            "ToolTip",
            "MarkNegatives",
            "Mask",
            "MultiLine",
            "ExtendedEdit",
            "MinValue",
            "MaxValue",
            "FillFromFillingValue",
            "FillValue",
            "FillChecking",
            "ChoiceFoldersAndItems",
            "ChoiceParameterLinks",
            "ChoiceParameters",
            "QuickChoice",
            "CreateOnInput",
            "ChoiceForm",
            "LinkByType",
            "ChoiceHistoryOnInput",
            "Indexing",
            "FullTextSearch",
            "DataHistory",
        ][..],
        _ => &[
            "Name",
            "Synonym",
            "Comment",
            "Type",
            "PasswordMode",
            "Format",
            "EditFormat",
            "ToolTip",
            "MarkNegatives",
            "Mask",
            "MultiLine",
            "ExtendedEdit",
            "MinValue",
            "MaxValue",
            "FillChecking",
            "ChoiceParameterLinks",
            "ChoiceParameters",
            "QuickChoice",
            "ChoiceForm",
            "LinkByType",
            "ChoiceHistoryOnInput",
        ][..],
    };
    let mut seen = std::collections::HashSet::new();
    let mut observed = Vec::new();
    for child in properties.children().filter(roxmltree::Node::is_element) {
        let name = child.tag_name().name();
        let accounting_flag_enum: Option<&[&str]> = match (tag, name) {
            ("AccountingFlag", "ChoiceFoldersAndItems") => {
                Some(&["Items", "Folders", "FoldersAndItems"])
            }
            ("AccountingFlag", "CreateOnInput") => Some(&["Auto", "Use", "DontUse"]),
            ("AccountingFlag", "DataHistory") => Some(&["Use", "DontUse"]),
            _ => None,
        };
        let accounting_flag_fill =
            tag == "AccountingFlag" && matches!(name, "FillFromFillingValue" | "FillValue");
        if child.tag_name().namespace() != Some(MD_CLASSES_NAMESPACE)
            || !(allowed.contains(&name) || accounting_flag_fill || accounting_flag_enum.is_some())
            || !seen.insert(name)
        {
            return Err(ProjectionError::unsupported(
                format!("{field}.properties.{name}"),
                "metadata collection item contains an unknown or duplicate property",
            ));
        }
        if accounting_flag_enum
            .is_some_and(|values| !values.contains(&direct_text_content(child).trim()))
        {
            return Err(ProjectionError::malformed(
                format!("{field}.properties.{name}"),
                "accounting flag property contains an invalid enumeration value",
            ));
        }
        match name {
            "Name" => {
                let value = direct_text_content(child);
                if !strict_text_leaf_is_valid(child)
                    || !unica_metadata::identifier::is_1c_identifier(value.trim())
                {
                    return Err(ProjectionError::malformed(
                        format!("{field}.name"),
                        "metadata collection item has no proved identity",
                    ));
                }
            }
            "Synonym" => {
                if !meta_info_property_value_is_valid(
                    child,
                    MetaInfoPropertyValueKind::LegacyLocalizedString,
                ) {
                    return Err(ProjectionError::malformed(
                        format!("{field}.synonym"),
                        "metadata collection item synonym is malformed",
                    ));
                }
            }
            "Comment" | "FillChecking" | "AddressingDimension" => {
                if !strict_text_leaf_is_valid(child) {
                    return Err(ProjectionError::malformed(
                        format!("{field}.{name}"),
                        "metadata collection item scalar contains nested markup",
                    ));
                }
            }
            "Type" | "FillValue" => {}
            _ => observed.push(MetaObservedProperty {
                name: name.to_string(),
                value: parse_standard_attribute_property(
                    child,
                    &format!("{field}.properties.{name}"),
                )?,
            }),
        }
    }
    if !seen.contains("Name")
        || (matches!(
            tag,
            "AccountingFlag" | "ExtDimensionAccountingFlag" | "AddressingAttribute"
        ) && !seen.contains("Type"))
    {
        return Err(ProjectionError::malformed(
            format!("{field}.properties"),
            "metadata collection item is missing a required property",
        ));
    }
    Ok(observed)
}

pub fn strict_text_leaf_is_valid(node: roxmltree::Node<'_, '_>) -> bool {
    node.attributes().len() == 0 && !node.children().any(|child| child.is_element())
}

pub fn direct_text_content(node: roxmltree::Node<'_, '_>) -> String {
    node.children()
        .filter(roxmltree::Node::is_text)
        .filter_map(|child| child.text())
        .collect()
}

pub fn meta_info_property_value_is_valid(
    node: roxmltree::Node<'_, '_>,
    value_kind: MetaInfoPropertyValueKind,
) -> bool {
    if node.tag_name().namespace() != Some(MD_CLASSES_NAMESPACE) {
        return false;
    }
    let has_element = node.children().any(|child| child.is_element());
    let value = direct_text_content(node);
    match value_kind {
        MetaInfoPropertyValueKind::Boolean => {
            node.attributes().len() == 0
                && !has_element
                && matches!(value.as_str(), "true" | "false")
        }
        MetaInfoPropertyValueKind::UnsignedInteger => {
            node.attributes().len() == 0 && !has_element && value.parse::<u32>().is_ok()
        }
        MetaInfoPropertyValueKind::String => node.attributes().len() == 0 && !has_element,
        MetaInfoPropertyValueKind::LegacyLocalizedString
        | MetaInfoPropertyValueKind::LocalizedString => {
            node.attributes().len() == 0 && localized_string_is_valid(node)
        }
        MetaInfoPropertyValueKind::TypedValue => {
            parse_typed_or_nil_value(node, "properties").is_ok()
        }
    }
}

pub fn direct_meta_info_property<'a, 'input>(
    properties: roxmltree::Node<'a, 'input>,
    owner: &str,
    name: &str,
) -> Result<Option<roxmltree::Node<'a, 'input>>, ProjectionError> {
    let field = format!("properties.{name}");
    let nodes = properties
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == name)
        .collect::<Vec<_>>();
    let node = match nodes.as_slice() {
        [] => return Ok(None),
        [node] if node.tag_name().namespace() == Some(MD_CLASSES_NAMESPACE) => *node,
        _ => {
            return Err(ProjectionError::unsupported(
                field,
                format!("{owner} contains a duplicate or foreign property `{name}`"),
            ))
        }
    };
    Ok(Some(node))
}

pub fn observe_meta_borrowing_property(
    properties: roxmltree::Node<'_, '_>,
    kind: MetadataKind,
    name: &str,
) -> Result<Option<String>, ProjectionError> {
    let Some(node) = direct_meta_info_property(properties, kind.as_str(), name)? else {
        return Ok(None);
    };
    let value = direct_text_content(node);
    let valid = strict_text_leaf_is_valid(node)
        && match name {
            "ObjectBelonging" => matches!(value.as_str(), "Own" | "Adopted"),
            "ExtendedConfigurationObject" => uuid::Uuid::parse_str(&value).is_ok(),
            // From 8.5.4 (format 2.22).
            "ActionOnConfigurationObjectMissing" => {
                matches!(value.as_str(), "Error" | "Warning" | "Ignore" | "Auto")
            }
            _ => false,
        };
    if !valid {
        return Err(ProjectionError::malformed(
            format!("properties.{name}"),
            format!(
                "{} contains malformed borrowing identity `{name}`",
                kind.as_str()
            ),
        ));
    }
    Ok(Some(value))
}

/// Observes one direct property without converting missing or damaged XML into a value.
pub fn observe_meta_info_property(
    properties: roxmltree::Node<'_, '_>,
    kind: MetadataKind,
    name: &str,
) -> Result<Option<unica_metadata::MetaInfoPropertyValue>, ProjectionError> {
    use unica_metadata::MetaInfoPropertyValue;
    let field = format!("properties.{name}");
    let Some(node) = direct_meta_info_property(properties, kind.as_str(), name)? else {
        return Ok(None);
    };
    let spec = META_INFO_PROPERTY_PROFILE
        .resolve(kind, name)
        .ok_or_else(|| {
            ProjectionError::unsupported(
                &field,
                format!(
                    "{} contains an unclassified property `{name}`",
                    kind.as_str()
                ),
            )
        })?;
    if !meta_info_property_value_is_valid(node, spec.value_kind) {
        return Err(ProjectionError::malformed(
            field,
            format!("{} contains a malformed property `{name}`", kind.as_str()),
        ));
    }
    if let Some(values) = META_INFO_PROPERTY_PROFILE.text_values(kind, name) {
        if !values.contains(&direct_text_content(node).trim()) {
            return Err(ProjectionError::malformed(
                field,
                format!("{} contains an invalid value for `{name}`", kind.as_str()),
            ));
        }
    }
    let value = match spec.value_kind {
        MetaInfoPropertyValueKind::String => {
            MetaInfoPropertyValue::String(direct_text_content(node))
        }
        MetaInfoPropertyValueKind::LegacyLocalizedString => {
            let value = localized_node_as_nstr(node)
                .map_err(|error| ProjectionError::malformed(&field, error))?;
            return Ok(value.map(MetaInfoPropertyValue::String));
        }
        MetaInfoPropertyValueKind::LocalizedString => {
            MetaInfoPropertyValue::Structured(parsed_localized_meta_info_property_value(node))
        }
        MetaInfoPropertyValueKind::Boolean => {
            MetaInfoPropertyValue::Boolean(direct_text_content(node) == "true")
        }
        MetaInfoPropertyValueKind::UnsignedInteger => MetaInfoPropertyValue::UnsignedInteger(
            direct_text_content(node)
                .parse()
                .expect("validated integer"),
        ),
        MetaInfoPropertyValueKind::TypedValue => MetaInfoPropertyValue::Structured(
            parsed_typed_meta_info_property_value(node).expect("validated typed value"),
        ),
    };
    Ok(Some(value))
}

pub fn observe_collection_item_comment(
    properties: roxmltree::Node<'_, '_>,
) -> Result<Option<String>, ProjectionError> {
    let Some(node) = direct_meta_info_property(properties, "metadata collection item", "Comment")?
    else {
        return Ok(None);
    };
    if !meta_info_property_value_is_valid(node, MetaInfoPropertyValueKind::String) {
        return Err(ProjectionError::malformed(
            "properties.Comment",
            "metadata collection item contains a malformed Comment",
        ));
    }
    Ok(Some(direct_text_content(node)))
}

pub fn parsed_typed_meta_info_property_value(
    node: roxmltree::Node<'_, '_>,
) -> Option<MetaObservedPropertyValue> {
    parse_typed_or_nil_value(node, "properties").ok()
}

/// Observe a localized XML property as the complete, round-trippable value.
pub fn localized_property_as_nstr(
    properties: roxmltree::Node<'_, '_>,
    owner: &str,
    name: &str,
) -> Result<Option<String>, String> {
    let Some(node) =
        direct_meta_info_property(properties, owner, name).map_err(|error| error.message)?
    else {
        return Ok(None);
    };
    localized_node_as_nstr(node).map_err(|error| format!("{owner} properties.{name}: {error}"))
}

pub(crate) fn localized_node_as_nstr(
    node: roxmltree::Node<'_, '_>,
) -> Result<Option<String>, String> {
    let Some(MetaObservedPropertyValue::LocalizedString { values }) =
        strict_localized_meta_info_property_value(node)
    else {
        return Err("malformed multilingual value".to_string());
    };
    if values.is_empty() {
        return Ok(None);
    }
    let items = values
        .into_iter()
        .map(|value| unica_metadata::LocalizedItem::new(value.language, value.content))
        .collect::<Vec<_>>();
    unica_metadata::format_nstr(&items)
        .map(Some)
        .ok_or_else(|| "translations cannot be represented as NStr".to_string())
}

pub fn parsed_localized_meta_info_property_value(
    node: roxmltree::Node<'_, '_>,
) -> MetaObservedPropertyValue {
    MetaObservedPropertyValue::LocalizedString {
        values: strict_localized_text(node),
    }
}

pub fn strict_localized_meta_info_property_value(
    node: roxmltree::Node<'_, '_>,
) -> Option<MetaObservedPropertyValue> {
    (node.attributes().len() == 0
        && node
            .children()
            .filter(roxmltree::Node::is_text)
            .all(|child| child.text().is_none_or(|text| text.trim().is_empty()))
        && localized_string_is_valid(node))
    .then(|| parsed_localized_meta_info_property_value(node))
}

pub fn localized_string_is_valid(node: roxmltree::Node<'_, '_>) -> bool {
    let items = node
        .children()
        .filter(roxmltree::Node::is_element)
        .collect::<Vec<_>>();
    if items.is_empty() {
        return true;
    }
    if node
        .children()
        .filter(roxmltree::Node::is_text)
        .any(|child| child.text().is_some_and(|text| !text.trim().is_empty()))
    {
        return false;
    }
    let mut languages = std::collections::HashSet::new();
    items.into_iter().all(|item| {
        if item.tag_name().namespace() != Some(DATA_CORE_NAMESPACE)
            || item.tag_name().name() != "item"
            || item.attributes().len() != 0
        {
            return false;
        }
        let children = item
            .children()
            .filter(roxmltree::Node::is_element)
            .collect::<Vec<_>>();
        let exact_child = |name: &str| {
            children
                .iter()
                .filter(|child| {
                    child.tag_name().namespace() == Some(DATA_CORE_NAMESPACE)
                        && child.tag_name().name() == name
                })
                .count()
                == 1
        };
        let language = children.iter().find(|child| {
            child.tag_name().namespace() == Some(DATA_CORE_NAMESPACE)
                && child.tag_name().name() == "lang"
        });
        let content = children.iter().find(|child| {
            child.tag_name().namespace() == Some(DATA_CORE_NAMESPACE)
                && child.tag_name().name() == "content"
        });
        children.len() == 2
            && exact_child("lang")
            && exact_child("content")
            && language.is_some_and(|leaf| {
                leaf.attributes().len() == 0
                    && !leaf.children().any(|nested| nested.is_element())
                    && languages.insert(direct_text_content(*leaf))
            })
            && content.is_some_and(|leaf| {
                leaf.attributes().len() == 0 && !leaf.children().any(|nested| nested.is_element())
            })
            && item
                .children()
                .filter(roxmltree::Node::is_text)
                .all(|child| child.text().is_none_or(|text| text.trim().is_empty()))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetaInfoIgnoredReason {
    ProvenEmptyPlaceholder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetaInfoPropertyRoute {
    Identity,
    Relation,
    Details,
    Declarations,
    Ignored(MetaInfoIgnoredReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetaInfoChildRoute {
    Collection,
    Details,
}

#[derive(Debug, Clone, Copy)]
struct MetaInfoKindProfile {
    kind: MetadataKind,
}

#[derive(Debug, Clone, Copy)]
struct MetaInfoPropertyRouteSpec {
    name: &'static str,
    route: MetaInfoPropertyRoute,
    kinds: &'static [MetadataKind],
}

#[derive(Debug, Clone, Copy)]
struct MetaInfoChildRouteSpec {
    name: &'static str,
    route: MetaInfoChildRoute,
    kinds: &'static [MetadataKind],
}

const REFERENCE_OWNERS: &[MetadataKind] = &[
    MetadataKind::Catalog,
    MetadataKind::Document,
    MetadataKind::ChartOfAccounts,
    MetadataKind::ChartOfCharacteristicTypes,
    MetadataKind::ChartOfCalculationTypes,
    MetadataKind::BusinessProcess,
    MetadataKind::Task,
    MetadataKind::ExchangePlan,
];
const COLLECTION_OWNERS: &[MetadataKind] = &[
    MetadataKind::Catalog,
    MetadataKind::Document,
    MetadataKind::ChartOfAccounts,
    MetadataKind::ChartOfCharacteristicTypes,
    MetadataKind::ChartOfCalculationTypes,
    MetadataKind::BusinessProcess,
    MetadataKind::Task,
    MetadataKind::ExchangePlan,
    MetadataKind::Report,
    MetadataKind::DataProcessor,
];
const REGISTER_OWNERS: &[MetadataKind] = &[
    MetadataKind::InformationRegister,
    MetadataKind::AccumulationRegister,
    MetadataKind::AccountingRegister,
    MetadataKind::CalculationRegister,
];
const STANDARD_ATTRIBUTE_OWNERS: &[MetadataKind] = &[
    MetadataKind::Catalog,
    MetadataKind::Document,
    MetadataKind::Enum,
    MetadataKind::InformationRegister,
    MetadataKind::AccumulationRegister,
    MetadataKind::AccountingRegister,
    MetadataKind::CalculationRegister,
    MetadataKind::ChartOfAccounts,
    MetadataKind::ChartOfCharacteristicTypes,
    MetadataKind::ChartOfCalculationTypes,
    MetadataKind::BusinessProcess,
    MetadataKind::Task,
    MetadataKind::ExchangePlan,
    MetadataKind::DocumentJournal,
];
const CHARACTERISTIC_OWNERS: &[MetadataKind] = &[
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
const FORM_OWNERS: &[MetadataKind] = &[
    MetadataKind::Catalog,
    MetadataKind::Document,
    MetadataKind::ChartOfAccounts,
    MetadataKind::ChartOfCharacteristicTypes,
    MetadataKind::ChartOfCalculationTypes,
    MetadataKind::BusinessProcess,
    MetadataKind::Task,
    MetadataKind::ExchangePlan,
    MetadataKind::Report,
    MetadataKind::DataProcessor,
    MetadataKind::InformationRegister,
    MetadataKind::AccumulationRegister,
    MetadataKind::AccountingRegister,
    MetadataKind::CalculationRegister,
    MetadataKind::Enum,
    MetadataKind::DocumentJournal,
];

const BORROWED_DESCRIPTOR_KINDS: &[MetadataKind] = &[
    MetadataKind::CommonModule,
    MetadataKind::Catalog,
    MetadataKind::Document,
    MetadataKind::InformationRegister,
    MetadataKind::ChartOfCalculationTypes,
];

static META_INFO_PROPERTY_ROUTES: &[MetaInfoPropertyRouteSpec] = &[
    MetaInfoPropertyRouteSpec {
        name: "ObjectBelonging",
        route: MetaInfoPropertyRoute::Identity,
        kinds: BORROWED_DESCRIPTOR_KINDS,
    },
    MetaInfoPropertyRouteSpec {
        name: "ExtendedConfigurationObject",
        route: MetaInfoPropertyRoute::Identity,
        kinds: BORROWED_DESCRIPTOR_KINDS,
    },
    MetaInfoPropertyRouteSpec {
        name: "ActionOnConfigurationObjectMissing",
        route: MetaInfoPropertyRoute::Identity,
        kinds: BORROWED_DESCRIPTOR_KINDS,
    },
    MetaInfoPropertyRouteSpec {
        name: "Name",
        route: MetaInfoPropertyRoute::Identity,
        kinds: MetadataKind::ALL,
    },
    MetaInfoPropertyRouteSpec {
        name: "Owners",
        route: MetaInfoPropertyRoute::Relation,
        kinds: &[MetadataKind::Catalog],
    },
    MetaInfoPropertyRouteSpec {
        name: "RegisterRecords",
        route: MetaInfoPropertyRoute::Relation,
        kinds: &[MetadataKind::Document],
    },
    MetaInfoPropertyRouteSpec {
        name: "BasedOn",
        route: MetaInfoPropertyRoute::Relation,
        kinds: REFERENCE_OWNERS,
    },
    MetaInfoPropertyRouteSpec {
        name: "InputByString",
        route: MetaInfoPropertyRoute::Relation,
        kinds: REFERENCE_OWNERS,
    },
    MetaInfoPropertyRouteSpec {
        name: "DataLockFields",
        route: MetaInfoPropertyRoute::Relation,
        kinds: REFERENCE_OWNERS,
    },
    MetaInfoPropertyRouteSpec {
        name: "Source",
        route: MetaInfoPropertyRoute::Relation,
        kinds: &[MetadataKind::EventSubscription],
    },
    MetaInfoPropertyRouteSpec {
        name: "Type",
        route: MetaInfoPropertyRoute::Details,
        kinds: &[
            MetadataKind::Constant,
            MetadataKind::DefinedType,
            MetadataKind::ChartOfCharacteristicTypes,
        ],
    },
    MetaInfoPropertyRouteSpec {
        name: "Picture",
        route: MetaInfoPropertyRoute::Details,
        kinds: &[MetadataKind::CommandGroup],
    },
    MetaInfoPropertyRouteSpec {
        name: "XDTOPackages",
        route: MetaInfoPropertyRoute::Details,
        kinds: &[MetadataKind::WebService],
    },
    MetaInfoPropertyRouteSpec {
        name: "MethodName",
        route: MetaInfoPropertyRoute::Details,
        kinds: &[MetadataKind::ScheduledJob],
    },
    MetaInfoPropertyRouteSpec {
        name: "Schedule",
        route: MetaInfoPropertyRoute::Details,
        kinds: &[MetadataKind::CalculationRegister],
    },
    MetaInfoPropertyRouteSpec {
        name: "ScheduleValue",
        route: MetaInfoPropertyRoute::Details,
        kinds: &[MetadataKind::CalculationRegister],
    },
    MetaInfoPropertyRouteSpec {
        name: "ScheduleDate",
        route: MetaInfoPropertyRoute::Details,
        kinds: &[MetadataKind::CalculationRegister],
    },
    MetaInfoPropertyRouteSpec {
        name: "BaseCalculationTypes",
        route: MetaInfoPropertyRoute::Details,
        kinds: &[MetadataKind::ChartOfCalculationTypes],
    },
    MetaInfoPropertyRouteSpec {
        name: "RegisteredDocuments",
        route: MetaInfoPropertyRoute::Details,
        kinds: &[MetadataKind::DocumentJournal],
    },
    MetaInfoPropertyRouteSpec {
        name: "StandardAttributes",
        route: MetaInfoPropertyRoute::Declarations,
        kinds: STANDARD_ATTRIBUTE_OWNERS,
    },
    MetaInfoPropertyRouteSpec {
        name: "StandardTabularSections",
        route: MetaInfoPropertyRoute::Declarations,
        kinds: &[MetadataKind::ChartOfAccounts],
    },
    MetaInfoPropertyRouteSpec {
        name: "Characteristics",
        route: MetaInfoPropertyRoute::Declarations,
        kinds: CHARACTERISTIC_OWNERS,
    },
    MetaInfoPropertyRouteSpec {
        name: "ChoiceParameterLinks",
        route: MetaInfoPropertyRoute::Ignored(MetaInfoIgnoredReason::ProvenEmptyPlaceholder),
        kinds: &[MetadataKind::Constant],
    },
    MetaInfoPropertyRouteSpec {
        name: "ChoiceParameters",
        route: MetaInfoPropertyRoute::Ignored(MetaInfoIgnoredReason::ProvenEmptyPlaceholder),
        kinds: &[MetadataKind::Constant],
    },
];

static META_INFO_CHILD_ROUTES: &[MetaInfoChildRouteSpec] = &[
    MetaInfoChildRouteSpec {
        name: "Attribute",
        route: MetaInfoChildRoute::Collection,
        kinds: &[
            MetadataKind::Catalog,
            MetadataKind::Document,
            MetadataKind::ChartOfAccounts,
            MetadataKind::ChartOfCharacteristicTypes,
            MetadataKind::ChartOfCalculationTypes,
            MetadataKind::BusinessProcess,
            MetadataKind::Task,
            MetadataKind::ExchangePlan,
            MetadataKind::Report,
            MetadataKind::DataProcessor,
            MetadataKind::InformationRegister,
            MetadataKind::AccumulationRegister,
            MetadataKind::AccountingRegister,
            MetadataKind::CalculationRegister,
        ],
    },
    MetaInfoChildRouteSpec {
        name: "TabularSection",
        route: MetaInfoChildRoute::Collection,
        kinds: COLLECTION_OWNERS,
    },
    MetaInfoChildRouteSpec {
        name: "Form",
        route: MetaInfoChildRoute::Collection,
        kinds: FORM_OWNERS,
    },
    MetaInfoChildRouteSpec {
        name: "Template",
        route: MetaInfoChildRoute::Collection,
        kinds: FORM_OWNERS,
    },
    MetaInfoChildRouteSpec {
        name: "Command",
        route: MetaInfoChildRoute::Collection,
        kinds: FORM_OWNERS,
    },
    MetaInfoChildRouteSpec {
        name: "EnumValue",
        route: MetaInfoChildRoute::Collection,
        kinds: &[MetadataKind::Enum],
    },
    MetaInfoChildRouteSpec {
        name: "Dimension",
        route: MetaInfoChildRoute::Collection,
        kinds: REGISTER_OWNERS,
    },
    MetaInfoChildRouteSpec {
        name: "Resource",
        route: MetaInfoChildRoute::Collection,
        kinds: REGISTER_OWNERS,
    },
    MetaInfoChildRouteSpec {
        name: "Recalculation",
        route: MetaInfoChildRoute::Collection,
        kinds: &[MetadataKind::CalculationRegister],
    },
    MetaInfoChildRouteSpec {
        name: "Column",
        route: MetaInfoChildRoute::Collection,
        kinds: &[MetadataKind::DocumentJournal],
    },
    MetaInfoChildRouteSpec {
        name: "AccountingFlag",
        route: MetaInfoChildRoute::Collection,
        kinds: &[MetadataKind::ChartOfAccounts],
    },
    MetaInfoChildRouteSpec {
        name: "ExtDimensionAccountingFlag",
        route: MetaInfoChildRoute::Collection,
        kinds: &[MetadataKind::ChartOfAccounts],
    },
    MetaInfoChildRouteSpec {
        name: "AddressingAttribute",
        route: MetaInfoChildRoute::Collection,
        kinds: &[MetadataKind::Task],
    },
    MetaInfoChildRouteSpec {
        name: "URLTemplate",
        route: MetaInfoChildRoute::Details,
        kinds: &[MetadataKind::HTTPService],
    },
    MetaInfoChildRouteSpec {
        name: "Operation",
        route: MetaInfoChildRoute::Details,
        kinds: &[MetadataKind::WebService],
    },
];

impl MetaInfoKindProfile {
    const fn new(kind: MetadataKind) -> Self {
        Self { kind }
    }

    fn property_route(self, name: &str) -> Option<MetaInfoPropertyRoute> {
        META_INFO_PROPERTY_ROUTES
            .iter()
            .find(|spec| spec.name == name && spec.kinds.contains(&self.kind))
            .map(|spec| spec.route)
    }

    fn child_route(self, name: &str) -> Option<MetaInfoChildRoute> {
        META_INFO_CHILD_ROUTES
            .iter()
            .find(|spec| spec.name == name && spec.kinds.contains(&self.kind))
            .map(|spec| spec.route)
    }
}

pub fn meta_info_relation_is_applicable(kind: MetadataKind, name: &str) -> bool {
    matches!(
        MetaInfoKindProfile::new(kind).property_route(name),
        Some(MetaInfoPropertyRoute::Relation)
    )
}

pub fn meta_info_collection_is_applicable(kind: MetadataKind, name: &str) -> bool {
    matches!(
        MetaInfoKindProfile::new(kind).child_route(name),
        Some(MetaInfoChildRoute::Collection)
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn declared_meta_info_semantic_routes() -> std::collections::BTreeSet<String> {
    let mut routes = std::collections::BTreeSet::new();
    for spec in META_INFO_PROPERTY_ROUTES {
        for kind in spec.kinds {
            routes.insert(format!("{}.properties.{}", kind.as_str(), spec.name));
        }
    }
    for spec in META_INFO_CHILD_ROUTES {
        for kind in spec.kinds {
            routes.insert(format!("{}.childObjects.{}", kind.as_str(), spec.name));
        }
    }
    for kind in MetadataKind::ALL {
        for name in META_INFO_PROPERTY_NAMES {
            if META_INFO_PROPERTY_PROFILE.resolve(*kind, name).is_some() {
                routes.insert(format!("{}.properties.{name}", kind.as_str()));
            }
        }
    }
    routes
}

#[cfg(any(test, feature = "test-support"))]
pub fn declared_meta_info_collection_routes() -> Vec<(MetadataKind, &'static str)> {
    META_INFO_CHILD_ROUTES
        .iter()
        .filter(|spec| spec.route == MetaInfoChildRoute::Collection)
        .flat_map(|spec| spec.kinds.iter().map(move |kind| (*kind, spec.name)))
        .collect()
}

#[cfg(any(test, feature = "test-support"))]
pub fn observed_meta_info_semantic_routes(
    kind: MetadataKind,
    properties: Option<roxmltree::Node<'_, '_>>,
    child_objects: Option<roxmltree::Node<'_, '_>>,
) -> std::collections::BTreeSet<String> {
    let profile = MetaInfoKindProfile::new(kind);
    let mut routes = std::collections::BTreeSet::new();
    for node in properties
        .into_iter()
        .flat_map(|container| container.children())
        .filter(roxmltree::Node::is_element)
    {
        let name = node.tag_name().name();
        if node.tag_name().namespace() == Some(MD_CLASSES_NAMESPACE)
            && (profile.property_route(name).is_some()
                || META_INFO_PROPERTY_PROFILE.resolve(kind, name).is_some())
        {
            routes.insert(format!("{}.properties.{name}", kind.as_str()));
        }
    }
    for node in child_objects
        .into_iter()
        .flat_map(|container| container.children())
        .filter(roxmltree::Node::is_element)
    {
        let name = node.tag_name().name();
        if node.tag_name().namespace() == Some(MD_CLASSES_NAMESPACE)
            && profile.child_route(name).is_some()
        {
            routes.insert(format!("{}.childObjects.{name}", kind.as_str()));
        }
    }
    routes
}

/// Свойство-картинка (`Picture` группы команд и общей команды). Пустой
/// элемент значения не даёт. Ссылка обязательна; признак прозрачности
/// возвращается, только если записан, и не подставляется.
pub fn parse_picture_node(node: roxmltree::Node<'_, '_>) -> Result<Option<MetaPicture>, String> {
    if node_is_empty_placeholder(node) {
        return Ok(None);
    }
    let malformed = || "malformed Picture".to_string();
    if node.attributes().len() != 0
        || node
            .children()
            .any(|child| child.is_text() && !child.text().unwrap_or_default().trim().is_empty())
    {
        return Err(malformed());
    }
    let mut reference = None;
    let mut load_transparent = None;
    for child in node.children().filter(roxmltree::Node::is_element) {
        if child.tag_name().namespace() != Some(READABLE_NAMESPACE)
            || child.attributes().len() != 0
            || child.children().any(|nested| nested.is_element())
        {
            return Err(malformed());
        }
        let text = direct_text_content(child);
        match child.tag_name().name() {
            "Ref"
                if reference.is_none()
                    && !text.is_empty()
                    && !text.contains(char::is_whitespace) =>
            {
                reference = Some(text);
            }
            "LoadTransparent"
                if load_transparent.is_none() && (text == "true" || text == "false") =>
            {
                load_transparent = Some(text == "true");
            }
            _ => return Err(malformed()),
        }
    }
    let reference = reference.ok_or_else(malformed)?;
    Ok(Some(MetaPicture {
        reference,
        load_transparent,
    }))
}

pub fn node_is_empty_placeholder(node: roxmltree::Node<'_, '_>) -> bool {
    !node
        .children()
        .any(|child| child.is_element() || child.text().is_some_and(|text| !text.trim().is_empty()))
}

pub fn observe_tabular_standard_attributes(
    properties: roxmltree::Node<'_, '_>,
    field: &str,
) -> Result<Option<Vec<MetaStandardAttribute>>, ProjectionError> {
    let nodes = properties
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "StandardAttributes")
        .collect::<Vec<_>>();
    let container = match nodes.as_slice() {
        [] => return Ok(None),
        [node] if node.tag_name().namespace() == Some(MD_CLASSES_NAMESPACE) => *node,
        _ => {
            return Err(ProjectionError::malformed(
                field,
                "tabular section StandardAttributes is duplicated or has a foreign namespace",
            ))
        }
    };
    let attributes = parse_standard_attributes(container).map_err(|mut error| {
        let suffix = error.field.strip_prefix("standardAttributes").unwrap_or("");
        error.field = format!("{field}{suffix}");
        error
    })?;
    let mut names = std::collections::HashSet::new();
    for (index, attribute) in attributes.iter().enumerate() {
        if !unica_metadata::identifier::is_1c_identifier(&attribute.name) {
            return Err(ProjectionError::malformed(
                format!("{field}[{index}].name"),
                "standard attribute name is not a valid metadata identifier",
            ));
        }
        if !names.insert(attribute.name.as_str()) {
            return Err(ProjectionError::malformed(
                format!("{field}[{index}].name"),
                "standard attribute name is duplicated",
            ));
        }
    }
    Ok(Some(attributes))
}

/// Стандартные реквизиты любого владельца — справочника, табличной части,
/// стандартной табличной части — читаются одинаково: локализуемое свойство,
/// записанное голым текстом, отвергается (#1910). Набор локализуемых свойств
/// — по выгрузке 8.3.27, где `Format` и `EditFormat` пишутся `<v8:item>`.
pub fn parse_standard_attributes(
    container: roxmltree::Node<'_, '_>,
) -> Result<Vec<MetaStandardAttribute>, ProjectionError> {
    ensure_container_shape(container, "standardAttributes")?;
    let attributes = container
        .children()
        .filter(roxmltree::Node::is_element)
        .enumerate()
        .map(|(index, node)| {
            parse_standard_attribute(node, &format!("standardAttributes[{index}]"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    for (index, attribute) in container
        .children()
        .filter(roxmltree::Node::is_element)
        .enumerate()
    {
        for property in attribute.children().filter(roxmltree::Node::is_element) {
            let name = property.tag_name().name();
            if standard_attribute_property_is_localized(name)
                && !direct_text_content(property).trim().is_empty()
            {
                return Err(ProjectionError::malformed(
                    format!("standardAttributes[{index}].properties.{name}"),
                    "localized standard attribute property must contain localized items",
                ));
            }
        }
    }
    Ok(attributes)
}

pub fn parse_standard_attribute(
    node: roxmltree::Node<'_, '_>,
    field: &str,
) -> Result<MetaStandardAttribute, ProjectionError> {
    if node.tag_name().namespace() != Some(READABLE_NAMESPACE)
        || node.tag_name().name() != "StandardAttribute"
        || node.attributes().len() != 1
    {
        return Err(ProjectionError::unsupported(
            field.to_string(),
            "standard attribute entry has the wrong name, namespace, or attributes".to_string(),
        ));
    }
    let name = node
        .attribute("name")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            ProjectionError::malformed(
                format!("{field}.name"),
                "standard attribute has no name".to_string(),
            )
        })?
        .to_string();
    if !node_has_only_whitespace_text(node) {
        return Err(ProjectionError::malformed(
            field.to_string(),
            "standard attribute contains mixed text".to_string(),
        ));
    }
    let mut seen = std::collections::HashSet::new();
    let mut properties = Vec::new();
    for child in node.children().filter(roxmltree::Node::is_element) {
        let property_name = child.tag_name().name();
        if child.tag_name().namespace() != Some(READABLE_NAMESPACE)
            || !unica_metadata::META_STANDARD_ATTRIBUTE_PROPERTY_NAMES.contains(&property_name)
            || !seen.insert(property_name)
        {
            return Err(ProjectionError::unsupported(
                format!("{field}.properties.{property_name}"),
                "standard attribute contains an unknown or duplicate property".to_string(),
            ));
        }
        let value = parse_standard_attribute_property(
            child,
            &format!("{field}.properties.{property_name}"),
        )?;
        properties.push(MetaObservedProperty {
            name: property_name.to_string(),
            value,
        });
    }
    Ok(MetaStandardAttribute { name, properties })
}

pub fn standard_attribute_property_is_localized(name: &str) -> bool {
    matches!(name, "ToolTip" | "Format" | "EditFormat" | "Synonym")
}

pub fn parse_standard_attribute_property(
    node: roxmltree::Node<'_, '_>,
    field: &str,
) -> Result<MetaObservedPropertyValue, ProjectionError> {
    let name = node.tag_name().name();
    if matches!(
        name,
        "MultiLine" | "FillFromFillingValue" | "ExtendedEdit" | "PasswordMode" | "MarkNegatives"
    ) {
        if node.attributes().len() != 0 || node.children().any(|child| child.is_element()) {
            return Err(ProjectionError::malformed(
                field,
                "boolean property must contain text only",
            ));
        }
        let value = direct_text_content(node);
        return parse_bool(value.trim(), field)
            .map(|value| MetaObservedPropertyValue::Boolean { value });
    }
    if standard_attribute_property_is_localized(name) {
        if node.attributes().len() != 0 || !localized_string_is_valid(node) {
            return Err(ProjectionError::malformed(
                field,
                "localized property is malformed",
            ));
        }
        return Ok(MetaObservedPropertyValue::LocalizedString {
            values: strict_localized_text(node),
        });
    }
    if matches!(name, "MaxValue" | "MinValue" | "FillValue") {
        return parse_typed_or_nil_value(node, field);
    }
    if matches!(
        name,
        "LinkByType" | "ChoiceParameterLinks" | "ChoiceParameters"
    ) {
        if node.attributes().len() != 0 {
            return Err(ProjectionError::malformed(
                field.to_string(),
                "declaration element must not carry attributes".to_string(),
            ));
        }
        // Непустая декларация — допустимая выгрузка платформы, которую этот
        // профиль не моделирует, а не повреждённый исходник: чтение соседних
        // свойств продолжается, а читатель называет её предупреждением.
        if !node_is_empty_placeholder(node) {
            return Ok(MetaObservedPropertyValue::Unmodelled {});
        }
        return Ok(MetaObservedPropertyValue::Empty {});
    }
    if node.attributes().len() != 0 || node.children().any(|child| child.is_element()) {
        return Err(ProjectionError::malformed(
            field,
            "text property contains nested markup",
        ));
    }
    Ok(MetaObservedPropertyValue::Text {
        value: direct_text_content(node),
    })
}

pub fn parse_typed_or_nil_value(
    node: roxmltree::Node<'_, '_>,
    field: &str,
) -> Result<MetaObservedPropertyValue, ProjectionError> {
    if node.children().any(|child| child.is_element()) {
        return Err(ProjectionError::malformed(
            field,
            "typed value must contain text only",
        ));
    }
    let nil = node.attributes().find(|attribute| {
        attribute.namespace() == Some(XML_SCHEMA_INSTANCE_NAMESPACE) && attribute.name() == "nil"
    });
    if let Some(nil) = nil {
        if node.attributes().len() != 1
            || nil.value() != "true"
            || !direct_text_content(node).trim().is_empty()
        {
            return Err(ProjectionError::malformed(field, "nil value is malformed"));
        }
        return Ok(MetaObservedPropertyValue::Nil {});
    }
    let xsi_type = node
        .attributes()
        .find(|attribute| {
            attribute.namespace() == Some(XML_SCHEMA_INSTANCE_NAMESPACE)
                && attribute.name() == "type"
        })
        .ok_or_else(|| ProjectionError::malformed(field, "typed value has no xsi:type"))?;
    if node.attributes().len() != 1 {
        return Err(ProjectionError::malformed(
            field,
            "typed value has unexpected attributes",
        ));
    }
    Ok(MetaObservedPropertyValue::Typed {
        r#type: expand_qname(node, xsi_type.value(), field)?,
        value: direct_text_content(node),
    })
}

pub fn parse_characteristics(
    container: roxmltree::Node<'_, '_>,
) -> Result<Vec<MetaCharacteristic>, ProjectionError> {
    ensure_container_shape(container, "characteristics")?;
    container
        .children()
        .filter(roxmltree::Node::is_element)
        .enumerate()
        .map(|(index, characteristic)| {
            let base = format!("characteristics[{index}]");
            if characteristic.attributes().len() != 0 {
                return Err(ProjectionError::unsupported(
                    base,
                    "Characteristic has unexpected attributes",
                ));
            }
            ensure_exact_readable_children(
                characteristic,
                "Characteristic",
                &["CharacteristicTypes", "CharacteristicValues"],
                &base,
            )?;
            let types = direct_child_with_namespace(
                characteristic,
                READABLE_NAMESPACE,
                "CharacteristicTypes",
            )
            .expect("exact child guard");
            let values = direct_child_with_namespace(
                characteristic,
                READABLE_NAMESPACE,
                "CharacteristicValues",
            )
            .expect("exact child guard");
            Ok(MetaCharacteristic {
                types: parse_characteristic_types(types, &format!("{base}.types"))?,
                values: parse_characteristic_values(values, &format!("{base}.values"))?,
            })
        })
        .collect()
}

pub fn parse_characteristic_types(
    node: roxmltree::Node<'_, '_>,
    base: &str,
) -> Result<MetaCharacteristicTypes, ProjectionError> {
    let source = required_source_attribute(node, base)?;
    ensure_exact_readable_children(
        node,
        "CharacteristicTypes",
        &[
            "KeyField",
            "TypesFilterField",
            "TypesFilterValue",
            "DataPathField",
            "MultipleValuesUseField",
        ],
        base,
    )?;
    let filter = direct_child_with_namespace(node, READABLE_NAMESPACE, "TypesFilterValue")
        .expect("exact child guard");
    Ok(MetaCharacteristicTypes {
        source,
        key_field: required_readable_text(node, "KeyField", &format!("{base}.keyField"))?,
        types_filter_field: required_readable_text(
            node,
            "TypesFilterField",
            &format!("{base}.typesFilterField"),
        )?,
        types_filter_value: parse_typed_or_nil_value(filter, &format!("{base}.typesFilterValue"))?,
        data_path_field: required_readable_text(
            node,
            "DataPathField",
            &format!("{base}.dataPathField"),
        )?,
        multiple_values_use_field: required_readable_text(
            node,
            "MultipleValuesUseField",
            &format!("{base}.multipleValuesUseField"),
        )?,
    })
}

pub fn parse_characteristic_values(
    node: roxmltree::Node<'_, '_>,
    base: &str,
) -> Result<MetaCharacteristicValues, ProjectionError> {
    let source = required_source_attribute(node, base)?;
    ensure_exact_readable_children(
        node,
        "CharacteristicValues",
        &[
            "ObjectField",
            "TypeField",
            "ValueField",
            "MultipleValuesKeyField",
            "MultipleValuesOrderField",
        ],
        base,
    )?;
    Ok(MetaCharacteristicValues {
        source,
        object_field: required_readable_text(node, "ObjectField", &format!("{base}.objectField"))?,
        type_field: required_readable_text(node, "TypeField", &format!("{base}.typeField"))?,
        value_field: required_readable_text(node, "ValueField", &format!("{base}.valueField"))?,
        multiple_values_key_field: required_readable_text(
            node,
            "MultipleValuesKeyField",
            &format!("{base}.multipleValuesKeyField"),
        )?,
        multiple_values_order_field: required_readable_text(
            node,
            "MultipleValuesOrderField",
            &format!("{base}.multipleValuesOrderField"),
        )?,
    })
}

pub fn parse_standard_tabular_sections(
    container: roxmltree::Node<'_, '_>,
) -> Result<Vec<MetaStandardTabularSection>, ProjectionError> {
    ensure_container_shape(container, "standardTabularSections")?;
    container
        .children()
        .filter(roxmltree::Node::is_element)
        .enumerate()
        .map(|(index, section)| {
            let base = format!("standardTabularSections[{index}]");
            if section.tag_name().namespace() != Some(READABLE_NAMESPACE)
                || section.tag_name().name() != "StandardTabularSection"
                || section.attributes().len() != 1
            {
                return Err(ProjectionError::unsupported(
                    base,
                    "standard tabular section header is malformed",
                ));
            }
            let name = section
                .attribute("name")
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    ProjectionError::malformed(
                        format!("{base}.name"),
                        "standard tabular section has no name".to_string(),
                    )
                })?
                .to_string();
            ensure_exact_readable_children(
                section,
                "StandardTabularSection",
                &[
                    "Synonym",
                    "Comment",
                    "ToolTip",
                    "FillChecking",
                    "StandardAttributes",
                ],
                &base,
            )?;
            let synonym_node = direct_child_with_namespace(section, READABLE_NAMESPACE, "Synonym")
                .expect("exact child guard");
            let tooltip_node = direct_child_with_namespace(section, READABLE_NAMESPACE, "ToolTip")
                .expect("exact child guard");
            if synonym_node.attributes().len() != 0 || tooltip_node.attributes().len() != 0 {
                return Err(ProjectionError::unsupported(
                    base,
                    "standard tabular section localized text has unexpected attributes",
                ));
            }
            if !localized_string_is_valid(synonym_node) || !localized_string_is_valid(tooltip_node)
            {
                return Err(ProjectionError::malformed(
                    base,
                    "standard tabular section localized text is malformed",
                ));
            }
            let attributes =
                direct_child_with_namespace(section, READABLE_NAMESPACE, "StandardAttributes")
                    .expect("exact child guard");
            Ok(MetaStandardTabularSection {
                name,
                synonym: Some(strict_localized_text(synonym_node)),
                comment: Some(required_readable_text(
                    section,
                    "Comment",
                    &format!("{base}.comment"),
                )?),
                tool_tip: Some(strict_localized_text(tooltip_node)),
                fill_checking: required_readable_text(
                    section,
                    "FillChecking",
                    &format!("{base}.fillChecking"),
                )?,
                standard_attributes: parse_standard_attributes(attributes).map_err(
                    |mut error| {
                        error.field = format!("{base}.{}", error.field);
                        error
                    },
                )?,
            })
        })
        .collect()
}

pub fn ensure_container_shape(
    container: roxmltree::Node<'_, '_>,
    field: &str,
) -> Result<(), ProjectionError> {
    if container.attributes().len() != 0 || !node_has_only_whitespace_text(container) {
        return Err(ProjectionError::malformed(
            field.to_string(),
            "declaration container has unexpected attributes or mixed text".to_string(),
        ));
    }
    Ok(())
}

pub fn ensure_exact_readable_children(
    node: roxmltree::Node<'_, '_>,
    expected_node: &str,
    expected_children: &[&str],
    field: &str,
) -> Result<(), ProjectionError> {
    if node.tag_name().namespace() != Some(READABLE_NAMESPACE)
        || node.tag_name().name() != expected_node
        || !node_has_only_whitespace_text(node)
    {
        return Err(ProjectionError::unsupported(
            field,
            format!("{expected_node} is malformed"),
        ));
    }
    for expected in expected_children {
        if direct_children_with_namespace(node, READABLE_NAMESPACE, expected).len() != 1 {
            return Err(ProjectionError::unsupported(
                field.to_string(),
                format!("{expected_node}.{expected} must occur exactly once"),
            ));
        }
    }
    if node.children().filter(roxmltree::Node::is_element).count() != expected_children.len() {
        return Err(ProjectionError::unsupported(
            field.to_string(),
            format!("{expected_node} contains an unexpected child"),
        ));
    }
    Ok(())
}

pub fn required_source_attribute(
    node: roxmltree::Node<'_, '_>,
    field: &str,
) -> Result<String, ProjectionError> {
    if node.attributes().len() != 1 {
        return Err(ProjectionError::malformed(
            format!("{field}.source"),
            "characteristic source attributes are malformed".to_string(),
        ));
    }
    node.attribute("from")
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            ProjectionError::malformed(
                format!("{field}.source"),
                "characteristic source is missing".to_string(),
            )
        })
}

pub fn required_readable_text(
    node: roxmltree::Node<'_, '_>,
    name: &str,
    field: &str,
) -> Result<String, ProjectionError> {
    let child = direct_child_with_namespace(node, READABLE_NAMESPACE, name).ok_or_else(|| {
        ProjectionError::unsupported(field.to_string(), format!("{name} is missing"))
    })?;
    if child.attributes().len() != 0 || child.children().any(|nested| nested.is_element()) {
        return Err(ProjectionError::malformed(
            field,
            format!("{name} must contain text only"),
        ));
    }
    Ok(direct_text_content(child))
}

pub fn node_has_only_whitespace_text(node: roxmltree::Node<'_, '_>) -> bool {
    node.children()
        .filter(roxmltree::Node::is_text)
        .all(|text| text.text().is_none_or(|value| value.trim().is_empty()))
}

pub fn strict_localized_text(node: roxmltree::Node<'_, '_>) -> Vec<MetaLocalizedText> {
    node.children()
        .filter(|item| {
            item.is_element()
                && item.tag_name().namespace() == Some(DATA_CORE_NAMESPACE)
                && item.tag_name().name() == "item"
        })
        .map(|item| {
            let language = direct_child_with_namespace(item, DATA_CORE_NAMESPACE, "lang")
                .map(direct_text_content)
                .unwrap_or_default();
            let content = direct_child_with_namespace(item, DATA_CORE_NAMESPACE, "content")
                .map(direct_text_content)
                .unwrap_or_default();
            MetaLocalizedText { language, content }
        })
        .collect()
}

pub fn required_child_text(
    properties: roxmltree::Node<'_, '_>,
    name: &str,
    field: impl Into<String>,
) -> Result<String, ProjectionError> {
    let field = field.into();
    let children = direct_children_with_namespace(properties, MD_CLASSES_NAMESPACE, name);
    let [child] = children.as_slice() else {
        return Err(ProjectionError::unsupported(
            field,
            format!("{name} must occur exactly once, found {}", children.len()),
        ));
    };
    if child.attributes().len() != 0 || child.children().any(|node| node.is_element()) {
        return Err(ProjectionError::malformed(
            field,
            format!("{name} must contain text only"),
        ));
    }
    let value = direct_text_content(*child);
    (!value.trim().is_empty())
        .then_some(value)
        .ok_or_else(|| ProjectionError::malformed(field, format!("{name} is missing or empty")))
}

pub fn ensure_only_direct_md_children(
    container: roxmltree::Node<'_, '_>,
    allowed: &[&str],
    field: &str,
) -> Result<(), ProjectionError> {
    if container.attributes().len() != 0 || !node_has_only_whitespace_text(container) {
        return Err(ProjectionError::unsupported(
            field,
            "nested metadata container has unexpected attributes or mixed text",
        ));
    }
    if let Some(unexpected) = container.children().find(|child| {
        child.is_element()
            && (child.tag_name().namespace() != Some(MD_CLASSES_NAMESPACE)
                || !allowed.contains(&child.tag_name().name()))
    }) {
        return Err(ProjectionError::unsupported(
            field.to_string(),
            format!(
                "unexpected nested metadata child `{}`",
                unexpected.tag_name().name()
            ),
        ));
    }
    Ok(())
}

pub fn ensure_unique_direct_md_children(
    container: roxmltree::Node<'_, '_>,
    allowed: &[&str],
    field: &str,
) -> Result<(), ProjectionError> {
    if matches!(container.tag_name().name(), "Properties" | "ChildObjects") {
        ensure_only_direct_md_children(container, allowed, field)?;
    } else {
        let attributes_are_canonical = match container.attributes().len() {
            0 => true,
            1 => container.attributes().next().is_some_and(|attribute| {
                attribute.namespace().is_none()
                    && attribute.name() == "uuid"
                    && uuid::Uuid::parse_str(attribute.value()).is_ok()
            }),
            _ => false,
        };
        if !attributes_are_canonical || !node_has_only_whitespace_text(container) {
            return Err(ProjectionError::unsupported(
                field,
                "nested metadata object has unexpected attributes or mixed text",
            ));
        }
        if let Some(unexpected) = container.children().find(|child| {
            child.is_element()
                && (child.tag_name().namespace() != Some(MD_CLASSES_NAMESPACE)
                    || !allowed.contains(&child.tag_name().name()))
        }) {
            return Err(ProjectionError::unsupported(
                field,
                format!(
                    "unexpected nested metadata child `{}`",
                    unexpected.tag_name().name()
                ),
            ));
        }
    }
    let mut seen = std::collections::HashSet::new();
    if let Some(duplicate) = container
        .children()
        .filter(roxmltree::Node::is_element)
        .find(|child| !seen.insert(child.tag_name().name()))
    {
        return Err(ProjectionError::unsupported(
            field.to_string(),
            format!(
                "duplicate nested metadata child `{}`",
                duplicate.tag_name().name()
            ),
        ));
    }
    Ok(())
}

pub fn parse_bool(value: &str, field: impl Into<String>) -> Result<bool, ProjectionError> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(ProjectionError::malformed(
            field,
            "boolean value is malformed",
        )),
    }
}

/// Синоним и комментарий вложенного объекта платформа пишет всегда, даже
/// пустыми (`<Comment/>`). В ответ они не попадают, но разметка внутри них
/// означает чужую структуру и отклоняется, а не пропускается молча.
pub fn ensure_nested_descriptive_properties(
    properties: roxmltree::Node<'_, '_>,
    field: &str,
) -> Result<(), ProjectionError> {
    if let Some(synonym) = direct_md_child(properties, "Synonym") {
        if !meta_info_property_value_is_valid(
            synonym,
            MetaInfoPropertyValueKind::LegacyLocalizedString,
        ) {
            return Err(ProjectionError::malformed(
                format!("{field}.synonym"),
                "nested metadata synonym is malformed",
            ));
        }
    }
    if let Some(comment) = direct_md_child(properties, "Comment") {
        if !strict_text_leaf_is_valid(comment) {
            return Err(ProjectionError::malformed(
                format!("{field}.comment"),
                "nested metadata comment contains nested markup",
            ));
        }
    }
    Ok(())
}

pub fn parse_http_template(
    node: roxmltree::Node<'_, '_>,
    index: usize,
) -> Result<MetaHttpUrlTemplate, ProjectionError> {
    let base = format!("details.urlTemplates[{index}]");
    ensure_unique_direct_md_children(node, &["Properties", "ChildObjects"], &base)?;
    let properties = direct_md_child(node, "Properties").ok_or_else(|| {
        ProjectionError::unsupported(base.clone(), "URL template has no Properties")
    })?;
    ensure_unique_direct_md_children(
        properties,
        &["Name", "Synonym", "Comment", "Template"],
        &base,
    )?;
    ensure_nested_descriptive_properties(properties, &base)?;
    let name = required_child_text(properties, "Name", format!("{base}.name"))?;
    if !unica_metadata::identifier::is_1c_identifier(&name) {
        return Err(ProjectionError::malformed(
            format!("{base}.name"),
            "URL template name is not a platform identifier",
        ));
    }
    let template = required_child_text(properties, "Template", format!("{base}.template"))?;
    let method_container = direct_md_child(node, "ChildObjects").ok_or_else(|| {
        ProjectionError::unsupported(
            format!("{base}.methods"),
            "URL template has no method collection".to_string(),
        )
    })?;
    ensure_only_direct_md_children(method_container, &["Method"], &format!("{base}.methods"))?;
    let methods = direct_children_with_namespace(method_container, MD_CLASSES_NAMESPACE, "Method")
        .into_iter()
        .enumerate()
        .map(|(method_index, method)| {
            let field = format!("{base}.methods[{method_index}]");
            ensure_unique_direct_md_children(method, &["Properties"], &field)?;
            let properties = direct_md_child(method, "Properties").ok_or_else(|| {
                ProjectionError::unsupported(field.clone(), "HTTP method has no Properties")
            })?;
            ensure_unique_direct_md_children(
                properties,
                &["Name", "Synonym", "Comment", "HTTPMethod", "Handler"],
                &field,
            )?;
            ensure_nested_descriptive_properties(properties, &field)?;
            let name = required_child_text(properties, "Name", format!("{field}.name"))?;
            let http_method =
                required_child_text(properties, "HTTPMethod", format!("{field}.httpMethod"))?;
            if !crate::validation::meta_validate_valid_http_methods()
                .contains(&http_method.as_str())
            {
                return Err(ProjectionError::malformed(
                    format!("{field}.httpMethod"),
                    "HTTP method is outside the supported platform enum".to_string(),
                ));
            }
            let handler = required_child_text(properties, "Handler", format!("{field}.handler"))?;
            if !unica_metadata::identifier::is_1c_identifier(&name)
                || !unica_metadata::identifier::is_1c_identifier(&handler)
            {
                return Err(ProjectionError::malformed(
                    field,
                    "HTTP method name or handler is not a platform identifier".to_string(),
                ));
            }
            Ok(MetaHttpMethod {
                name,
                http_method,
                handler,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(MetaHttpUrlTemplate {
        name,
        template,
        methods,
    })
}

pub fn parse_xdto_packages(
    container: roxmltree::Node<'_, '_>,
) -> Result<Vec<MetaXdtoPackage>, ProjectionError> {
    if container.attributes().len() != 0 || !node_has_only_whitespace_text(container) {
        return Err(ProjectionError::unsupported(
            "details.xdtoPackages",
            "XDTO package container has unexpected attributes or mixed text",
        ));
    }
    container
        .children()
        .filter(roxmltree::Node::is_element)
        .enumerate()
        .map(|(index, item)| {
            let field = format!("details.xdtoPackages[{index}]");
            if item.tag_name().namespace() != Some(READABLE_NAMESPACE)
                || item.tag_name().name() != "Item"
                || item.attributes().len() != 0
                || !node_has_only_whitespace_text(item)
            {
                return Err(ProjectionError::unsupported(
                    field,
                    "XDTO package entry is not xr:Item",
                ));
            }
            let values = item
                .children()
                .filter(|node| node.is_element())
                .collect::<Vec<_>>();
            let mut seen = std::collections::HashSet::new();
            if values.iter().any(|child| {
                child.tag_name().namespace() != Some(READABLE_NAMESPACE)
                    || !["Presentation", "CheckState", "Value"].contains(&child.tag_name().name())
                    || !seen.insert(child.tag_name().name())
            }) {
                return Err(ProjectionError::unsupported(
                    field,
                    "XDTO package entry contains an unexpected or duplicate child".to_string(),
                ));
            }
            let value = values
                .iter()
                .find(|child| child.tag_name().name() == "Value")
                .copied();
            let Some(value) = value else {
                return Err(ProjectionError::unsupported(
                    field,
                    "XDTO package entry has no xr:Value",
                ));
            };
            if value.children().any(|node| node.is_element()) {
                return Err(ProjectionError::malformed(
                    field,
                    "XDTO package value must contain text only".to_string(),
                ));
            }
            let raw_value = direct_text_content(value);
            let raw = raw_value.trim();
            let xsi_type = value
                .attributes()
                .find(|attribute| {
                    attribute.namespace() == Some(XML_SCHEMA_INSTANCE_NAMESPACE)
                        && attribute.name() == "type"
                })
                .map(|attribute| attribute.value())
                .ok_or_else(|| {
                    ProjectionError::malformed(
                        field.clone(),
                        "XDTO package value has no xsi:type".to_string(),
                    )
                })?;
            if value.attributes().len() != 1 {
                return Err(ProjectionError::unsupported(
                    field.clone(),
                    "XDTO package value has unexpected attributes",
                ));
            }
            for child in &values {
                if child.tag_name().name() != "Value"
                    && (child.attributes().len() != 0
                        || child.children().any(|nested| nested.is_element()))
                {
                    return Err(ProjectionError::unsupported(
                        field.clone(),
                        "XDTO package entry contains an attributed or compound display field",
                    ));
                }
            }
            let expanded_type = expand_qname(value, xsi_type, &field)?;
            match (
                expanded_type.namespace.as_str(),
                expanded_type.local_name.as_str(),
            ) {
                (READABLE_NAMESPACE, "MDObjectRef") => {
                    let metadata_path = MetadataAddress::parse_logical(raw).map_err(|_| {
                        ProjectionError::malformed(
                            field.clone(),
                            "XDTO package reference is malformed".to_string(),
                        )
                    })?;
                    if metadata_path.segments().next() != Some("XDTOPackage")
                        || metadata_path.segments().count() != 2
                    {
                        return Err(ProjectionError::malformed(
                            field,
                            "XDTO package reference has the wrong metadata kind".to_string(),
                        ));
                    }
                    Ok(MetaXdtoPackage::Package { metadata_path })
                }
                (XML_SCHEMA_NAMESPACE, "string") if !raw.is_empty() => {
                    Ok(MetaXdtoPackage::Namespace {
                        namespace: raw.to_string(),
                    })
                }
                _ => Err(ProjectionError::unsupported(
                    field,
                    "XDTO package entry has an unsupported typed value".to_string(),
                )),
            }
        })
        .collect()
}

pub fn parse_metadata_object_refs(
    container: roxmltree::Node<'_, '_>,
    public_field: &str,
    expected_kind: &str,
) -> Result<Vec<MetadataAddress>, ProjectionError> {
    if container.attributes().len() != 0 || !node_has_only_whitespace_text(container) {
        return Err(ProjectionError::unsupported(
            public_field,
            "metadata reference container has unexpected attributes or mixed text",
        ));
    }
    container
        .children()
        .filter(roxmltree::Node::is_element)
        .enumerate()
        .map(|(index, item)| {
            let field = format!("{public_field}[{index}]");
            if item.tag_name().namespace() != Some(READABLE_NAMESPACE)
                || item.tag_name().name() != "Item"
            {
                return Err(ProjectionError::unsupported(
                    field,
                    "metadata reference entry is not xr:Item",
                ));
            }
            if item.children().any(|child| child.is_element()) {
                return Err(ProjectionError::malformed(
                    field,
                    "metadata reference entry must contain text only".to_string(),
                ));
            }
            let xsi_type = item
                .attributes()
                .find(|attribute| {
                    attribute.namespace() == Some(XML_SCHEMA_INSTANCE_NAMESPACE)
                        && attribute.name() == "type"
                })
                .map(|attribute| attribute.value())
                .ok_or_else(|| {
                    ProjectionError::malformed(
                        field.clone(),
                        "metadata reference has no xsi:type".to_string(),
                    )
                })?;
            if item.attributes().len() != 1 {
                return Err(ProjectionError::unsupported(
                    field,
                    "metadata reference entry has unexpected attributes",
                ));
            }
            let expanded_type = expand_qname(item, xsi_type, &field)?;
            if expanded_type.namespace != READABLE_NAMESPACE
                || expanded_type.local_name != "MDObjectRef"
            {
                return Err(ProjectionError::malformed(
                    field,
                    "metadata reference has the wrong typed value".to_string(),
                ));
            }
            let raw_value = direct_text_content(item);
            let raw = raw_value.trim();
            let address = MetadataAddress::parse_logical(raw).map_err(|_| {
                ProjectionError::malformed(field.clone(), "metadata reference is malformed")
            })?;
            if address.segments().next() != Some(expected_kind) || address.segments().count() != 2 {
                return Err(ProjectionError::malformed(
                    field,
                    format!("metadata reference must target {expected_kind}"),
                ));
            }
            Ok(address)
        })
        .collect()
}

pub fn parse_web_operation(
    node: roxmltree::Node<'_, '_>,
    index: usize,
) -> Result<MetaWebServiceOperation, ProjectionError> {
    let base = format!("details.operations[{index}]");
    ensure_unique_direct_md_children(node, &["Properties", "ChildObjects"], &base)?;
    let properties = direct_md_child(node, "Properties").ok_or_else(|| {
        ProjectionError::unsupported(
            base.clone(),
            "Web service operation has no Properties".to_string(),
        )
    })?;
    ensure_unique_direct_md_children(
        properties,
        &[
            "Name",
            "Synonym",
            "Comment",
            "XDTOReturningValueType",
            "Nillable",
            "Transactioned",
            "ProcedureName",
            "DataLockControlMode",
        ],
        &base,
    )?;
    ensure_nested_descriptive_properties(properties, &base)?;
    // Режим блокировок Конфигуратор пишет у каждой операции; в ответ он
    // не попадает, но значение вне перечисления платформы отклоняется.
    if direct_md_child(properties, "DataLockControlMode").is_some() {
        let mode = required_child_text(
            properties,
            "DataLockControlMode",
            format!("{base}.dataLockControlMode"),
        )?;
        if !crate::validation::meta_validate_property_enum("DataLockControlMode")
            .contains(&mode.as_str())
        {
            return Err(ProjectionError::malformed(
                format!("{base}.dataLockControlMode"),
                "Web service operation data lock control mode is outside the platform enum"
                    .to_string(),
            ));
        }
    }
    let name = required_child_text(properties, "Name", format!("{base}.name"))?;
    let return_node = direct_md_child(properties, "XDTOReturningValueType").ok_or_else(|| {
        ProjectionError::unsupported(
            format!("{base}.returnType"),
            "Web service operation has no returning XDTO type".to_string(),
        )
    })?;
    let return_type = expand_qname(
        return_node,
        &required_child_text(
            properties,
            "XDTOReturningValueType",
            format!("{base}.returnType"),
        )?,
        &format!("{base}.returnType"),
    )?;
    let nillable = parse_bool(
        &required_child_text(properties, "Nillable", format!("{base}.nillable"))?,
        format!("{base}.nillable"),
    )?;
    let transactioned = parse_bool(
        &required_child_text(properties, "Transactioned", format!("{base}.transactioned"))?,
        format!("{base}.transactioned"),
    )?;
    let procedure = required_child_text(properties, "ProcedureName", format!("{base}.procedure"))?;
    if !unica_metadata::identifier::is_1c_identifier(&name)
        || !unica_metadata::identifier::is_1c_identifier(&procedure)
    {
        return Err(ProjectionError::malformed(
            base,
            "Web service operation name or procedure is not a platform identifier".to_string(),
        ));
    }
    let parameter_container = direct_md_child(node, "ChildObjects").ok_or_else(|| {
        ProjectionError::unsupported(
            format!("{base}.parameters"),
            "Web service operation has no parameter collection".to_string(),
        )
    })?;
    ensure_only_direct_md_children(
        parameter_container,
        &["Parameter"],
        &format!("{base}.parameters"),
    )?;
    let parameters =
        direct_children_with_namespace(parameter_container, MD_CLASSES_NAMESPACE, "Parameter")
            .into_iter()
            .enumerate()
            .map(|(parameter_index, parameter)| {
                parse_web_parameter(parameter, index, parameter_index)
            })
            .collect::<Result<Vec<_>, _>>()?;
    Ok(MetaWebServiceOperation {
        name,
        return_type,
        nillable,
        transactioned,
        procedure,
        parameters,
    })
}

pub fn parse_web_parameter(
    node: roxmltree::Node<'_, '_>,
    operation_index: usize,
    parameter_index: usize,
) -> Result<MetaWebServiceParameter, ProjectionError> {
    let base = format!("details.operations[{operation_index}].parameters[{parameter_index}]");
    ensure_unique_direct_md_children(node, &["Properties"], &base)?;
    let properties = direct_md_child(node, "Properties").ok_or_else(|| {
        ProjectionError::unsupported(
            base.clone(),
            "Web service parameter has no Properties".to_string(),
        )
    })?;
    ensure_unique_direct_md_children(
        properties,
        &[
            "Name",
            "Synonym",
            "Comment",
            "XDTOValueType",
            "Nillable",
            "TransferDirection",
        ],
        &base,
    )?;
    ensure_nested_descriptive_properties(properties, &base)?;
    let name = required_child_text(properties, "Name", format!("{base}.name"))?;
    let type_node = direct_md_child(properties, "XDTOValueType").ok_or_else(|| {
        ProjectionError::unsupported(
            format!("{base}.type"),
            "Web service parameter has no XDTO type".to_string(),
        )
    })?;
    let r#type = expand_qname(
        type_node,
        &required_child_text(properties, "XDTOValueType", format!("{base}.type"))?,
        &format!("{base}.type"),
    )?;
    let nillable = parse_bool(
        &required_child_text(properties, "Nillable", format!("{base}.nillable"))?,
        format!("{base}.nillable"),
    )?;
    let direction =
        match required_child_text(properties, "TransferDirection", format!("{base}.direction"))?
            .as_str()
        {
            "In" => MetaTransferDirection::In,
            "Out" => MetaTransferDirection::Out,
            "InOut" => MetaTransferDirection::InOut,
            _ => {
                return Err(ProjectionError::malformed(
                    format!("{base}.direction"),
                    "Web service transfer direction is outside the platform enum".to_string(),
                ))
            }
        };
    if !unica_metadata::identifier::is_1c_identifier(&name) {
        return Err(ProjectionError::malformed(
            format!("{base}.name"),
            "Web service parameter name is not a platform identifier".to_string(),
        ));
    }
    Ok(MetaWebServiceParameter {
        name,
        r#type,
        nillable,
        direction,
    })
}

pub fn expand_qname(
    node: roxmltree::Node<'_, '_>,
    raw: &str,
    field: &str,
) -> Result<MetaExpandedName, ProjectionError> {
    let (prefix, local_name) = raw.split_once(':').ok_or_else(|| {
        ProjectionError::malformed(
            field.to_string(),
            "XDTO type must be a namespace-qualified name".to_string(),
        )
    })?;
    if !xml_ncname_is_valid(prefix) || !xml_ncname_is_valid(local_name) {
        return Err(ProjectionError::malformed(
            field.to_string(),
            "XDTO type QName is malformed".to_string(),
        ));
    }
    let namespace = node.lookup_namespace_uri(Some(prefix)).ok_or_else(|| {
        ProjectionError::malformed(
            field.to_string(),
            "XDTO type QName prefix is not declared".to_string(),
        )
    })?;
    Ok(MetaExpandedName {
        namespace: namespace.to_string(),
        local_name: local_name.to_string(),
    })
}

pub fn qname_resolves_to(
    node: roxmltree::Node<'_, '_>,
    raw: &str,
    expected_namespace: &str,
    expected_local_name: &str,
) -> bool {
    let Some((prefix, local_name)) = raw.split_once(':') else {
        return false;
    };
    xml_ncname_is_valid(prefix)
        && xml_ncname_is_valid(local_name)
        && local_name == expected_local_name
        && node.lookup_namespace_uri(Some(prefix)) == Some(expected_namespace)
}

#[cfg(test)]
#[path = "../tests/platform/info_projection.rs"]
mod tests;
