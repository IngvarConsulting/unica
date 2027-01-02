//! Metadata argument shapes shared by Can and staged decoding.

use crate::{MetadataKind, RelationEditMode};
use serde_json::{json, Map, Value};
use unica_address::address::NodeKind;
use unica_operation_contract::{object, text, FormatValidator, OperationContract};

const METADATA_HELP: &str = "skills/meta-edit/SKILL.md";

pub const XDTO_NAMESPACE_FORMATS: &[FormatValidator] = &[FormatValidator {
    name: "uri",
    validate: validate_xdto_namespace_uri,
}];

fn validate_xdto_namespace_uri(value: &Value) -> Result<(), String> {
    // Use the same RFC URI parser as JSON Schema's standard URI format.
    value
        .as_str()
        .filter(|text| fluent_uri::Uri::parse(*text).is_ok())
        .map(|_| ())
        .ok_or_else(|| "namespace must be an absolute URI".to_string())
}

pub fn metadata_object_create_input_schema() -> &'static Value {
    static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(|| {
        let kinds = crate::CreatableKind::all().collect::<Vec<_>>();
        let typed = kinds
            .iter()
            .copied()
            .filter(|kind| kind.requires_creation_type())
            .map(crate::CreatableKind::as_str)
            .collect::<Vec<_>>();
        let namespaced = kinds
            .iter()
            .copied()
            .filter(|kind| kind.requires_creation_namespace())
            .map(crate::CreatableKind::as_str)
            .collect::<Vec<_>>();
        let specialized = typed
            .iter()
            .chain(&namespaced)
            .copied()
            .chain(["ScheduledJob"])
            .collect::<Vec<_>>();
        let mut values = object(
            &[
                ("kind", json!({"type":"string","enum":kinds.into_iter().map(crate::CreatableKind::as_str).collect::<Vec<_>>()})),
                // The identifier is checked during staging. Raw decoding
                // must not move it ahead of a later operation's error.
                ("name", json!({"type":"string","minLength":1})),
                ("type", crate::metadata_type_schema()),
                ("method", json!({
                    "type":"string",
                    "pattern":r"^[^:]+:CommonModule\.[^.]+\.Method\.[^.]+$",
                    "description":"Required for ScheduledJob only. Use a qualified CommonModule Method address from the same source set."
                })),
                ("namespace", json!({
                    "type":"string",
                    "pattern":r"^[A-Za-z][A-Za-z0-9+.-]*:(?:[A-Za-z0-9._~:/?@\[\]!$&'()*+,;=-]|%[A-Fa-f0-9]{2})+(?:#(?:[A-Za-z0-9._~:/?@\[\]!$&'()*+,;=-]|%[A-Fa-f0-9]{2})*)?$",
                    "format":"uri",
                    "description":"Explicit namespace URI for a new XDTOPackage. The server validates URI syntax and preserves the supplied spelling."
                })),
            ],
            &["kind", "name"],
        );
        values["anyOf"] = json!([
            {"properties":{"kind":{"enum":typed}},"required":["type"],"not":{"anyOf":[
                {"required":["namespace"]},{"required":["method"]}
            ]}},
            {"properties":{"kind":{"enum":namespaced}},"required":["namespace"],"not":{"anyOf":[
                {"required":["type"]},{"required":["method"]}
            ]}},
            {"properties":{"kind":{"const":"ScheduledJob"}},"required":["method"],"not":{"anyOf":[
                {"required":["type"]},{"required":["namespace"]}
            ]}},
            {"properties":{"kind":{"not":{"enum":specialized}}},"not":{"anyOf":[
                {"required":["type"]},{"required":["namespace"]},{"required":["method"]}
            ]}}
        ]);
        object(&[("at", text(true)), ("values", values)], &["values"])
    })
}

pub fn metadata_object_remove_input_schema() -> &'static Value {
    static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(|| object(&[("at", text(true))], &[]))
}

pub fn metadata_borrow_input_schema() -> &'static Value {
    static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(|| object(&[
        ("at", text(true)),
        ("from", json!({"type":"string","minLength":1})),
        ("overrides", json!({"type":"array","uniqueItems":true,"items":{"type":"string","minLength":1}})),
    ], &["from"]))
}

pub fn metadata_help_create_input_schema() -> &'static Value {
    static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(|| {
        object(
            &[
                ("at", text(true)),
                (
                    "values",
                    object(
                        &[(
                            "lang",
                            json!({"type":"string","minLength":1,"pattern":"^[A-Za-z0-9]+$"}),
                        )],
                        &["lang"],
                    ),
                ),
            ],
            &["values"],
        )
    })
}

pub fn metadata_relation_input_schema() -> &'static Value {
    static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(|| {
        object(
            &[
                ("at", text(true)),
                (
                    "values",
                    crate::metadata_relation_values_input_schema().clone(),
                ),
            ],
            &["values"],
        )
    })
}

/// The node a metadata member contract is asked for: the owner kind and
/// whether the address lies inside a tabular section. Field legality that
/// depends on them (fill values, predefined-item fields) is published only
/// for the node it holds on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetadataSite {
    pub owner: crate::MetadataKind,
    pub in_section: bool,
}

/// `fillValue` is accepted for `collection` at `site`; without a site, for any
/// owner that has the collection.
fn fill_value_allowed(collection: crate::MetaCollection, site: Option<MetadataSite>) -> bool {
    use crate::{metadata_collection_spec, metadata_fill_value_is_allowed, MetaElementScope};
    match site {
        None => metadata_collection_spec(collection).allows_fill_value,
        Some(site) => metadata_fill_value_is_allowed(
            site.owner,
            collection,
            if site.in_section {
                MetaElementScope::TabularSection
            } else {
                MetaElementScope::TopLevel
            },
        ),
    }
}

/// `DenyIncompleteValues` is published for the dimensions of the register
/// kinds whose 8.3.27 dimensions carry it in this slice; a contract without
/// a node does not know its owner and does not offer it.
fn deny_incomplete_values_allowed(
    collection: crate::MetaCollection,
    site: Option<MetadataSite>,
) -> bool {
    collection == crate::MetaCollection::Dimensions
        && site.is_some_and(|site| {
            !site.in_section && crate::metadata_deny_incomplete_values_is_allowed(site.owner)
        })
}

pub const IDENTIFIER_PATTERN: &str = r"^[_A-Za-zА-Яа-яЁё][_A-Za-zА-Яа-яЁё0-9]*$";

/// Field definitions for both the raw typed input and the contextual Can.
/// Raw decoding knows the union; legality belongs to MetaCollectionSpec and
/// conversion, so an inapplicable field does not reorder an earlier error.
fn metadata_element_base_fields() -> &'static Map<String, Value> {
    use crate::{fill_value_schema, metadata_type_schema, position_schema, MetaTemplateKind};
    static FIELDS: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    FIELDS.get_or_init(|| Map::from_iter([
        ("name".into(), json!({"type":"string","minLength":1})),
        ("newName".into(), json!({"type":"string","minLength":1})),
        ("synonym".into(), crate::localized_value_schema()),
        ("comment".into(), json!({"type":"string"})),
        ("type".into(), metadata_type_schema()),
        ("required".into(), json!({"type":"boolean"})),
        ("master".into(), json!({"type":"boolean"})),
        ("mainFilter".into(), json!({"type":"boolean"})),
        ("denyIncompleteValues".into(), json!({"type":"boolean"})),
        ("fillValue".into(), fill_value_schema()),
        ("position".into(), position_schema()),
        (
            "indexing".into(),
            json!({"type":"string","enum":["DontIndex","Index","IndexWithAdditionalOrder"]}),
        ),
        (
            "templateType".into(),
            json!({"type":"string","enum":MetaTemplateKind::ALL.iter().map(|kind| kind.as_str()).collect::<Vec<_>>(),
            "description":"Template kind for a new templates element; omitted it defaults to SpreadsheetDocument (ADR-0072)."}),
        ),
    ]))
}

fn metadata_element_fields(attributes: bool) -> Map<String, Value> {
    let mut fields = metadata_element_base_fields().clone();
    if attributes {
        fields.insert(
            "attributes".into(),
            metadata_element_attributes_schema(metadata_element_input_schema(false, false).clone()),
        );
    }
    fields
}

fn metadata_element_attributes_schema(items: Value) -> Value {
    json!({"type":"array","minItems":1,"items":items})
}

/// Existing internal input: update also carries the synthetic selector name.
/// The finite cached shapes are shared with the productive decoder; this is
/// not a second operation registry or a new argument language.
pub fn metadata_element_input_schema(update: bool, attributes: bool) -> &'static Value {
    use std::sync::OnceLock;
    static ADD: OnceLock<Value> = OnceLock::new();
    static ADD_NESTED: OnceLock<Value> = OnceLock::new();
    static UPDATE: OnceLock<Value> = OnceLock::new();
    let cache = if update {
        &UPDATE
    } else if attributes {
        &ADD
    } else {
        &ADD_NESTED
    };
    cache.get_or_init(|| {
        let mut fields = metadata_element_fields(!update && attributes);
        if !update {
            fields.remove("newName");
            if !attributes {
                fields.remove("templateType");
            }
        } else {
            fields.remove("templateType");
            fields.insert("toolTip".into(), crate::localized_value_schema());
            add_member_choice_fields(&mut fields);
            fields.insert("typeReductionMode".into(), json!({"type":"string", "enum":["Deny", "TransformValues"]}));
            fields.insert("color".into(), enum_value_color_schema());
        }
        json!({"type":"object","additionalProperties":false,"required":["name"],"properties":fields})
    })
}

/// The color of an enumeration value, from 8.5.1: `auto`, `#RRGGBB`, or a
/// web or style color by the name the platform knows, as for a style item.
pub fn enum_value_color_schema() -> Value {
    json!({"anyOf":[
        {"type":"string","enum":["auto"]},
        crate::style_color::StyleItemColor::argument_schema(),
    ]})
}

/// Preserve the host-visible internal envelope while deriving its field
/// definitions from the same input owner. The old envelope is deliberately
/// open and describes nested attributes shallowly; it is not the Can contract.
pub fn metadata_host_element_schema() -> Value {
    let mut fields = metadata_element_fields(true);
    fields.remove("indexing");
    fields["type"] = json!({"$ref":"#/$defs/metadataType"});
    fields["fillValue"] = json!({"$ref":"#/$defs/fillValue"});
    fields["position"] = json!({"$ref":"#/$defs/position"});
    fields["attributes"]["items"] = json!({"type":"object","required":["name"]});
    json!({"type":"object","required":metadata_element_input_schema(false, false)["required"],"properties":fields,
        "description":"Collection element; the legal fields depend on the object kind and collection."})
}

/// Contextual publication is a view of the input fields. The address and
/// collection constrain legality; they do not invent another raw key list.
fn metadata_element_schema(
    collection: crate::MetaCollection,
    update: bool,
    site: Option<MetadataSite>,
) -> Value {
    use crate::{metadata_collection_spec, MetaCollection};
    let spec = metadata_collection_spec(collection);
    let mut fields: Map<String, Value> = metadata_element_base_fields()
        .iter()
        .filter(|(name, _)| match name.as_str() {
            "name" => !update,
            "newName" => update,
            "type" => spec.allows_type,
            "required" => spec.allows_required,
            "fillValue" => fill_value_allowed(collection, site),
            "position" => spec.allows_position,
            "indexing" => spec.allows_indexing,
            "templateType" => false,
            "master" | "mainFilter" => {
                collection == MetaCollection::Dimensions
                    && site.is_some_and(|site| {
                        site.owner == crate::MetadataKind::InformationRegister && !site.in_section
                    })
            }
            "denyIncompleteValues" => {
                if update {
                    deny_incomplete_values_allowed(collection, site)
                } else {
                    collection == MetaCollection::Dimensions
                        && site.is_some_and(|site| {
                            site.owner == crate::MetadataKind::InformationRegister
                                && !site.in_section
                        })
                }
            }
            "synonym" | "comment" => true,
            _ => unreachable!("unclassified Metadata input field: {name}"),
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    if update
        && collection == MetaCollection::Dimensions
        && site.is_some_and(|site| {
            site.owner == crate::MetadataKind::InformationRegister && !site.in_section
        })
    {
        fields.insert(
            "typeReductionMode".into(),
            json!({"type":"string", "enum":["Deny", "TransformValues"]}),
        );
    }
    if update
        && site.is_some_and(|site| {
            crate::operations::metadata_tool_tip_is_allowed(site.owner, collection, site.in_section)
        })
    {
        fields.insert("toolTip".into(), crate::localized_value_schema());
    }
    let selector = if update { "newName" } else { "name" };
    if update
        && matches!(
            collection,
            MetaCollection::Attributes | MetaCollection::Dimensions | MetaCollection::Resources
        )
        && site
            .is_none_or(|site| crate::member_choice_site(site.owner, collection, site.in_section))
    {
        add_member_choice_fields(&mut fields);
    }
    fields[selector]
        .as_object_mut()
        .expect("identifier field")
        .remove("minLength");
    fields[selector]["pattern"] = json!(IDENTIFIER_PATTERN);
    if spec.allows_nested_attributes && !update {
        fields.insert(
            "attributes".into(),
            metadata_element_attributes_schema(metadata_element_schema(
                MetaCollection::Attributes,
                false,
                site.map(|site| MetadataSite {
                    in_section: true,
                    ..site
                }),
            )),
        );
    }
    let mut schema = json!({"type":"object","additionalProperties":false,"properties":fields});
    if update {
        schema["minProperties"] = json!(1);
    } else {
        schema["required"] = metadata_element_input_schema(false, false)["required"].clone();
    }
    schema
}

fn add_member_choice_fields(fields: &mut Map<String, Value>) {
    for property in crate::MemberChoiceProperty::ALL {
        let mut shape = json!({"type":"string"});
        if let Some(values) = property.values() {
            shape["enum"] = json!(values);
        } else {
            shape["description"] = json!("Configuration only: registered managed standard list for one CatalogRef/DocumentRef with table ChoiceMode=true; no executable form BSL or custom commands; empty string clears the setting");
        }
        fields.insert(property.argument().into(), shape);
    }
}

/// The existing host input knows every predefined field. Identifier, UUID
/// and owner legality remain with the typed converters in their old order.
pub fn metadata_predefined_element_input_schema(update: bool) -> &'static Value {
    use crate::{metadata_type_schema, MetaPredefinedAccountType};
    static ADD: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    static UPDATE: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    let cache = if update { &UPDATE } else { &ADD };
    cache.get_or_init(|| {
        let name = json!({"type":"string","minLength":1});
        let flags = json!({"type":"object","additionalProperties":{"type":"boolean"}});
        let fields = Map::from_iter([
            ("id".into(), json!({"type":"string","minLength":1})),
            ("name".into(), name.clone()),
            ("code".into(), text(false)),
            ("description".into(), text(false)),
            ("isFolder".into(), json!({"type":"boolean"})),
            ("type".into(), metadata_type_schema()),
            ("accountType".into(), json!({"type":"string","enum":MetaPredefinedAccountType::ALL.iter().map(|kind| kind.as_str()).collect::<Vec<_>>()})),
            ("offBalance".into(), json!({"type":"boolean"})),
            ("order".into(), text(false)),
            ("accountingFlags".into(), flags.clone()),
            ("extDimensionTypes".into(), json!({"type":"array","items":{"type":"object","additionalProperties":false,
                "required":["name"],"properties":{"name":name,"turnover":{"type":"boolean"},"accountingFlags":flags}}})),
            ("actionPeriodIsBase".into(), json!({"type":"boolean"})),
        ]);
        json!({"type":"object","additionalProperties":false,
            "required":if update { json!(["id"]) } else { json!(["id", "name"]) },
            "properties":fields})
    })
}

/// The canonical address selects the item; the host's optional `name`
/// becomes `newName`. Publish only the fields the owner kind accepts.
fn predefined_item_schema(update: bool, owner: Option<crate::MetadataKind>) -> Value {
    use crate::metadata_predefined_kind_fields;
    let input = metadata_predefined_element_input_schema(update);
    let input_fields = input["properties"]
        .as_object()
        .expect("predefined input fields");
    let mut name = input_fields["name"].clone();
    name.as_object_mut()
        .expect("name field")
        .remove("minLength");
    name["pattern"] = json!(IDENTIFIER_PATTERN);
    let mut fields = Map::new();
    if update {
        fields.insert("newName".into(), name);
    } else {
        let mut id = input_fields["id"].clone();
        id.as_object_mut().expect("id field").remove("minLength");
        id["pattern"] =
            json!("^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$");
        fields.insert("id".into(), id);
        fields.insert("name".into(), name);
    }
    let kind_fields = owner.map(metadata_predefined_kind_fields);
    for (name, schema) in input_fields {
        if matches!(name.as_str(), "id" | "name") {
            continue;
        }
        let common = matches!(name.as_str(), "code" | "description");
        if common || kind_fields.is_none_or(|allowed| allowed.contains(&name.as_str())) {
            fields.insert(name.clone(), schema.clone());
        }
    }
    let mut schema = json!({"type":"object","additionalProperties":false,"properties":fields});
    if update {
        schema["minProperties"] = json!(1);
    } else {
        schema["required"] = input["required"].clone();
    }
    schema
}

pub fn metadata_member_add(
    collection: crate::MetaCollection,
    site: Option<MetadataSite>,
) -> OperationContract {
    use crate::MetaCollection;
    let target = if collection == MetaCollection::Attributes {
        "A metadata object with attributes: <source-set>:<Kind>.<Name> adds header attributes; <source-set>:<Kind>.<Name>.TabularSection.<T> adds attributes of that tabular section."
    } else {
        "A metadata object with this collection: <source-set>:<Kind>.<Name>."
    };
    let example_args = match collection {
        MetaCollection::Attributes | MetaCollection::Dimensions => {
            json!({"items":[{"name":"Sample",
            "type":{"variants":[{"kind":"string","length":50,"allowedLength":"variable"}]}}]})
        }
        // Ресурс регистра накопления числовой: пример годится всем регистрам.
        MetaCollection::Resources => json!({"items":[{"name":"Sample",
            "type":{"variants":[{"kind":"number","digits":15,"fraction":2,"sign":"any"}]}}]}),
        _ => json!({"items":[{"name":"Sample"}]}),
    };
    OperationContract {
        schema: object(
            &[
                ("at", text(true)),
                ("items", json!({"type":"array","minItems":1,"items":metadata_element_schema(collection, false, site)})),
            ],
            &["items"],
        ),
        target,
        effect: "Add new members after the existing ones, or at position.before/position.after an existing sibling. A name already used in the collection is refused.",
        notes: "Read the collection branch of the target before choosing a new valid 1C identifier. A new node is addressable only after the plan is executed; within one apply call a later operation may already address it. Cross-field rules — fillValue needs an explicit type and must match it — are checked by the planner, not by this schema.",
        example_args,
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub fn metadata_member_set(
    collection: crate::MetaCollection,
    site: Option<MetadataSite>,
) -> OperationContract {
    OperationContract {
        schema: object(
            &[
                ("at", text(true)),
                ("values", metadata_element_schema(collection, true, site)),
            ],
            &["values"],
        ),
        target: if collection == crate::MetaCollection::Attributes {
            "The existing attribute: <source-set>:<Kind>.<Name>.Attribute.<A> or <source-set>:<Kind>.<Name>.TabularSection.<T>.Attribute.<A>."
        } else {
            "The existing member at its own address: <source-set>:<Kind>.<Name>.<Leaf>.<Member>."
        },
        effect: "Change the listed fields of the member; newName renames it. Unlisted fields stay.",
        notes: "The member is named by its address, not by values.name. Read the member first. Cross-field rules — fillValue must match the member type — are checked by the planner, not by this schema.",
        example_args: json!({"values":{"synonym":"ru = 'Sample'"}}),
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub fn metadata_member_remove() -> OperationContract {
    OperationContract {
        schema: object(&[("at", text(true))], &[]),
        target:
            "The existing member at its own address: <source-set>:<Kind>.<Name>.<Leaf>.<Member>.",
        effect: "Remove the member from its owner.",
        notes: "The member is named by its address; the operation takes no other arguments.",
        example_args: json!({}),
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub fn metadata_attribute_copy() -> OperationContract {
    OperationContract {
        schema: object(
            &[
                ("at", text(true)),
                (
                    "values",
                    object(
                        &[("name", json!({"type":"string", "pattern": IDENTIFIER_PATTERN}))],
                        &["name"],
                    ),
                ),
            ],
            &["values"],
        ),
        target: "The source attribute: <source-set>:Catalog.<Name>.TabularSection.<T>.Attribute.<A> of a configuration.",
        effect: "Add a copy of the source attribute under values.name at the end of the same tabular section, with a new UUID and every other setting and translation of the source.",
        notes: "References inside the copy keep their targets; references to the source stay on the source. A source with nested identities or references to its own name or UUID is refused.",
        example_args: json!({"values":{"name":"Copy"}}),
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub fn metadata_object_create() -> OperationContract {
    let mut schema = metadata_object_create_input_schema().clone();
    schema["properties"]["values"]["properties"]["name"]["pattern"] = json!(IDENTIFIER_PATTERN);
    OperationContract {
        schema,
        target: "The Configuration root: <source-set>:Configuration.",
        effect: "Create and register a new metadata object with its minimal supported files.",
        notes: "Choose an unused valid 1C identifier. FilterCriterion also requires type as a structured metadata type and starts with empty content. XDTOPackage requires an explicit namespace URI and starts with no types. ScheduledJob requires values.method. In the same apply call as EventSubscription creation, set Event and Handler with props.set and select the Source with relation.add or relation.replace. Configure other properties and members with subsequent operations in the same apply call.",
        example_args: json!({"values":{"kind":"Catalog","name":"Sample"}}),
        help: "skills/meta-add/SKILL.md",
        format_validators: XDTO_NAMESPACE_FORMATS,
    }
}

pub fn metadata_object_copy(kind: Option<NodeKind>) -> OperationContract {
    let (kinds, example_kind, target) = match kind {
        Some(NodeKind::Catalog) => (
            "Catalog",
            "Catalog",
            "The Catalog collection of an ordinary configuration: <source-set>:Catalog.",
        ),
        Some(NodeKind::Document) => (
            "Document",
            "Document",
            "The Document collection of an ordinary configuration: <source-set>:Document.",
        ),
        _ => (
            "(?:Catalog|Document)",
            "Document",
            "A Catalog or Document collection of an ordinary configuration.",
        ),
    };
    let from_pattern = format!(
        r"^[^:]+:{kinds}\.{}",
        IDENTIFIER_PATTERN.trim_start_matches('^')
    );
    OperationContract {
        schema: object(
            &[
                ("at", text(true)),
                ("values", object(
                    &[
                        ("from", json!({"type":"string", "pattern": from_pattern,
                            "description":"Qualified address of a registered object of the same kind in this source set."})),
                        ("name", json!({"type":"string", "pattern": IDENTIFIER_PATTERN})),
                    ],
                    &["from", "name"],
                )),
            ],
            &["values"],
        ),
        target,
        effect: "Copy the object and its owned resources, and register it under the new name.",
        notes: "Use a registered object of the same kind in the addressed source set and an unused 1C identifier. Managed forms are copied with catalogs and documents. Documents also support known ordinary form layouts.",
        example_args: json!({"values":{"from":format!("main:{example_kind}.Source"),"name":"Copy"}}),
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub fn metadata_object_rename() -> OperationContract {
    OperationContract {
        schema: object(
            &[
                ("at", text(true)),
                ("values", object(
                    &[("newName", json!({"type":"string", "pattern": IDENTIFIER_PATTERN}))],
                    &["newName"],
                )),
            ],
            &["values"],
        ),
        target: "An existing Catalog in an ordinary Designer XML 2.20 configuration.",
        effect: "Rename the catalog, its registration and owned resources, preserving its identifiers. Update recognized XML references to its type in the same source set.",
        notes: "Choose an unused 1C identifier and preview this operation by itself. The selected source set is checked for XML and BSL references. A change of letter case only, an unsupported dependency or a ConfigDumpInfo.xml file refuses the plan. The existing vendor support policy applies to the catalog and the changed references. Publishing the execution token applies all edits together.",
        example_args: json!({"values":{"newName":"NewName"}}),
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub fn metadata_object_remove() -> OperationContract {
    OperationContract {
        schema: metadata_object_remove_input_schema().clone(),
        target: "The existing metadata object: <source-set>:<Kind>.<Name>.",
        effect: "Remove the object descriptor, its resource directory and its registration.",
        notes: "Remove references from other metadata first. In a configuration, CommonAttribute, CommonCommand, CommonPicture, FunctionalOption, FunctionalOptionsParameter, Style, StyleItem, PaletteColor, XDTOPackage and Subsystem require a complete check with no references, including code and compositions. A top-level subsystem also requires empty content and no child subsystems. For the other kinds, references only in module code or in query-language text (form and data composition queries, data composition expressions of templates and dynamic lists, role access restriction conditions; English or Russian kind names) are listed by address and line in the code_references warning of the plan; that text is left as it is, and executing its token confirms the removal. For those other kinds, compositions that list the object — subsystem content, role rights, command interfaces, the home page, exchange plan and functional option content — lose its entries in the same apply, named in the composition_cleaned warning of the plan. A removed command group also leaves the command interfaces of subsystems, the main section and forms: a form item keeps its other settings and goes whole only when nothing but the command and its type is left; the commands placed in the group return to their default groups. An editable vendor object is removed while staying on support; a locked vendor object, or one with a locked child, refuses under the deny support policy until a separate supportRule.set apply takes it off support, warns support_locked under warn and is removed silently under off. The support marker is not changed.",
        example_args: json!({}),
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub(crate) fn metadata_extension_update() -> OperationContract {
    let values = object(
        &[
            (
                "input",
                json!({"type":"string", "minLength":1, "description":"Workspace-relative path to the new .cfe file."}),
            ),
            (
                "baseline",
                json!({"type":"string", "minLength":1, "description":"Workspace-relative path to the installed .cfe when a confirmed baseline is unavailable."}),
            ),
        ],
        &["input"],
    );
    OperationContract {
        schema: object(&[("at", text(true)), ("values", values)], &["values"]),
        target: "The Configuration root of an existing Designer extension set.",
        effect: "Prepare replacement of the selected extension from a CFE package after checking the baseline.",
        notes: "The packages must match the extension's name, UUID and Designer format. Apply publishes only this source set; applying it to the infobase is a separate operation.",
        example_args: json!({"values":{"input":"imports/Delivery-1.1.cfe","baseline":"imports/Delivery-1.0.cfe"}}),
        help: "skills/cfe-init/SKILL.md",
        format_validators: &[],
    }
}

pub fn metadata_object_borrow() -> OperationContract {
    OperationContract {
        schema: metadata_borrow_input_schema().clone(),
        target: "The extension Configuration root: <extension-source-set>:Configuration.",
        effect: "Borrow or refresh the named parent object, or borrow a parent form, preserving the extension's identity and local data.",
        notes: "exampleArgs is a template: replace parent and Sample with an existing object in a distinct admitted parent source set. from is a qualified address of a named top-level object, Enum.EnumValue or object managed Form; read that source first. A Form is borrowed with its own minimal Form.xml equal to its BaseForm, and its owner is borrowed first when the extension lacks it. overrides names supported transferred properties; an empty array is allowed for a top-level object but any overrides field is refused for EnumValue and Form. Refresh preserves the established override set.",
        example_args: json!({"from":"parent:Catalog.Sample"}),
        help: "skills/cfe-borrow/SKILL.md",
        format_validators: &[],
    }
}

pub fn metadata_help_create() -> OperationContract {
    OperationContract {
        schema: metadata_help_create_input_schema().clone(),
        target: "The existing metadata object: <source-set>:<Kind>.<Name>.",
        effect: "Create Ext/Help.xml and Ext/Help/<lang>.html; add IncludeHelpInContents=false to owner forms that lack that property.",
        notes: "lang is required and contains only ASCII letters and digits, for example ru or en. Creation is refused if help already exists; existing help and forms are preserved. Plan this root-inspecting operation before other changes in the batch.",
        example_args: json!({"values":{"lang":"ru"}}),
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub fn metadata_relation(mode: RelationEditMode, owner: Option<MetadataKind>) -> OperationContract {
    use crate::{metadata_relation_specs, metadata_relation_values_schema, MetaRelation};
    let relation = owner
        .map(|kind| {
            metadata_relation_specs(kind)
                .first()
                .map(|spec| spec.relation)
        })
        .unwrap_or(Some(MetaRelation::Owners));
    let example_args = relation
        .map(|relation| {
            let targets = match relation {
                MetaRelation::Owners | MetaRelation::BasedOn => {
                    json!([{"metadataPath":"Catalog.Sample"}])
                }
                MetaRelation::RegisterRecords => {
                    json!([{"metadataPath":"InformationRegister.Sample"}])
                }
                MetaRelation::InputByString => {
                    json!([{"fieldPath":"Catalog.Sample.Attribute.Code"}])
                }
                MetaRelation::Source => {
                    json!([{"kind":"family","sourceClass":"catalogObject"}])
                }
            };
            json!({"values":{"relation":relation.as_str(),"targets":targets}})
        })
        .unwrap_or_else(|| json!({}));
    let mut schema = metadata_relation_input_schema().clone();
    schema["properties"]["values"] = metadata_relation_values_schema(owner);
    OperationContract {
        schema,
        target: "The existing metadata object that owns this relation: <source-set>:<Kind>.<Name>.",
        effect: match mode {
            RelationEditMode::Add => {
                "Add the listed relation targets, preserving existing targets."
            }
            RelationEditMode::Remove => {
                "Remove the listed relation targets, preserving other targets."
            }
            RelationEditMode::Replace => {
                "Replace the relation's logical targets with the listed set."
            }
        },
        notes: if relation.is_none() {
            "This owner kind has no supported relations. Its relation field rejects every value; there is no executable argument example on this node."
        } else {
            "exampleArgs is a template: replace Sample targets with existing objects or fields allowed for this owner. The owner kind narrows the relation and target shape. targets is nonempty; mode is selected by the operation name. Read targets first. Field existence, same-owner paths, source-class compatibility and the final nonempty EventSubscription source are checked by the planner. Existing XML namespaces and unrelated data are preserved."
        },
        example_args,
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub fn metadata_predefined_add(owner: Option<MetadataKind>) -> OperationContract {
    OperationContract {
        schema: object(&[("at", text(true)), ("items", json!({"type":"array","minItems":1,"items":predefined_item_schema(false, owner)}))], &["items"]),
        target: "A metadata object with predefined items: <source-set>:<Kind>.<Name>. Read its PredefinedItem branch first; a new item needs a new UUID id and a new name.",
        effect: "Add predefined items to Ext/Predefined.xml of the owner; the file is created with the first item.",
        notes: "Predefined items are named by their address; there is no id or name selector argument. Item names are unique within the owner at every depth; an add or rename onto a used name is refused. The fields beyond code and description depend on the owner kind.",
        example_args: json!({"items":[{"id":"a1b2c3d4-1111-4111-8111-111111111111","name":"Sample","description":"Sample item"}]}),
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub fn metadata_predefined_set(owner: Option<MetadataKind>) -> OperationContract {
    OperationContract {
        schema: object(&[("at", text(true)), ("values", predefined_item_schema(true, owner))], &["values"]),
        target: "The existing item: <source-set>:<Kind>.<Name>.PredefinedItem.<ItemName>. The id is not an input.",
        effect: "Change the listed fields of the item; newName renames it. Unlisted fields stay.",
        notes: "Predefined items are named by their address; there is no id or name selector argument. Item names are unique within the owner at every depth; an add or rename onto a used name is refused. The fields beyond code and description depend on the owner kind.",
        example_args: json!({"values":{"description":"Sample item"}}),
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub fn metadata_exchange_content_set() -> OperationContract {
    OperationContract {
        schema: object(&[("at", text(true)), ("items", json!({"type":"array", "minItems":1,
            "items":{"type":"object", "additionalProperties":false, "required":["at","autoRecord"],
            "properties":{"at":{"type":"string"},"autoRecord":{"type":"string","enum":["Allow","Deny"]}}}}))], &["items"]),
        target: "An ExchangePlan: <source-set>:ExchangePlan.<Name>.",
        effect: "Update the listed Content.xml entries, appending new targets and preserving unlisted entries and their AutoRecord values.",
        notes: "Each item names an existing Catalog, Document, Constant, ChartOfCharacteristicTypes, ChartOfAccounts, ChartOfCalculationTypes, InformationRegister, AccumulationRegister, AccountingRegister, CalculationRegister, BusinessProcess or Task of the same source set. AutoRecord is the XML value Allow or Deny; this does not prove runtime change registration. A plan without Content.xml has an empty composition and the first item creates the file. Damaged Content.xml and repeated targets are refused. An equivalent repeat preserves all bytes.",
        example_args: json!({"items":[{"at":"main:Catalog.Items","autoRecord":"Allow"}]}),
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub fn metadata_predefined_remove() -> OperationContract {
    OperationContract {
        schema: object(&[("at", text(true))], &[]),
        target: "The existing item: <source-set>:<Kind>.<Name>.PredefinedItem.<ItemName>.",
        effect: "Remove the item with its nested items; the file is removed with the last item.",
        notes: "Predefined items are named by their address; there is no id or name selector argument. Item names are unique within the owner at every depth; an add or rename onto a used name is refused. The fields beyond code and description depend on the owner kind.",
        example_args: json!({}),
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub fn metadata_template_add() -> OperationContract {
    let kinds: Vec<_> = crate::MetaTemplateKind::ALL
        .iter()
        .map(|kind| kind.as_str())
        .collect();
    let kind = json!({"default":"SpreadsheetDocument","anyOf":[{"type":"string","enum":kinds},{"not":{"type":"string"}}]});
    OperationContract {
        schema: object(&[("at",text(true)),("items",json!({"type":"array","minItems":1,"items":object(&[
            ("name",text(true)),("templateType",kind),("synonym",json!({}))], &["name"])}))], &["items"]),
        target: "An existing metadata owner that exposes template.add in can. Read its Template collection before choosing a new valid 1C identifier.",
        effect: "Register a new template and its initial content. The new address exists only after execution of the saved plan; preview does not create it.",
        notes: "The kind vocabulary comes from MetaTemplateKind. Current initial-content synthesis supports SpreadsheetDocument and DataCompositionSchema; HTMLDocument, TextDocument and BinaryData are typed refusals (tracked gap #992). Missing or non-string templateType uses SpreadsheetDocument for compatibility. synonym is accepted but currently ignored. A new DCS has no dataset. For MXL, add areas with area.add on the template, then change their cells with mxl.set at Template.<name>.Area.<area>; view returns a node projection, not a round-trip JSON DSL.",
        example_args: json!({"items":[{"name":"PrintLayout","templateType":"SpreadsheetDocument"}]}),
        help: REPORTS_HELP,
        format_validators: &[],
    }
}

pub fn metadata_template_set() -> OperationContract {
    OperationContract {
        schema: object(
            &[
                ("at", text(true)),
                (
                    "values",
                    json!({"type":"object","additionalProperties":false,"minProperties":1,
            "properties":{"synonym":crate::localized_value_schema(),"comment":{"type":"string"},
                "templateType":{"type":"string","enum":crate::MetaTemplateKind::ALL.iter().map(|kind| kind.as_str()).collect::<Vec<_>>()}}}),
                ),
            ],
            &["values"],
        ),
        target: "The existing template: <source-set>:<Kind>.<Name>.Template.<T>.",
        effect:
            "Change the listed properties of the template descriptor. Unlisted properties stay.",
        notes: "The template is named by its address; there is no name argument.",
        example_args: json!({"values":{"synonym":"ru = 'Sample'"}}),
        help: METADATA_HELP,
        format_validators: &[],
    }
}

pub fn metadata_template_remove() -> OperationContract {
    OperationContract {
        schema: object(&[("at", text(true))], &[]),
        target: "The existing template: <source-set>:<Kind>.<Name>.Template.<T>.",
        effect: "Remove the template descriptor and its content, and clear owner properties that pointed at it.",
        notes: "The template is named by its address; there is no name argument.",
        example_args: json!({}),
        help: METADATA_HELP,
        format_validators: &[],
    }
}

const REPORTS_HELP: &str = "references/use-cases/reports-printing.md";
