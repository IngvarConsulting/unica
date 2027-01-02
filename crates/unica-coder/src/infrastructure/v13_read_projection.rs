use crate::domain::node_view::{BranchRef, CollectionView, NodeView, NodeViewData};
use unica_bsl::projection::EventProjection;
use unica_execution_contract::view_error::ViewError;

use crate::infrastructure::logical_tree::{LogicalReader, LogicalTreeRoute};
use serde_json::{json, Map, Value};
use unica_address::address::{member_address, AddressSegment, NodeKind, QualifiedAddress};
use unica_refusal::{RefusalCode, RefusalDetail};

mod form;
mod form_appearance;
mod form_settings;
mod member_properties;
mod metadata;
#[cfg(test)]
pub(crate) use metadata::address_coverage as metadata_address_coverage;
mod role;
pub mod structured_properties;
pub use metadata::borrowing_props;
use role::project_role;

// resource-limit: view.projected-branches
// class: format
// unit: count
// scope: record
// value: 256
// resource: Число ветвей видов в проекции узла view.
// status: unproven
// origin: cec3ddf7c
// problem: неизвестно
// on-reach: тихо: ветви сверх 256 отбрасываются (.take).
const MAX_PROJECTED_BRANCHES: usize = 256;
// resource-limit: view.compact-property-bytes
// class: format
// unit: bytes
// scope: record
// value: 2048
// resource: Размер сериализованного составного свойства в компактной проекции метаданных и XDTO.
// status: unproven
// origin: cec3ddf7c
// problem: неизвестно
// on-reach: Свойство не включается в props; limits называет предел и адрес <узел>.Props.<имя>, по которому view отдаёт свойство целиком.
// issue: #2088
const MAX_COMPACT_PROP_BYTES: usize = 2_048;
// Заголовок узла ограничен тем же пределом, что и компактное свойство.
const _: () = assert!(MAX_COMPACT_PROP_BYTES == crate::domain::node_view::MAX_TITLE_BYTES);

pub(super) fn project_typed_payload(
    route: &LogicalTreeRoute,
    payload: Value,
) -> Result<NodeViewData, ViewError> {
    project_typed_payload_inner(route, payload, None, None)
}

pub(super) fn project_typed_payload_with_form_events(
    route: &LogicalTreeRoute,
    payload: Value,
    events: &[EventProjection],
) -> Result<NodeViewData, ViewError> {
    project_typed_payload_inner(route, payload, Some(events), None)
}

pub(super) fn project_typed_payload_for_source(
    route: &LogicalTreeRoute,
    payload: Value,
    source_kind: unica_source_contract::SourceSetKind,
) -> Result<NodeViewData, ViewError> {
    project_typed_payload_inner(route, payload, None, Some(source_kind))
}

fn project_typed_payload_inner(
    route: &LogicalTreeRoute,
    payload: Value,
    form_events: Option<&[EventProjection]>,
    source_kind: Option<unica_source_contract::SourceSetKind>,
) -> Result<NodeViewData, ViewError> {
    validate_reader_payload(route.reader(), &payload)?;
    if route.at().form_metadata_owner().is_some() {
        return metadata::project_form_metadata(route.at(), &payload);
    }
    let root_depth = route
        .reader_metadata_path()
        .map(|target| target.as_str().split('.').count().div_ceil(2))
        .unwrap_or_else(|| {
            usize::from(
                route.reader() == LogicalReader::Configuration
                    || (route.reader() == LogicalReader::Metadata
                        && route
                            .at()
                            .segments()
                            .first()
                            .is_some_and(|segment| segment.name().is_some())),
            )
        });
    let root_depth = root_depth + route.nested_subsystems().len();
    let suffix = &route.at().segments()[root_depth.min(route.at().segments().len())..];
    match route.reader() {
        LogicalReader::Configuration => return project_configuration(route.at(), &payload, suffix),
        LogicalReader::Metadata => {
            return metadata::project_metadata_for_source(
                route.at(),
                &payload,
                suffix,
                source_kind,
            );
        }
        LogicalReader::Form => {
            return form::project_form(route.at(), &payload, suffix, form_events)
        }
        LogicalReader::Role => return project_role(route.at(), &payload, suffix),
        LogicalReader::Subsystem => return project_subsystem(route.at(), &payload, suffix),
        LogicalReader::Interface => {
            return project_subsystem_interface(route.at(), &payload, suffix)
        }
        LogicalReader::Xdto => return project_xdto(route.at(), &payload, suffix),
        LogicalReader::Dcs => return project_dcs(route.at(), &payload, suffix),
        LogicalReader::Mxl => return project_mxl(route.at(), &payload, suffix),
        _ => {}
    }
    if suffix.is_empty() {
        return Ok(NodeViewData::Node(known_reader_node(
            route.reader(),
            route.at(),
            route
                .at()
                .segments()
                .last()
                .map(AddressSegment::kind)
                .unwrap_or(NodeKind::Configuration),
            &payload,
        )));
    }
    project_known_suffix(route.reader(), route.at(), &payload, suffix)
}

fn project_dcs(
    address: &QualifiedAddress,
    payload: &Value,
    suffix: &[AddressSegment],
) -> Result<NodeViewData, ViewError> {
    if suffix.is_empty() {
        return Ok(NodeViewData::Node(known_reader_node(
            LogicalReader::Dcs,
            address,
            NodeKind::Template,
            payload,
        )));
    }
    if suffix.len() == 1 && suffix[0].kind() == NodeKind::Item && suffix[0].name().is_none() {
        // Связи наборов не имеют устойчивой идентичности: они остаются
        // строками, выбираемыми составным ключом. Источники данных
        // адресуются сами: `DataSource.<имя>` (#1357).
        let rows = payload
            .get("links")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, link)| {
                let mut row = link.as_object().cloned().unwrap_or_default();
                row.insert("kind".into(), serde_json::json!("DataSetLink"));
                row.insert("index".into(), serde_json::json!(index));
                Value::Object(row)
            })
            .collect();
        return Ok(NodeViewData::Collection(CollectionView::new(
            NodeView::new(address.to_string(), "Item", "Item", Map::new()),
            rows,
        )));
    }
    if let [setting, property] = suffix {
        if setting.kind() == NodeKind::Setting
            && property.kind() == NodeKind::Property
            && property.name().is_none()
        {
            let variant = setting
                .name()
                .and_then(|name| {
                    payload
                        .get("variants")
                        .and_then(|items| select_named(items, name))
                })
                .ok_or_else(|| {
                    ViewError::new(RefusalCode::NotFound, "DCS setting was not found")
                })?;
            let rows = variant
                .get("settingItems")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            return Ok(NodeViewData::Collection(CollectionView::new(
                NodeView::new(address.to_string(), "Property", "Property", Map::new()),
                rows,
            )));
        }
    }
    if let [total] = suffix {
        if total.kind() == NodeKind::Total {
            return project_dcs_totals(address, payload, total.name());
        }
    }
    let dataset_segment = &suffix[0];
    if dataset_segment.kind() == NodeKind::Setting && suffix.len() > 1 {
        return project_dcs_structure(address, payload, &suffix[0], &suffix[1..]);
    }
    if dataset_segment.kind() != NodeKind::DataSet {
        return project_known_suffix(LogicalReader::Dcs, address, payload, suffix);
    }
    let mut datasets = payload
        .get("dataSets")
        .ok_or_else(|| ViewError::new(RefusalCode::NotFound, "DCS has no datasets"))?;
    let mut consumed = 0;
    let mut current = None;
    for segment in suffix
        .iter()
        .take_while(|segment| segment.kind() == NodeKind::DataSet)
    {
        consumed += 1;
        let Some(name) = segment.name() else {
            if consumed != suffix.len() {
                return Err(ViewError::new(
                    RefusalCode::NotFound,
                    "dataset collection cannot have children",
                ));
            }
            return Ok(NodeViewData::Collection(CollectionView::new(
                NodeView::new(address.to_string(), "DataSet", "DataSet", Map::new()),
                collection_items(LogicalReader::Dcs, address, NodeKind::DataSet, datasets),
            )));
        };
        let matches = datasets
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item_identity(item) == Some(name))
            .collect::<Vec<_>>();
        if matches.len() != 1 {
            return Err(ViewError::new(
                RefusalCode::NotFound,
                format!("dataset {name} was not found uniquely"),
            ));
        }
        let selected = matches[0];
        current = Some(selected);
        datasets = selected.get("items").unwrap_or(&Value::Null);
    }
    let dataset =
        current.ok_or_else(|| ViewError::new(RefusalCode::NotFound, "dataset was not found"))?;
    if consumed == suffix.len() {
        let node = node_from_value(LogicalReader::Dcs, address, NodeKind::DataSet, dataset);
        let mut branches = known_reader_branches(LogicalReader::Dcs, address, dataset);
        if let Some(parameters) = payload.get("parameters").and_then(Value::as_array) {
            branches.push(BranchRef::new(
                format!("{address}.Parameter"),
                parameters.len(),
            ));
        }
        return Ok(NodeViewData::Node(node.with_branches(branches)));
    }
    let [detail] = &suffix[consumed..] else {
        return Err(ViewError::new(
            RefusalCode::NotFound,
            "DCS projection did not consume the complete suffix",
        ));
    };
    let selected = match detail.kind() {
        NodeKind::Field => dataset.get("fields"),
        NodeKind::Parameter => payload.get("parameters"),
        NodeKind::Query => dataset.get("query"),
        _ => None,
    }
    .ok_or_else(|| {
        ViewError::new(
            RefusalCode::NotFound,
            format!("DCS dataset has no {} projection", detail.kind().as_str()),
        )
    })?;
    if detail.name().is_none() {
        return Ok(NodeViewData::Collection(CollectionView::new(
            NodeView::new(
                address.to_string(),
                detail.kind().as_str(),
                detail.kind().as_str(),
                Map::new(),
            ),
            collection_items(LogicalReader::Dcs, address, detail.kind(), selected),
        )));
    }
    let name = detail.name().unwrap();
    let item = select_named(selected, name).ok_or_else(|| {
        ViewError::new(
            RefusalCode::NotFound,
            format!("DCS {} `{name}` was not found", detail.kind().as_str()),
        )
    })?;
    Ok(NodeViewData::Node(NodeView::new(
        address.to_string(),
        detail.kind().as_str(),
        name,
        reader_node_props(LogicalReader::Dcs, detail.kind(), item),
    )))
}

fn dcs_structure_props(row: &Value) -> Map<String, Value> {
    row.as_object()
        .into_iter()
        .flatten()
        .filter(|(key, value)| {
            !value.is_null() && !matches!(key.as_str(), "index" | "parentIndex" | "name")
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn dcs_structure_node(address: &QualifiedAddress, rows: &[Value], index: usize) -> NodeView {
    let name = rows[index]
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Item");
    let count = unica_dcs::structure::dcs_structure_scope(rows, Some(index)).len();
    let branches = (count > 0)
        .then(|| BranchRef::new(format!("{address}.Item"), count))
        .into_iter()
        .collect();
    NodeView::new(
        address.to_string(),
        "Item",
        name,
        dcs_structure_props(&rows[index]),
    )
    .with_branches(branches)
}

/// Число строк структуры, которые показывает ветвь `Setting.V.Item`.
fn dcs_structure_root_count(variant: &Value) -> usize {
    variant
        .get("structureItems")
        .and_then(Value::as_array)
        .map_or(0, |rows| {
            unica_dcs::structure::dcs_structure_scope(rows, None).len()
        })
}

/// Элементы структуры варианта: `Setting.V.Item[.<имя>[.Item.<имя>…]]`.
/// Именованный элемент, единственный по имени в своей области, — узел с
/// адресом; безымянные и повторённые остаются строками данных.
fn project_dcs_structure(
    address: &QualifiedAddress,
    payload: &Value,
    setting: &AddressSegment,
    rest: &[AddressSegment],
) -> Result<NodeViewData, ViewError> {
    let variant = setting
        .name()
        .and_then(|name| {
            payload
                .get("variants")
                .and_then(|variants| select_named(variants, name))
        })
        .ok_or_else(|| ViewError::new(RefusalCode::NotFound, "DCS setting was not found"))?;
    let rows = variant
        .get("structureItems")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut scope = None;
    for (position, segment) in rest.iter().enumerate() {
        if segment.kind() != NodeKind::Item {
            return Err(ViewError::new(
                RefusalCode::NotFound,
                "DCS setting structure is addressed by `Item.<name>` segments",
            ));
        }
        let Some(name) = segment.name() else {
            if position + 1 != rest.len() {
                return Err(ViewError::new(
                    RefusalCode::NotFound,
                    "the structure collection has no addressed children",
                ));
            }
            let members = unica_dcs::structure::dcs_structure_scope(rows, scope);
            let items = members
                .iter()
                .map(|index| {
                    unica_dcs::structure::dcs_structure_address_name(rows, &members, *index)
                        .and_then(|name| address.member(name).ok())
                        .and_then(|at| {
                            serde_json::to_value(dcs_structure_node(&at, rows, *index)).ok()
                        })
                        .unwrap_or_else(|| rows[*index].clone())
                })
                .collect();
            return Ok(NodeViewData::Collection(CollectionView::new(
                NodeView::new(address.to_string(), "Item", "Item", Map::new()),
                items,
            )));
        };
        scope = Some(unica_dcs::structure::dcs_structure_child(rows, scope, name).ok_or_else(|| {
            ViewError::new(
                RefusalCode::NotFound,
                format!(
                    "DCS structure item `{name}` was not found uniquely; read the Item collection of its parent"
                ),
            )
        })?);
    }
    let index = scope.ok_or_else(|| {
        ViewError::new(
            RefusalCode::NotFound,
            "DCS setting structure is addressed by `Item.<name>` segments",
        )
    })?;
    Ok(NodeViewData::Node(dcs_structure_node(address, rows, index)))
}

/// Итоги схемы: `Template.T.Total[.<dataPath>]`. Итог адресуется путём
/// поля, только если этот путь единственный: итоги одного поля по разным
/// группировкам остаются строками и адрес за читателя не выбирают (#1357).
fn project_dcs_totals(
    address: &QualifiedAddress,
    payload: &Value,
    name: Option<&str>,
) -> Result<NodeViewData, ViewError> {
    let totals = payload
        .get("totalFields")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let path = |item: &Value| {
        item.get("dataPath")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let unique = |wanted: &str| {
        totals
            .iter()
            .filter(|item| path(item).as_deref() == Some(wanted))
            .count()
            == 1
    };
    let Some(name) = name else {
        let items = totals
            .iter()
            .map(|item| match path(item) {
                Some(data_path) if unique(&data_path) => {
                    collection_item(LogicalReader::Dcs, address, NodeKind::Total, item)
                }
                _ => Value::Object(reader_node_props_with_path(item)),
            })
            .collect();
        return Ok(NodeViewData::Collection(CollectionView::new(
            NodeView::new(address.to_string(), "Total", "Total", Map::new()),
            items,
        )));
    };
    let item = totals
        .iter()
        .find(|item| path(item).as_deref() == Some(name))
        .filter(|_| unique(name))
        .ok_or_else(|| {
            ViewError::new(
                RefusalCode::NotFound,
                format!("DCS total `{name}` was not found uniquely; read the Total collection"),
            )
        })?;
    Ok(NodeViewData::Node(known_reader_node(
        LogicalReader::Dcs,
        address,
        NodeKind::Total,
        item,
    )))
}

fn reader_node_props_with_path(item: &Value) -> Map<String, Value> {
    let mut props = reader_node_props(LogicalReader::Dcs, NodeKind::Total, item);
    if let Some(path) = item.get("dataPath") {
        props.insert("dataPath".into(), path.clone());
    }
    props
}

fn project_mxl(
    address: &QualifiedAddress,
    payload: &Value,
    suffix: &[AddressSegment],
) -> Result<NodeViewData, ViewError> {
    if suffix.is_empty() {
        return Ok(NodeViewData::Node(known_reader_node(
            LogicalReader::Mxl,
            address,
            NodeKind::Template,
            payload,
        )));
    }
    let area_segment = &suffix[0];
    if area_segment.kind() != NodeKind::Area {
        return Err(ViewError::new(
            RefusalCode::NotFound,
            "MXL projection starts at Area",
        ));
    }
    let areas = payload
        .get("areas")
        .ok_or_else(|| ViewError::new(RefusalCode::NotFound, "MXL has no named areas"))?;
    let Some(area_name) = area_segment.name() else {
        if suffix.len() != 1 {
            return Err(ViewError::new(
                RefusalCode::NotFound,
                "MXL area collection cannot have a child suffix",
            ));
        }
        return Ok(NodeViewData::Collection(CollectionView::new(
            NodeView::new(address.to_string(), "Area", "Area", Map::new()),
            collection_items(LogicalReader::Mxl, address, NodeKind::Area, areas),
        )));
    };
    let area = select_named(areas, area_name).ok_or_else(|| {
        ViewError::new(
            RefusalCode::NotFound,
            format!("MXL area `{area_name}` was not found"),
        )
    })?;
    if suffix.len() == 1 {
        let mut node = node_from_value(LogicalReader::Mxl, address, NodeKind::Area, area);
        let mut branches = Vec::new();
        if let Some(params) = area.get("params").and_then(Value::as_array) {
            let parameter_count = params.len();
            branches.push(BranchRef::new(
                format!("{}.Parameter", address),
                parameter_count,
            ));
        }
        // Счёт непустых ячеек известен и без текста, поэтому ветвь честно
        // объявляет свою длину, а текст читается только по её адресу.
        if let Some(content_count) = area.get("contentCount").and_then(Value::as_u64) {
            branches.push(BranchRef::new(
                format!("{}.{}", address, NodeKind::Body.as_str()),
                content_count as usize,
            ));
        }
        if !branches.is_empty() {
            node = node.with_branches(branches);
        }
        return Ok(NodeViewData::Node(node));
    }
    if let [body] = &suffix[1..] {
        if body.kind() == NodeKind::Body {
            if body.name().is_some() {
                return Err(ViewError::new(
                    RefusalCode::NotFound,
                    "MXL area body is a collection and takes no name",
                ));
            }
            let content = area
                .get("content")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ViewError::new(
                        RefusalCode::ProviderUnavailable,
                        "MXL area body was projected without cell content",
                    )
                })?;
            return Ok(NodeViewData::Collection(CollectionView::new(
                NodeView::new(
                    address.to_string(),
                    NodeKind::Body.as_str(),
                    NodeKind::Body.as_str(),
                    Map::new(),
                ),
                content
                    .iter()
                    .enumerate()
                    .map(|(index, cell)| {
                        json!({
                            "index": index + 1,
                            "template": cell.get("template").and_then(Value::as_bool).unwrap_or(false),
                            "text": cell.get("text").and_then(Value::as_str).unwrap_or_default(),
                        })
                    })
                    .collect(),
            )));
        }
    }
    let [parameter] = &suffix[1..] else {
        return Err(ViewError::new(
            RefusalCode::NotFound,
            "MXL projection did not consume the complete suffix",
        ));
    };
    if parameter.kind() != NodeKind::Parameter {
        return Err(ViewError::new(
            RefusalCode::NotFound,
            "MXL area has only Parameter child nodes",
        ));
    }
    let params = area
        .get("params")
        .ok_or_else(|| ViewError::new(RefusalCode::NotFound, "MXL area has no parameters"))?;
    let Some(name) = parameter.name() else {
        return Ok(NodeViewData::Collection(CollectionView::new(
            NodeView::new(address.to_string(), "Parameter", "Parameter", Map::new()),
            params
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|name| {
                    // Параметр шаблона показывается как `Имя [tpl]`: это
                    // подпись, а не имя, и адрес из неё грамматика отвергает.
                    // Такой элемент выдаётся без `at`, как и другие
                    // неадресуемые элементы (#1467).
                    let at = member_address(address, name);
                    if QualifiedAddress::parse(&at).is_ok() {
                        json!({
                            "at": at,
                            "kind": "Parameter",
                            "title": name,
                        })
                    } else {
                        json!({
                            "kind": "Parameter",
                            "title": name,
                            "addressable": false,
                        })
                    }
                })
                .collect(),
        )));
    };
    if !params
        .as_array()
        .into_iter()
        .flatten()
        .any(|value| value.as_str() == Some(name))
    {
        return Err(ViewError::new(
            RefusalCode::NotFound,
            format!("MXL area parameter `{name}` was not found"),
        ));
    }
    Ok(NodeViewData::Node(NodeView::new(
        address.to_string(),
        "Parameter",
        name,
        Map::new(),
    )))
}

pub(super) fn localized_display_text(value: &str) -> Option<String> {
    let items = unica_metadata::parse_nstr(value).ok()?;
    items
        .iter()
        .find(|item| item.language == "ru" && !item.content.is_empty())
        .or_else(|| items.iter().find(|item| !item.content.is_empty()))
        .map(|item| item.content.clone())
}

fn project_configuration(
    address: &QualifiedAddress,
    payload: &Value,
    suffix: &[AddressSegment],
) -> Result<NodeViewData, ViewError> {
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for item in payload
        .get("registeredObjects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(kind) = item.get("kind").and_then(Value::as_str) {
            *counts.entry(kind.to_string()).or_default() += 1;
        }
    }
    project_configuration_with_counts(address, payload, suffix, counts)
}

pub(super) fn project_configuration_with_counts(
    address: &QualifiedAddress,
    payload: &Value,
    suffix: &[AddressSegment],
    counts: std::collections::BTreeMap<String, usize>,
) -> Result<NodeViewData, ViewError> {
    if !suffix.is_empty() {
        return Err(ViewError::new(
            RefusalCode::NotFound,
            "configuration projection does not accept an address suffix",
        ));
    }
    // The root carries what the retired `unica.cf.info` reported: the
    // identity of the export, the vendor facts, the support state, the
    // closed set of root properties and the home page layout.
    let mut props = selected_scalar_props(
        payload,
        &[
            "format",
            "name",
            "version",
            "vendor",
            "extensionPurpose",
            "totalObjects",
        ],
    );
    let mut limits = payload
        .get("propertyLimits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect::<Vec<_>>();
    for (_, key) in unica_metadata::descriptor_operations::CONFIGURATION_LOCALIZED_PROPERTIES {
        if let Some(value) = payload
            .get(*key)
            .or_else(|| payload.pointer(&format!("/properties/{key}")))
            .filter(|value| value.is_string())
        {
            place_prop(&mut props, &mut limits, address, key, value, false, key);
        }
    }
    // `interface` идёт рядом с `homePage` не по сходству имён: оба живут
    // отдельным документом рядом с `Configuration.xml` и оба описывают корень
    // целиком. Командного интерфейса как узла у конфигурации нет — внутри
    // корневого документа только порядок подсистем, листать там нечего.
    if let Some(Value::Object(interface)) = payload.get("interface") {
        let mut interface = interface.clone();
        // Ссылка `Subsystem.Планирование` дополняется до адреса: читателю
        // нужен адрес, по которому можно спуститься, а не строка платформы.
        if let Some(Value::Array(order)) = interface.get("subsystemOrder") {
            let qualified: Vec<Value> = order
                .iter()
                .filter_map(Value::as_str)
                .map(|reference| Value::String(format!("{}:{reference}", address.source_set())))
                .collect();
            interface.insert("subsystemOrder".to_string(), Value::Array(qualified));
        }
        props.insert("interface".to_string(), Value::Object(interface));
    }
    for key in ["panels", "panelLayout"] {
        if let Some(Value::Object(value)) = payload.get(key) {
            props.insert(key.to_string(), Value::Object(value.clone()));
        }
    }
    for key in ["support", "properties", "homePage"] {
        match payload.get(key) {
            Some(Value::Object(object)) => {
                // Typed, bounded structures of the root parser travel whole.
                let mut object = object.clone();
                if key == "properties" {
                    object.remove("referenceTargets");
                    object.remove("referenceLimits");
                    for (_, key) in
                        unica_metadata::descriptor_operations::CONFIGURATION_LOCALIZED_PROPERTIES
                    {
                        object.remove(*key);
                    }
                }
                props.insert(key.to_string(), Value::Object(object));
            }
            Some(Value::Null) => {
                props.insert(key.to_string(), Value::Null);
            }
            _ => {}
        }
    }
    for key in std::iter::once("defaultRoles").chain(
        unica_metadata::descriptor_operations::CONFIGURATION_REFERENCE_LISTS
            .iter()
            .map(|property| property.names()[1]),
    ) {
        if let Some(references) = props
            .get_mut("properties")
            .and_then(|properties| properties.get_mut(key))
            .and_then(Value::as_array_mut)
        {
            for item in references {
                if let Some(reference) = item.as_str() {
                    *item = Value::String(format!("{}:{reference}", address.source_set()));
                }
            }
        }
    }
    if let Some(forms) = props
        .get_mut("properties")
        .and_then(|properties| properties.get_mut("forms"))
        .and_then(Value::as_object_mut)
    {
        for form in forms.values_mut() {
            qualify_configuration_form(form, address.source_set(), false);
        }
    }
    if let Some(home_page) = props.get_mut("homePage") {
        for column in ["left", "right"] {
            if let Some(items) = home_page.get_mut(column).and_then(Value::as_array_mut) {
                for item in items {
                    if let Some(form) = item.get_mut("form") {
                        qualify_configuration_form(form, address.source_set(), true);
                    }
                }
            }
        }
    }
    // Вид, которого нет в линии платформы набора, пустой ветви не получает.
    let line = payload
        .get("format")
        .and_then(Value::as_str)
        .and_then(unica_source_contract::format_identity::export_format_line);
    let branches = root_branches(address, counts, line);
    Ok(NodeViewData::Node(
        NodeView::new(
            address.to_string(),
            NodeKind::Configuration.as_str(),
            payload
                .get("synonym")
                .and_then(Value::as_str)
                .and_then(localized_display_text)
                .or_else(|| {
                    payload
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "Configuration".to_string()),
            props,
        )
        .with_branches(branches)
        .with_limits(limits),
    ))
}

/// Идентификаторы, записанные платформой вместо имени формы, сохраняются для apply.
fn qualify_configuration_form(form: &mut Value, source_set: &str, allow_nested: bool) {
    let Some(reference) = form.as_str() else {
        return;
    };
    let Ok(metadata) = unica_address::source_target::MetadataAddress::parse_logical(reference)
    else {
        return;
    };
    let Ok(address) = QualifiedAddress::parse(&format!("{source_set}:{metadata}")) else {
        return;
    };
    let is_form = match address.segments() {
        [common] => common.kind() == NodeKind::CommonForm && common.name().is_some(),
        [owner, nested] => {
            allow_nested
                && owner.name().is_some()
                && nested.kind() == NodeKind::Form
                && nested.name().is_some()
        }
        _ => false,
    };
    if is_form {
        *form = Value::String(address.to_string());
    }
}

/// Состояние поддержки членов коллекции: значение `props.support` члена,
/// который не «не на поддержке», и причины, по которым состояние неизвестно.
#[derive(Debug, Default)]
pub(super) struct MemberSupport {
    pub(super) states: std::collections::BTreeMap<String, Value>,
    pub(super) limits: Vec<String>,
}

/// Ветви корня: каждый вид метаданных, который профиль платформы допускает
/// в корне, в порядке дерева Конфигуратора, в том числе пустой (`count: 0`),
/// чтобы «пусто» отличалось от «вид не поддержан» (#2153). Вид вне этого
/// порядка идёт следом; зарегистрированный вне профиля сохраняет ветвь.
/// Вид, который добавляет более поздняя линия, чем `line` набора, пустым
/// не выдаётся.
fn root_branches(
    address: &QualifiedAddress,
    mut counts: std::collections::BTreeMap<String, usize>,
    line: Option<unica_source_contract::format_identity::PlatformLine>,
) -> Vec<BranchRef> {
    let source_set = address.source_set();
    // Корень внешней обработки или отчёта — опись своих владельцев: видов
    // конфигурации там не бывает, и пустыми они не выдаются.
    let external = [NodeKind::ExternalDataProcessor, NodeKind::ExternalReport]
        .iter()
        .any(|kind| counts.contains_key(kind.as_str()));
    if external {
        return counts
            .into_iter()
            .map(|(kind, count)| BranchRef::new(format!("{source_set}:{kind}"), count))
            .collect();
    }
    let mut branches = Vec::new();
    let remaining = NodeKind::metadata_kinds()
        .iter()
        .filter(|kind| !NodeKind::configurator_tree_order().contains(kind));
    for kind in NodeKind::configurator_tree_order().iter().chain(remaining) {
        let kind = kind.as_str();
        let count = counts.remove(kind).unwrap_or(0);
        let at = format!("{source_set}:{kind}");
        let admitted = unica_source_contract::format_identity::metadata_kind_exists(line, kind)
            && QualifiedAddress::parse(&at).is_ok_and(|branch| {
                is_root_branch_kind(&branch)
                    && crate::infrastructure::logical_tree::route_logical_address(
                        &branch,
                        unica_bsl::profile::PlatformProfile::for_line_or_base(line),
                    )
                    .is_ok()
            });
        if count > 0 || admitted {
            branches.push(BranchRef::new(at, count));
        }
    }
    branches.extend(
        counts
            .into_iter()
            .map(|(kind, count)| BranchRef::new(format!("{source_set}:{kind}"), count)),
    );
    branches
}

/// Подчинённые объекты и корни внешних обработок в корне конфигурации не
/// живут: их ветвь пустой не выдаётся. Вложенные виды со своим местом во
/// владельце (таблица и куб внешнего источника) — тоже.
fn is_root_branch_kind(branch: &QualifiedAddress) -> bool {
    let Some(kind) = branch.segments().first().map(AddressSegment::kind) else {
        return true;
    };
    !matches!(
        kind,
        NodeKind::Form
            | NodeKind::Template
            | NodeKind::Command
            | NodeKind::ExternalDataProcessor
            | NodeKind::ExternalReport
    ) && kind.declaration().nested.is_none()
}

pub(super) fn project_registered_metadata_branch(
    address: &QualifiedAddress,
    payload: &Value,
    support: MemberSupport,
) -> Result<NodeViewData, ViewError> {
    validate_reader_payload(LogicalReader::Configuration, payload)?;
    let kind = address
        .segments()
        .last()
        .map(AddressSegment::kind)
        .ok_or_else(|| ViewError::new(RefusalCode::NotFound, "metadata branch kind is missing"))?;
    let names = payload
        .get("registeredObjects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.get("kind").and_then(Value::as_str) == Some(kind.as_str()))
        .filter_map(|item| item.get("name").and_then(Value::as_str));
    project_registered_metadata_branch_names_inner(address, kind, names, support)
}

pub(super) fn project_ordinary_interface(
    address: &QualifiedAddress,
    name: &str,
    synonym: Option<String>,
) -> NodeViewData {
    let key = "Synonym";
    let kind = NodeKind::OrdinaryInterface.as_str();
    let mut props = Map::new();
    props.insert("Name".to_owned(), json!(name));
    let mut limits = Vec::new();
    if let Some(synonym) = synonym {
        if synonym.len() <= prop_limit(key) {
            props.insert(key.to_owned(), json!(synonym));
        } else {
            limits.push(compact_limit(key, address, key));
        }
    }
    NodeViewData::Node(NodeView::new(address.to_string(), kind, name, props).with_limits(limits))
}

pub(super) fn project_registered_metadata_branch_names(
    address: &QualifiedAddress,
    names: &[String],
    support: MemberSupport,
) -> Result<NodeViewData, ViewError> {
    let kind = address
        .segments()
        .last()
        .map(AddressSegment::kind)
        .ok_or_else(|| ViewError::new(RefusalCode::NotFound, "metadata branch kind is missing"))?;
    project_registered_metadata_branch_names_inner(
        address,
        kind,
        names.iter().map(String::as_str),
        support,
    )
}

/// Член коллекции несёт `support` только в состоянии, отличном от «не на
/// поддержке»: замок в дереве виден без чтения каждого объекта (#2158, #2877).
/// Это состояние по правилу поставщика, без учёта политики проекта.
fn project_registered_metadata_branch_names_inner<'a>(
    address: &QualifiedAddress,
    kind: NodeKind,
    names: impl Iterator<Item = &'a str>,
    mut support: MemberSupport,
) -> Result<NodeViewData, ViewError> {
    let items = names
        .map(|name| {
            let mut item = serde_json::to_value(NodeView::new(
                member_address(address, name),
                kind.as_str(),
                name,
                Map::new(),
            ))
            .expect("NodeView always serializes");
            if let Some(state) = support.states.remove(name) {
                item["support"] = state;
            }
            item
        })
        .collect();
    Ok(NodeViewData::Collection(CollectionView::new(
        NodeView::new(
            address.to_string(),
            kind.as_str(),
            kind.as_str(),
            Map::new(),
        )
        .with_limits(support.limits),
        items,
    )))
}

fn validate_reader_payload(reader: LogicalReader, payload: &Value) -> Result<(), ViewError> {
    let object = payload.as_object().ok_or_else(|| {
        ViewError::new(
            RefusalCode::ProviderUnavailable,
            "typed reader returned a non-object root payload",
        )
    })?;
    let allowed: &[&str] = match reader {
        LogicalReader::Configuration => &[
            "propertyLimits",
            "format",
            "name",
            "synonym",
            "caption",
            "shortCaption",
            "version",
            "vendor",
            "extensionPurpose",
            "support",
            "properties",
            "childObjects",
            "registeredObjects",
            "totalObjects",
            "homePage",
            "interface",
            "panels",
            "panelLayout",
        ],
        LogicalReader::Metadata => metadata::PAYLOAD_KEYS,
        LogicalReader::Form => form::PAYLOAD_KEYS,
        LogicalReader::Role => &[
            "name",
            "synonym",
            "synonymError",
            "comment",
            "commentError",
            "support",
            "defaults",
            "allowed",
            "denied",
            "totals",
            "restrictedObjects",
            "templates",
        ],
        LogicalReader::Subsystem | LogicalReader::Interface => &[
            "propertyLimits",
            "name",
            "synonym",
            "comment",
            "includeHelpInContents",
            "explanation",
            "picture",
            "includeInCommandInterface",
            "useOneCommand",
            "support",
            "content",
            "subtreeContent",
            "missingContent",
            "groups",
            "children",
            "tree",
            "commandInterface",
            "libraryRoot",
        ],
        LogicalReader::Dcs => &[
            "support",
            "dataSources",
            "dataSets",
            "links",
            "calculatedFields",
            "totalFields",
            "parameters",
            "variants",
            "templates",
        ],
        LogicalReader::Mxl => &[
            "name",
            "support",
            "rows",
            "columns",
            "columnSets",
            "areas",
            "outside",
            "mergeCount",
            "drawingCount",
        ],
        LogicalReader::Xdto => &[
            "Synonym",
            "synonymError",
            "Comment",
            "commentError",
            "sourceSet",
            "metadataPath",
            "location",
            "targetNamespace",
            "imports",
            "counts",
            "globalProperties",
            "types",
            "typeDetail",
            "findings",
            "nextCursor",
        ],
        LogicalReader::Module => {
            return Err(ViewError::new(
                RefusalCode::ProviderUnavailable,
                "module projection bypassed its Task 13 adapter",
            ));
        }
    };
    const EXPLICITLY_DISCARDED_PROVIDER_KEYS: &[&str] = &[
        "sourceSet",
        "metadataPath",
        "location",
        "fileExists",
        "provider",
        "sourceState",
        "layout",
        "set",
        "nextCursor",
    ];
    if let Some(key) = object.keys().find(|key| {
        !allowed.contains(&key.as_str())
            && !EXPLICITLY_DISCARDED_PROVIDER_KEYS.contains(&key.as_str())
    }) {
        return Err(ViewError::new(
            RefusalCode::ProviderUnavailable,
            format!("typed {reader:?} reader returned unknown field `{key}`"),
        ));
    }
    Ok(())
}

pub(super) fn project_known_suffix(
    reader: LogicalReader,
    address: &QualifiedAddress,
    root: &Value,
    suffix: &[AddressSegment],
) -> Result<NodeViewData, ViewError> {
    let mut current = root;
    for (index, segment) in suffix.iter().enumerate() {
        let terminal = index + 1 == suffix.len();
        let selected = select_kind_value(reader, current, segment.kind()).ok_or_else(|| {
            ViewError::new(
                RefusalCode::NotFound,
                format!("typed reader has no {} projection", segment.kind().as_str()),
            )
        })?;
        if let Some(name) = segment.name() {
            current = select_named(selected, name).ok_or_else(|| {
                ViewError::new(
                    RefusalCode::NotFound,
                    format!(
                        "typed reader has no {} named {name}",
                        segment.kind().as_str()
                    ),
                )
            })?;
            if terminal {
                return Ok(NodeViewData::Node(known_reader_node(
                    reader,
                    address,
                    segment.kind(),
                    current,
                )));
            }
        } else if terminal {
            let items = collection_items(reader, address, segment.kind(), selected);
            let node = NodeView::new(
                address.to_string(),
                segment.kind().as_str(),
                segment.kind().as_str(),
                Map::new(),
            );
            return Ok(NodeViewData::Collection(CollectionView::new(node, items)));
        } else {
            current = selected;
        }
    }
    Err(ViewError::new(
        RefusalCode::NotFound,
        "typed reader did not resolve the complete logical address",
    ))
}

fn select_kind_value(reader: LogicalReader, value: &Value, kind: NodeKind) -> Option<&Value> {
    if kind == NodeKind::Interface {
        return value.get("commandInterface");
    }
    if kind == NodeKind::Type {
        if let Some(detail) = value.get("typeDetail").filter(|value| !value.is_null()) {
            return Some(detail);
        }
    }
    first_field(value, reader_branch_fields(reader, kind))
}

fn reader_branch_fields(reader: LogicalReader, kind: NodeKind) -> &'static [&'static str] {
    match (reader, kind) {
        (LogicalReader::Form, _) => form::branch_fields(kind),
        (LogicalReader::Dcs, NodeKind::DataSet) => &["dataSets", "items"],
        (LogicalReader::Dcs, NodeKind::Field) => &["fields"],
        (LogicalReader::Dcs, NodeKind::Query) => &["query"],
        (LogicalReader::Dcs, NodeKind::DataSource) => &["dataSources"],
        (LogicalReader::Dcs, NodeKind::CalculatedField) => &["calculatedFields"],
        (LogicalReader::Dcs, NodeKind::Total) => &["totalFields"],
        (LogicalReader::Dcs, NodeKind::Parameter) => &["parameters"],
        (LogicalReader::Dcs, NodeKind::Setting) => &["variants"],
        (LogicalReader::Mxl, NodeKind::Area) => &["areas"],
        _ => branch_field_names(kind),
    }
}

fn project_subsystem(
    address: &QualifiedAddress,
    payload: &Value,
    suffix: &[AddressSegment],
) -> Result<NodeViewData, ViewError> {
    let (content, content_limits) = subsystem_content(address, payload);
    let children = subsystem_children(address, payload, suffix);
    if suffix.is_empty() {
        let mut limits = content_limits;
        limits.extend(
            payload
                .get("propertyLimits")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string),
        );
        let mut branches = Vec::new();
        if payload
            .get("subtreeContent")
            .or_else(|| payload.get("content"))
            .is_some_and(Value::is_array)
        {
            branches.push(BranchRef::new(
                format!("{address}.{}", NodeKind::Relation.as_str()),
                content.len(),
            ));
        }
        if !children.is_empty()
            || payload
                .get("children")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
        {
            branches.push(BranchRef::new(
                format!("{address}.{}", NodeKind::Subsystem.as_str()),
                children.len(),
            ));
        }
        if payload
            .get("commandInterface")
            .is_some_and(|value| !value.is_null())
        {
            branches.push(BranchRef::new(
                format!("{address}.{}", NodeKind::Interface.as_str()),
                1,
            ));
        }
        return Ok(NodeViewData::Node(
            node_from_value(
                LogicalReader::Subsystem,
                address,
                NodeKind::Subsystem,
                payload,
            )
            .with_branches(branches)
            .with_additional_limits(limits),
        ));
    }
    let first = &suffix[0];
    match first.kind() {
        // Состав — ссылки на чужие объекты, а не потомки подсистемы:
        // они живут в общей ветви ссылок, и цель читается по своему адресу.
        NodeKind::Relation => {
            if suffix.len() > 1 || first.name().is_some() {
                return Err(ViewError::new(
                    RefusalCode::NotFound,
                    "the relation branch lists targets; read the target at its own address",
                ));
            }
            Ok(NodeViewData::Collection(CollectionView::new(
                NodeView::new(
                    address.to_string(),
                    NodeKind::Relation.as_str(),
                    "Relations",
                    Map::new(),
                )
                .with_limits(content_limits),
                content,
            )))
        }
        NodeKind::Subsystem if suffix.len() == 1 && first.name().is_none() => {
            Ok(NodeViewData::Collection(CollectionView::new(
                NodeView::new(address.to_string(), "Subsystem", "Subsystems", Map::new()),
                children
                    .iter()
                    .filter_map(|(child, name)| {
                        serde_json::to_value(NodeView::new(
                            child.to_string(),
                            NodeKind::Subsystem.as_str(),
                            name,
                            Map::new(),
                        ))
                        .ok()
                    })
                    .collect(),
            )))
        }
        kind => Err(ViewError::new(
            RefusalCode::NotFound,
            format!("subsystem has no {} branch", kind.as_str()),
        )),
    }
}

/// Разводит состав подсистемы на адресуемые ссылки и повисшие.
///
/// `Catalog.Товары` читается как адрес в том же наборе исходников. Ссылка
/// по идентификатору или строка, которой грамматика адресов не знает, адреса
/// не имеет; её называет слот `limits`, а чтение подсистемы продолжается.
fn subsystem_content(address: &QualifiedAddress, payload: &Value) -> (Vec<Value>, Vec<String>) {
    let mut content = Vec::new();
    let mut dangling = Vec::new();
    let mut add = |reference: &str, kind: Option<&str>, sources: Option<&Value>| {
        if let Some(kind) = kind {
            let at = format!("{}:{reference}", address.source_set());
            let mut row = json!({"relation": "content", "at": at, "kind": kind});
            if let Some(sources) = sources {
                row["subsystems"] = sources.clone();
            }
            content.push(row);
        } else {
            dangling.push(match sources {
                Some(Value::Array(sources)) => format!(
                    "{reference} ({})",
                    sources
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                _ => reference.to_string(),
            });
        }
    };
    if let Some(subtree) = payload.get("subtreeContent") {
        for entry in subtree.as_array().into_iter().flatten() {
            if let Some(reference) = entry["reference"].as_str() {
                add(reference, entry["kind"].as_str(), entry.get("subsystems"));
            }
        }
    } else {
        for reference in payload
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            match unica_metadata::subsystem_topology::content_target(
                address.source_set(),
                reference,
            ) {
                Some((path, kind)) => add(&path, Some(kind), None),
                None => add(reference, None, None),
            }
        }
    }
    let mut limits = content_limits(&dangling);
    for source in payload
        .get("missingContent")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        limits.push(format!(
            "В {source} отсутствует Content. Полнота состава неизвестна."
        ));
    }
    (content, limits)
}

/// Дочерние подсистемы с адресами. Счёт ветви и страница строятся из одного
/// списка, поэтому имя, которому не собрать адрес, не попадает ни туда, ни туда.
fn subsystem_children(
    address: &QualifiedAddress,
    payload: &Value,
    suffix: &[AddressSegment],
) -> Vec<(QualifiedAddress, String)> {
    // Узел подсистемы или её ветвь `Subsystem`: адрес ветви — префикс детей.
    let branch = if suffix.is_empty() {
        format!("{address}.{}", NodeKind::Subsystem.as_str())
    } else {
        address.to_string()
    };
    payload
        .get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|name| {
            let child = QualifiedAddress::parse(&member_address(&branch, name)).ok()?;
            Some((child, name.to_string()))
        })
        .collect()
}

fn content_limits(dangling: &[String]) -> Vec<String> {
    if dangling.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "{} элементов состава не имеют логического адреса: {}",
        dangling.len(),
        dangling.join(", ")
    )]
}

fn project_subsystem_interface(
    address: &QualifiedAddress,
    payload: &Value,
    suffix: &[AddressSegment],
) -> Result<NodeViewData, ViewError> {
    if !matches!(suffix.first(), Some(segment) if segment.kind() == NodeKind::Interface) {
        return Err(ViewError::new(
            RefusalCode::NotFound,
            "subsystem interface projection is missing",
        ));
    }
    let interface = payload
        .get("commandInterface")
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            ViewError::new(
                RefusalCode::NotFound,
                "subsystem has no command interface document",
            )
        })?;
    let commands = interface_commands(interface);
    // Имя команды в CommandInterface.xml — это ссылка на команду, живущую в
    // другом месте: `CommonCommand.Печать` или `Catalog.Валюты.Command.Создать`.
    // Приписывать её к адресу интерфейса нельзя — получается адрес, которого
    // грамматика не знает. Команда адресуется по своему настоящему месту.
    let (addressable, dangling) = split_interface_commands(address, &commands);
    if suffix.len() > 2 {
        return Err(ViewError::new(
            RefusalCode::NotFound,
            "subsystem interface projection did not consume the complete suffix",
        ));
    }
    // Порядок — это последовательность, а не скаляр, поэтому он живёт
    // ветвями, а не свойствами: `props` держат только ограниченные скаляры.
    let groups = interface_listed(interface, "groupsOrder");
    let subsystems = interface_listed(interface, "subsystemOrder");
    if suffix.len() == 1 {
        let mut branches = Vec::new();
        if !addressable.is_empty()
            || ["visibility", "placement"].iter().all(|key| {
                interface
                    .get(*key)
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
            })
        {
            branches.push(BranchRef::new(
                format!("{}.Command", address),
                addressable.len(),
            ));
        }
        if !groups.is_empty()
            || interface
                .get("groupsOrder")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
        {
            branches.push(BranchRef::new(format!("{}.Group", address), groups.len()));
        }
        if !subsystems.is_empty()
            || interface
                .get("subsystemOrder")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
        {
            branches.push(BranchRef::new(
                format!("{}.Subsystem", address),
                subsystems.len(),
            ));
        }
        return Ok(NodeViewData::Node(
            NodeView::new(
                address.to_string(),
                "Interface",
                "Command interface",
                Map::new(),
            )
            .with_branches(branches)
            .with_limits(dangling_limits(&dangling)),
        ));
    }
    let command = &suffix[1];
    if command.kind() == NodeKind::Group {
        return project_interface_groups(address, interface, &groups, command.name());
    }
    if command.kind() == NodeKind::Subsystem {
        if command.name().is_some() {
            return Err(ViewError::new(
                RefusalCode::NotFound,
                "the interface lists child subsystems in order; read the subsystem at its own address",
            ));
        }
        return Ok(NodeViewData::Collection(CollectionView::new(
            NodeView::new(address.to_string(), "Subsystem", "Subsystems", Map::new()),
            subsystems
                .iter()
                .enumerate()
                .map(|(index, reference)| {
                    json!({
                        "order": index + 1,
                        // Ссылка платформы дополняется до адреса: читателю
                        // нужен адрес, по которому можно спуститься.
                        "at": format!("{}:{reference}", address.source_set()),
                    })
                })
                .collect(),
        )));
    }
    match (command.kind(), command.name()) {
        (NodeKind::Command, None) => Ok(NodeViewData::Collection(CollectionView::new(
            NodeView::new(address.to_string(), "Command", "Commands", Map::new())
                .with_limits(dangling_limits(&dangling)),
            addressable
                .iter()
                .filter_map(|(at, item)| {
                    let name = item.get("name")?.as_str()?;
                    serde_json::to_value(
                        NodeView::new(
                            at.to_string(),
                            at.segments().last()?.kind().as_str(),
                            name,
                            reader_node_props(LogicalReader::Interface, NodeKind::Command, item),
                        )
                        .with_limits(Vec::new()),
                    )
                    .ok()
                })
                .collect(),
        ))),
        (NodeKind::Command, Some(name)) => commands
            .iter()
            .find(|item| item.get("name").and_then(Value::as_str) == Some(name))
            .map(|item| {
                NodeViewData::Node(NodeView::new(
                    address.to_string(),
                    "Command",
                    name,
                    reader_node_props(LogicalReader::Interface, NodeKind::Command, item),
                ))
            })
            .ok_or_else(|| {
                ViewError::new(
                    RefusalCode::NotFound,
                    format!("interface command `{name}` was not found"),
                )
            }),
        _ => Err(ViewError::new(
            RefusalCode::NotFound,
            "interface projection was not found",
        )),
    }
}

/// Limits describe the source representation, independently of whether the
/// logical address profile supports that representation.
#[derive(Default)]
struct InterfaceCommandLimits {
    identifiers: Vec<String>,
    unsupported_named: Vec<String>,
    malformed: Vec<String>,
}

pub(super) fn named_interface_command(reference: &str) -> bool {
    use unica_address::source_target::MetadataAddress;
    use unica_xml_format::names::xml_ncname_is_valid;
    let parts = reference.split('.').collect::<Vec<_>>();
    let owner = match parts.as_slice() {
        ["CommonCommand", name] if xml_ncname_is_valid(name) => reference.to_string(),
        [kind, name, "Command" | "StandardCommand", command]
            if xml_ncname_is_valid(name) && xml_ncname_is_valid(command) =>
        {
            format!("{kind}.{name}")
        }
        _ => return false,
    };
    MetadataAddress::parse_logical(&owner).is_ok()
}

fn split_interface_commands(
    address: &QualifiedAddress,
    commands: &[Value],
) -> (Vec<(QualifiedAddress, Value)>, InterfaceCommandLimits) {
    let source_set = address.source_set();
    let mut addressable = Vec::new();
    let mut limits = InterfaceCommandLimits::default();
    for item in commands {
        let Some(reference) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        if reference
            .strip_prefix("0:")
            .is_some_and(unica_xml_format::names::is_valid_uuid)
        {
            limits.identifiers.push(reference.to_string());
        } else if !named_interface_command(reference) {
            limits.malformed.push(reference.to_string());
        } else {
            match QualifiedAddress::parse(&format!("{source_set}:{reference}")) {
                Ok(at) => addressable.push((at, item.clone())),
                Err(_) => limits.unsupported_named.push(reference.to_string()),
            }
        }
    }
    (addressable, limits)
}

fn dangling_limits(limits: &InterfaceCommandLimits) -> Vec<String> {
    [
        (&limits.identifiers, "Команды, заданные ссылкой по идентификатору, логического адреса не имеют"),
        (&limits.unsupported_named, "Чтение именованных ссылок на команды не поддерживается профилем логических адресов"),
        (&limits.malformed, "Обнаружено повреждённое или нераспознанное представление ссылок на команды; проверьте исходное описание интерфейса"),
    ]
    .into_iter()
    .filter(|(references, _)| !references.is_empty())
    .map(|(references, reason)| format!("{reason} ({}): {}", references.len(), references.join(", ")))
    .collect()
}

fn interface_listed(interface: &Value, key: &str) -> Vec<String> {
    interface
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// Группы панели в объявленном порядке, а внутри группы — её команды в том
/// порядке, который задаёт `CommandsOrder`. Группа без единой команды законна
/// и остаётся видимой: порядок объявляется отдельно от наполнения.
fn project_interface_groups(
    address: &QualifiedAddress,
    interface: &Value,
    groups: &[String],
    requested: Option<&str>,
) -> Result<NodeViewData, ViewError> {
    let commands_of = |group: &str| -> Vec<String> {
        interface
            .get("order")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|entry| entry.get("name").and_then(Value::as_str) == Some(group))
            .and_then(|entry| entry.get("items"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    };
    let Some(name) = requested else {
        return Ok(NodeViewData::Collection(CollectionView::new(
            NodeView::new(address.to_string(), "Group", "Groups", Map::new()),
            groups
                .iter()
                .enumerate()
                .map(|(index, group)| {
                    json!({
                        "at": member_address(address, group),
                        "kind": "Group",
                        "title": group,
                        "order": index + 1,
                        "commands": commands_of(group).len(),
                    })
                })
                .collect(),
        )));
    };
    if !groups.iter().any(|group| group == name) {
        return Err(ViewError::new(
            RefusalCode::NotFound,
            format!("the command interface declares no group `{name}`"),
        ));
    }
    Ok(NodeViewData::Collection(CollectionView::new(
        NodeView::new(address.to_string(), "Group", name, Map::new()),
        commands_of(name)
            .into_iter()
            .enumerate()
            .map(|(index, command)| json!({"order": index + 1, "command": command}))
            .collect(),
    )))
}

fn interface_commands(interface: &Value) -> Vec<Value> {
    let mut commands = std::collections::BTreeMap::<String, Map<String, Value>>::new();
    for item in interface
        .get("visibility")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(name) = item.get("command").and_then(Value::as_str) {
            let entry = commands.entry(name.to_string()).or_default();
            entry.insert("name".to_string(), json!(name));
            entry.insert(
                "visible".to_string(),
                item.get("visible").cloned().unwrap_or(Value::Null),
            );
            // Закрытый признак вместо умолчания: ноль говорит «переопределений
            // нет», а не «не смотрели». Без него `visible` читался бы как вся
            // правда о видимости команды.
            entry.insert(
                "roleOverrides".to_string(),
                item.get("roleOverrides").cloned().unwrap_or(json!(0)),
            );
        }
    }
    for item in interface
        .get("placement")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(name) = item.get("command").and_then(Value::as_str) {
            let entry = commands.entry(name.to_string()).or_default();
            entry.insert("name".to_string(), json!(name));
            for key in ["group", "placement"] {
                entry.insert(
                    key.to_string(),
                    item.get(key).cloned().unwrap_or(Value::Null),
                );
            }
        }
    }
    commands.into_values().map(Value::Object).collect()
}

fn project_xdto(
    address: &QualifiedAddress,
    payload: &Value,
    suffix: &[AddressSegment],
) -> Result<NodeViewData, ViewError> {
    if suffix.is_empty() {
        let mut props = structured_properties::direct_props(
            LogicalReader::Xdto,
            NodeKind::XdtoPackage,
            payload,
        );
        let mut limits = Vec::new();
        if let Some(synonym) = payload.get("Synonym") {
            place_prop(
                &mut props,
                &mut limits,
                address,
                "Synonym",
                synonym,
                false,
                "metadata synonym",
            );
        }
        if let Some(message) = payload.get("synonymError").and_then(Value::as_str) {
            limits.push(format!("Synonym: {message}"));
        }
        if let Some(comment) = payload.get("Comment") {
            place_prop(
                &mut props,
                &mut limits,
                address,
                "Comment",
                comment,
                false,
                "metadata comment",
            );
        }
        if let Some(message) = payload.get("commentError").and_then(Value::as_str) {
            limits.push(format!("Comment: {message}"));
        }
        if let Some(counts) = payload.get("counts") {
            props.extend(selected_scalar_props(
                counts,
                &["total", "valueTypes", "objectTypes", "globalProperties"],
            ));
        }
        let type_count = payload
            .get("types")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let property_count = payload
            .get("globalProperties")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let mut branches = Vec::new();
        if payload
            .get("targetNamespace")
            .and_then(Value::as_str)
            .is_some()
        {
            branches.push(BranchRef::new(format!("{}.Namespace", address), 1));
        }
        if payload.get("types").is_some_and(Value::is_array) {
            branches.push(BranchRef::new(format!("{}.Type", address), type_count));
        }
        if payload.get("globalProperties").is_some_and(Value::is_array) {
            branches.push(BranchRef::new(
                format!("{}.Property", address),
                property_count,
            ));
        }
        return Ok(NodeViewData::Node(
            NodeView::new(
                address.to_string(),
                "XDTOPackage",
                address
                    .segments()
                    .first()
                    .and_then(AddressSegment::name)
                    .unwrap_or("XDTO"),
                props,
            )
            .with_branches(branches)
            .with_limits(limits),
        ));
    }
    let segment = &suffix[0];
    if segment.kind() == NodeKind::Namespace && segment.name().is_none() {
        let namespace = payload
            .get("targetNamespace")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ViewError::new(RefusalCode::NotFound, "XDTO target namespace is absent")
            })?;
        return Ok(NodeViewData::Node(NodeView::new(
            address.to_string(),
            "Namespace",
            namespace,
            Map::from_iter([("namespace".to_string(), json!(namespace))]),
        )));
    }
    let selected = match segment.kind() {
        NodeKind::Type => payload
            .get("typeDetail")
            .filter(|value| !value.is_null())
            .or_else(|| payload.get("types")),
        NodeKind::Property => payload.get("globalProperties"),
        _ => None,
    }
    .ok_or_else(|| ViewError::new(RefusalCode::NotFound, "XDTO projection was not found"))?;
    if segment.name().is_none() {
        return Ok(NodeViewData::Collection(CollectionView::new(
            NodeView::new(
                address.to_string(),
                segment.kind().as_str(),
                segment.kind().as_str(),
                Map::new(),
            ),
            collection_items(LogicalReader::Xdto, address, segment.kind(), selected),
        )));
    }
    let name = segment.name().unwrap();
    let item = select_named(selected, name).ok_or_else(|| {
        ViewError::new(
            RefusalCode::NotFound,
            format!("XDTO node `{name}` was not found"),
        )
    })?;
    if suffix.len() == 1 {
        if segment.kind() == NodeKind::Property {
            return Ok(NodeViewData::Node(
                xdto_property_node(address, name, item)
                    .with_branches(xdto_property_branch(address, item)?),
            ));
        }
        let mut props = reader_node_props(LogicalReader::Xdto, segment.kind(), item);
        let mut limits = Vec::new();
        for key in ["base", "baseAt", "facets"] {
            if let Some(value) = item.get(key) {
                if let Some(value) = bounded_prop(key, value) {
                    props.insert(key.to_string(), value);
                } else {
                    limits.push(compact_limit(&format!("XDTO {key}"), address, key));
                }
            }
        }
        let branches = xdto_property_branch(address, item)?;
        return Ok(NodeViewData::Node(
            NodeView::new(address.to_string(), segment.kind().as_str(), name, props)
                .with_branches(branches)
                .with_limits(limits),
        ));
    }
    // Свойство любой вложенности: `Type.T.Property.A.Property.B` спускается
    // через вложенный анонимный тип (`typeDef`) каждого свойства цепочки.
    let mut current = item;
    for (index, property) in suffix[1..].iter().enumerate() {
        if property.kind() != NodeKind::Property {
            return Err(ViewError::new(
                RefusalCode::NotFound,
                "XDTO type has only Property child nodes",
            ));
        }
        let properties = xdto_nested_properties(current)?.ok_or_else(|| {
            ViewError::new(RefusalCode::NotFound, "XDTO node has no nested properties")
        })?;
        let last = index + 2 == suffix.len();
        let Some(property_name) = property.name() else {
            if !last {
                return Err(ViewError::new(
                    RefusalCode::NotFound,
                    "XDTO property collection cannot have children",
                ));
            }
            return Ok(NodeViewData::Collection(CollectionView::new(
                NodeView::new(address.to_string(), "Property", "Properties", Map::new()),
                collection_items(LogicalReader::Xdto, address, NodeKind::Property, properties),
            )));
        };
        current = select_named(properties, property_name).ok_or_else(|| {
            ViewError::new(
                RefusalCode::NotFound,
                format!("XDTO property `{property_name}` was not found"),
            )
        })?;
        if last {
            return Ok(NodeViewData::Node(
                xdto_property_node(address, property_name, current)
                    .with_branches(xdto_property_branch(address, current)?),
            ));
        }
    }
    Err(ViewError::new(
        RefusalCode::NotFound,
        "XDTO property projection did not consume the complete suffix",
    ))
}

/// Свойства узла XDTO: у типа — свои, у свойства — его вложенного
/// анонимного типа. `None` — вложенных свойств нет. Два вложенных
/// определения у одного свойства — конфликт источника, который не
/// разрешается выбором одного из них.
fn xdto_nested_properties(node: &Value) -> Result<Option<&Value>, ViewError> {
    if let Some(properties) = node.get("properties").filter(|value| !value.is_null()) {
        return Ok(Some(properties));
    }
    match node
        .get("typeDefs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    {
        None | Some([]) => Ok(None),
        Some([definition]) => Ok(definition
            .get("properties")
            .filter(|value| !value.is_null())),
        Some(_) => Err(ViewError::detailed(
            RefusalDetail::SourceUnreadable,
            "XDTO property has more than one nested type definition",
        )),
    }
}

/// rule: CTR.SOURCE.EMPTY-BRANCHES
#[test]
fn empty_xdto_properties_belong_only_to_object_types() {
    for (kind, discriminator, expected) in [
        ("objectType", "ObjectType", 1),
        ("valueType", "ValueType", 0),
    ] {
        for (suffix, node) in [
            ("Type.T", json!({"kind":kind,"properties":[]})),
            (
                "Type.T.Property.P",
                json!({"typeDefs":[{"discriminator":discriminator,"properties":[]}]}),
            ),
        ] {
            let address =
                QualifiedAddress::parse(&format!("main:XDTOPackage.Schema.{suffix}")).unwrap();
            assert_eq!(
                xdto_property_branch(&address, &node).unwrap().len(),
                expected,
                "{node}"
            );
        }
    }
}

fn xdto_property_branch(
    address: &QualifiedAddress,
    node: &Value,
) -> Result<Vec<BranchRef>, ViewError> {
    Ok(xdto_nested_properties(node)?
        .and_then(Value::as_array)
        .filter(|items| {
            !items.is_empty() || node["kind"] == "objectType" ||
               matches!(node.get("typeDefs").and_then(Value::as_array).map(Vec::as_slice), Some([definition]) if definition["discriminator"] == "ObjectType")
        })
        .map(|items| vec![BranchRef::new(format!("{address}.Property"), items.len())])
        .unwrap_or_default())
}

fn xdto_property_node(address: &QualifiedAddress, name: &str, property: &Value) -> NodeView {
    let mut props = reader_node_props(LogicalReader::Xdto, NodeKind::Property, property);
    let mut limits: Vec<String> = [("type", "type"), ("reference", "ref"), ("bounds", "bounds")]
        .into_iter()
        .filter(|(input, output)| property.get(*input).is_some() && !props.contains_key(*output))
        .map(|(_, key)| compact_limit(&format!("XDTO property {key}"), address, key))
        .collect();
    if let Some(bounds) = property.get("bounds") {
        for (explicit, key) in [
            ("lowerExplicit", "lowerBound"),
            ("upperExplicit", "upperBound"),
        ] {
            if bounds[explicit] == true && !props.contains_key(key) {
                limits.push(compact_limit(&format!("XDTO property {key}"), address, key));
            }
        }
    }
    if let Some([definition]) = property
        .get("typeDefs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    {
        match definition.get("discriminator").and_then(Value::as_str) {
            Some("ObjectType") => {
                props.insert("anonymousType".to_string(), json!("ObjectType"));
            }
            Some("ValueType") => {
                props.insert("anonymousType".to_string(), json!("ValueType"));
                for key in ["base", "facets"] {
                    if let Some(value) = definition.get(key) {
                        if let Some(value) = bounded_prop(key, value) {
                            props.insert(key.to_string(), value);
                        } else {
                            limits.push(compact_limit(
                                &format!("XDTO anonymous {key}"),
                                address,
                                key,
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    NodeView::new(address.to_string(), "Property", name, props).with_limits(limits)
}

/// Свойства объекта метаданных — это `props` его узла.
///
/// Читатель отдаёт их списком пар `{key, value}`, где ключ взят из закрытого
/// словаря `META_INFO_PROPERTY_NAMES`, а профиль вида уже решил, что из него
/// наблюдаемо. Развернуть список — значит снять обёртку, а не открыть дверь
/// произвольным ключам.
/// Значение, годное в `props`: скаляр как есть, составное — вложенным JSON
/// без упаковки в строку (#2031). Граница размера общая —
/// `MAX_COMPACT_PROP_BYTES` по сериализованному значению; больше —
/// значения нет, и вызывающий называет предел через [`place_prop`].
///
/// Значение типизированного поля (`type`, `fillValue`, XDTO) идёт как есть:
/// его форму принимает и `apply`. Обёртку наблюдения снимает только
/// [`bounded_observed_prop`].
fn bounded_prop(key: &str, value: &Value) -> Option<Value> {
    match value {
        Value::Object(_) | Value::Array(_) => {
            let rendered = serde_json::to_string(value).ok()?;
            (rendered.len() <= prop_limit(key)).then(|| value.clone())
        }
        scalar => safe_prop(key, scalar).then(|| scalar.clone()),
    }
}

/// Наблюдённое свойство описания без обёртки `{"kind": …}` (#2031): текст,
/// флаг и число приходят простым значением, пустое значение не публикуется.
#[cfg(test)]
fn bounded_observed_prop(key: &str, value: &Value) -> Option<Value> {
    bounded_prop(key, &observed_value(value)?)
}

/// Кладёт значение в `props`. Если значение есть, но не прошло предел,
/// ответ называет предел в `limits`, а не теряет свойство молча.
pub(super) fn place_prop(
    props: &mut Map<String, Value>,
    limits: &mut Vec<String>,
    owner: &QualifiedAddress,
    key: &str,
    value: &Value,
    observed: bool,
    subject: &str,
) {
    let placed = if observed {
        let Some(value) = observed_value(value) else {
            if !observed_absent(value) {
                limits.push(format!("{subject} has an invalid observed value"));
            }
            return;
        };
        bounded_prop(key, &value)
    } else {
        bounded_prop(key, value)
    };
    match placed {
        Some(value) => {
            props.insert(key.to_string(), value);
        }
        None => limits.push(compact_limit(subject, owner, key)),
    }
}

/// Пределы свойств профиля, которые `project` отбросил только из-за размера.
///
/// Профиль узла здесь не повторяется: поле больше предела заменяется
/// коротким значением того же типа, и если проекция тогда его публикует,
/// это свойство профиля, потерянное по размеру. Составное значение, которое
/// профиль не публикует вовсе, предела не даёт.
fn dropped_by_size(
    value: &Value,
    props: &Map<String, Value>,
    owner: &QualifiedAddress,
    project: impl Fn(&Value) -> Map<String, Value>,
) -> Vec<String> {
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    let mut limits = Vec::new();
    for (key, field) in object {
        if props.contains_key(key) {
            continue;
        }
        // Та же мера, что у `safe_prop` и `bounded_prop`.
        let (oversize, stand_in) = match field {
            Value::String(text) => (text.len() > prop_limit(key), json!("")),
            Value::Array(_) | Value::Object(_) => (
                serde_json::to_string(field).is_ok_and(|rendered| rendered.len() > prop_limit(key)),
                if field.is_array() {
                    json!([])
                } else {
                    json!({})
                },
            ),
            _ => continue,
        };
        if !oversize {
            continue;
        }
        let mut probe = object.clone();
        probe.insert(key.clone(), stand_in);
        // Проекция может публиковать поле под именем свойства платформы:
        // предел называет то имя, под которым свойство появилось бы.
        for (name, _) in project(&Value::Object(probe)) {
            if !props.contains_key(&name) {
                limits.push(compact_limit(&name, owner, &name));
            }
        }
    }
    limits
}

/// Предел свойства и адрес, по которому `view` отдаёт его целиком (#2088).
/// The declaration of a form, shown in its root as `declaration` (#2159).
/// Each property is placed like a property of the `Metadata` node itself:
/// observed values lose their wrapper and an oversized one is named by its
/// whole address in that node, where it is also changed. The declaration as
/// a whole obeys the same bound and is read whole at `<form>.Props.declaration`.
pub(crate) fn form_declaration_prop(
    form: &QualifiedAddress,
    metadata: &QualifiedAddress,
    properties: &Map<String, Value>,
) -> (Option<Value>, Vec<String>) {
    const KEY: &str = "declaration";
    let whole = prop_limit(KEY) == usize::MAX;
    let mut declaration = Map::new();
    let mut limits = Vec::new();
    for (key, value) in properties {
        if matches!(key.as_str(), "uuid" | "Name") {
            continue;
        }
        if whole {
            if let Some(value) = observed_value(value) {
                declaration.insert(key.clone(), value);
            }
            continue;
        }
        place_prop(
            &mut declaration,
            &mut limits,
            metadata,
            key,
            value,
            true,
            &format!("declaration property {key}"),
        );
    }
    let declaration = Value::Object(declaration);
    match bounded_prop(KEY, &declaration) {
        Some(value) => (Some(value), limits),
        None => {
            limits.push(compact_limit("declaration", form, KEY));
            (None, limits)
        }
    }
}

fn compact_limit(subject: &str, owner: &QualifiedAddress, key: &str) -> String {
    format!(
        "{subject} exceeds the compact property limit of {MAX_COMPACT_PROP_BYTES} bytes; read it whole at {owner}.Props.{key}"
    )
}

thread_local! {
    /// Свойство, которое читается по адресу `<узел>.Props.<имя>`: только оно
    /// проецируется без предела размера. Предел сжимает обзор узла, а не само
    /// свойство; остальные свойства узла остаются в пределе.
    static WHOLE_PROP: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Проецирует узел на время `read`, снимая предел размера со свойства `key`.
pub fn with_whole_prop<T>(key: &str, read: impl FnOnce() -> T) -> T {
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            WHOLE_PROP.with(|whole| *whole.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(WHOLE_PROP.with(|whole| whole.replace(Some(key.to_string()))));
    read()
}

fn prop_limit(key: &str) -> usize {
    if WHOLE_PROP.with(|whole| whole.borrow().as_deref() == Some(key)) {
        usize::MAX
    } else {
        MAX_COMPACT_PROP_BYTES
    }
}

/// Значения нет: `nil`, `empty` и многоязычная строка без переводов.
fn observed_absent(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    match object.get("kind").and_then(Value::as_str) {
        Some("nil" | "empty") => object.len() == 1,
        Some("localizedString") => {
            object.len() == 2
                && object
                    .get("values")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
        }
        _ => false,
    }
}

/// Значение наблюдения без обёртки `{"kind": …}`. `None` — значения нет
/// ([`observed_absent`]) или его нельзя опубликовать: многоязычная строка
/// публикуется строкой НСтр в порядке источника, а переводы, которых НСтр
/// не выражает, ответ называет в `limits`. Прочие составные значения не
/// меняются.
fn observed_value(value: &Value) -> Option<Value> {
    let Some(object) = value.as_object() else {
        return Some(value.clone());
    };
    let only = |field: &str| object.len() == 2 && object.contains_key(field);
    match object.get("kind").and_then(Value::as_str) {
        Some("nil" | "empty") if object.len() == 1 => None,
        Some("text" | "boolean" | "unsignedInteger") if only("value") => {
            object.get("value").cloned()
        }
        // A multilingual value is one NStr string with every language
        // (INV.SOURCE.LOCALIZED-STRING-NSTR); without translations it is absent.
        Some("localizedString") if only("values") => {
            let items = object
                .get("values")
                .and_then(Value::as_array)?
                .iter()
                .map(|item| {
                    Some(unica_metadata::LocalizedItem {
                        language: item.get("language")?.as_str()?.to_string(),
                        content: item.get("content")?.as_str()?.to_string(),
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            if items.is_empty() {
                return None;
            }
            unica_metadata::format_nstr(&items).map(Value::String)
        }
        _ => Some(value.clone()),
    }
}

/// Свойства подсистемы под именами платформы — теми же, что принимает
/// `props.set`; слева имя в сведениях читателя.
const SUBSYSTEM_PLATFORM_PROPS: &[(&str, &str)] = &[
    ("synonym", "Synonym"),
    ("comment", "Comment"),
    ("includeHelpInContents", "IncludeHelpInContents"),
    ("explanation", "Explanation"),
    ("picture", "Picture"),
    ("includeInCommandInterface", "IncludeInCommandInterface"),
    ("useOneCommand", "UseOneCommand"),
];

fn subsystem_support_props(value: &Value, props: &mut Map<String, Value>) {
    if let Some(root) = value.get("libraryRoot").filter(|root| root.is_object()) {
        props.insert("libraryRoot".to_string(), root.clone());
    }
    if let Some(support) = value.get("support") {
        for (source, key) in [("state", "support"), ("directEditSafe", "directEditSafe")] {
            if let Some(value) = support.get(source).filter(|value| safe_prop(key, value)) {
                props.insert(key.to_string(), value.clone());
            }
        }
    }
}

/// Скалярные сведения читателя под публикуемыми именами свойств платформы.
fn platform_scalar_props(value: &Value, names: &[(&str, &str)]) -> Map<String, Value> {
    names
        .iter()
        .filter_map(|(source, name)| {
            value
                .get(*source)
                .filter(|value| {
                    (!matches!(*name, "Synonym" | "Explanation") || value.is_string())
                        && safe_prop(name, value)
                })
                .map(|value| ((*name).to_string(), value.clone()))
        })
        .collect()
}

fn selected_scalar_props(value: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|key| {
            value
                .get(*key)
                .filter(|value| safe_prop(key, value))
                .map(|value| ((*key).to_string(), value.clone()))
        })
        .collect()
}

fn branch_field_names(kind: NodeKind) -> &'static [&'static str] {
    match kind {
        NodeKind::Attribute => &["attributes"],
        NodeKind::StandardAttribute => &["standardAttributes"],
        NodeKind::TabularSection => &["tabularSections"],
        NodeKind::Column => &["columns", "children"],
        NodeKind::Item => &["elements", "children", "items"],
        NodeKind::Parameter => &["parameters"],
        NodeKind::Command => &["commands"],
        NodeKind::Right => &["allowed", "denied", "rights"],
        NodeKind::Rls => &["restrictedObjects"],
        NodeKind::DataSet => &["dataSets", "items"],
        NodeKind::Field => &["fields", "calculatedFields", "totalFields"],
        NodeKind::Query => &["query"],
        NodeKind::DataSource => &["dataSources"],
        NodeKind::CalculatedField => &["calculatedFields"],
        NodeKind::Total => &["totalFields"],
        NodeKind::Setting => &["variants", "settings"],
        NodeKind::Area => &["areas"],
        NodeKind::Namespace => &["imports", "targetNamespace"],
        NodeKind::Type => &["types", "typeDetail"],
        NodeKind::Property => &["properties", "globalProperties"],
        NodeKind::Interface => &["commandInterface"],
        _ => &[],
    }
}

fn first_field<'a>(value: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|name| value.get(*name))
}

fn select_named<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    match value {
        Value::Array(items) => items
            .iter()
            .find(|item| item_identity(item).is_some_and(|identity| identity == name)),
        Value::Object(_) if item_identity(value).is_some_and(|identity| identity == name) => {
            Some(value)
        }
        Value::String(text) if text == name => Some(value),
        _ => None,
    }
}

fn item_identity(value: &Value) -> Option<&str> {
    let object = value.as_object()?;
    ["name", "dataPath", "id", "command", "role", "kind"]
        .into_iter()
        .find_map(|key| object.get(key).and_then(Value::as_str))
}

fn node_from_value(
    reader: LogicalReader,
    address: &QualifiedAddress,
    kind: NodeKind,
    value: &Value,
) -> NodeView {
    let title = value
        .as_object()
        .and_then(|object| {
            ["title", "synonym", "name", "dataPath", "id"]
                .into_iter()
                .find_map(|key| {
                    let value = object.get(key).and_then(Value::as_str)?;
                    if key == "synonym" && reader == LogicalReader::Subsystem {
                        localized_display_text(value)
                    } else {
                        Some(value.to_string())
                    }
                })
        })
        .unwrap_or_else(|| kind.as_str().to_string());
    let props = reader_node_props(reader, kind, value);
    let limits = dropped_by_size(value, &props, address, |probe| {
        reader_node_props(reader, kind, probe)
    });
    let node = NodeView::new(address.to_string(), kind.as_str(), title, props);
    if limits.is_empty() {
        node
    } else {
        node.with_limits(limits)
    }
}

/// Отбирает публичные свойства из внутренних фактов читателя.
/// Новый факт становится доступен в `view` только после включения
/// в профиль соответствующего вида узла; ограничения размера сохраняются.
fn reader_node_props(reader: LogicalReader, kind: NodeKind, value: &Value) -> Map<String, Value> {
    if reader == LogicalReader::Form {
        return form::node_props(kind, value);
    }
    let keys: &[&str] = match (reader, kind) {
        (LogicalReader::Dcs, _) => {
            let mut props = structured_properties::direct_props(reader, kind, value);
            if kind == NodeKind::Template {
                props.insert("format".into(), json!("DataCompositionSchema"));
            }
            return props;
        }
        (LogicalReader::Mxl, NodeKind::Area) => &[
            "kind",
            "beginRow",
            "endRow",
            "beginCol",
            "endCol",
            "columnsId",
            "drawingId",
            "contentCount",
        ],
        (LogicalReader::Subsystem, _) => {
            let mut props = platform_scalar_props(value, SUBSYSTEM_PLATFORM_PROPS);
            if kind == NodeKind::Subsystem {
                subsystem_support_props(value, &mut props);
            }
            return props;
        }
        (LogicalReader::Interface, NodeKind::Command) => {
            &["visible", "roleOverrides", "group", "placement"]
        }
        (LogicalReader::Xdto, NodeKind::Type) => {
            return structured_properties::direct_props(reader, kind, value)
        }
        (LogicalReader::Xdto, NodeKind::Property) => {
            let mut props = structured_properties::direct_props(reader, kind, value);
            // Publish the actual XML attribute names only when explicit. The
            // existing bounds fact preserves lexical/default/explicit semantics.
            if let Some(bounds) = value.get("bounds") {
                for (raw, explicit, name) in [
                    ("lower", "lowerExplicit", "lowerBound"),
                    ("upper", "upperExplicit", "upperBound"),
                ] {
                    if bounds[explicit] == true {
                        if let Some(value) =
                            bounds.get(raw).and_then(|value| bounded_prop(name, value))
                        {
                            props.insert(name.into(), value);
                        }
                    }
                }
            }
            return props;
        }
        _ => &[],
    };
    let mut props = selected_scalar_props(value, keys);
    if kind == NodeKind::Template {
        let format = match reader {
            LogicalReader::Dcs => Some("DataCompositionSchema"),
            LogicalReader::Mxl => Some("SpreadsheetDocument"),
            _ => None,
        };
        if let Some(format) = format {
            props.insert("format".into(), Value::String(format.into()));
        }
    }
    props
}

/// Ветви макета-схемы: адресуемые источники, наборы, вычисляемые поля,
/// итоги, параметры и варианты; связи наборов — строки ветви `Item`.
pub(crate) fn dcs_template_branches(payload: &Value) -> Vec<(NodeKind, usize)> {
    [
        (NodeKind::DataSource, "dataSources"),
        (NodeKind::DataSet, "dataSets"),
        (NodeKind::CalculatedField, "calculatedFields"),
        (NodeKind::Total, "totalFields"),
        (NodeKind::Parameter, "parameters"),
        (NodeKind::Setting, "variants"),
        (NodeKind::Item, "links"),
    ]
    .into_iter()
    .filter_map(|(kind, key)| Some((kind, payload.get(key)?.as_array()?.len())))
    .collect()
}

fn known_reader_node(
    reader: LogicalReader,
    address: &QualifiedAddress,
    kind: NodeKind,
    value: &Value,
) -> NodeView {
    let mut node = node_from_value(reader, address, kind, value);
    let mut branches = known_reader_branches(reader, address, value);
    if matches!(reader, LogicalReader::Dcs) && kind == NodeKind::Template {
        branches = dcs_template_branches(value)
            .into_iter()
            .map(|(kind, count)| BranchRef::new(format!("{address}.{}", kind.as_str()), count))
            .collect();
    }
    node = node.with_branches(branches);
    node
}

fn known_reader_branches(
    reader: LogicalReader,
    address: &QualifiedAddress,
    value: &Value,
) -> Vec<BranchRef> {
    if matches!(reader, LogicalReader::Dcs)
        && address
            .segments()
            .last()
            .is_some_and(|segment| segment.kind() == NodeKind::Setting && segment.name().is_some())
    {
        let mut branches = Vec::new();
        let structure = dcs_structure_root_count(value);
        if value.get("structureItems").is_some_and(Value::is_array) {
            branches.push(BranchRef::new(format!("{address}.Item"), structure));
        }
        if let Some(items) = value.get("settingItems").and_then(Value::as_array) {
            branches.push(BranchRef::new(format!("{address}.Property"), items.len()));
        }
        return branches;
    }
    let kinds: &[NodeKind] = match reader {
        LogicalReader::Configuration => &[],
        LogicalReader::Form => form::BRANCH_KINDS,
        LogicalReader::Dcs => &[
            NodeKind::DataSet,
            NodeKind::Field,
            NodeKind::Query,
            NodeKind::Parameter,
            NodeKind::Setting,
        ],
        LogicalReader::Mxl => &[NodeKind::Area],
        _ => &[],
    };
    kinds
        .iter()
        .filter_map(|kind| {
            let selected = first_field(value, reader_branch_fields(reader, *kind))?;
            let count = match selected {
                Value::Array(items) => items.len(),
                Value::Null => 0,
                _ => 1,
            };
            let empty_collection = selected.is_array()
                && match (reader, kind) {
                    (LogicalReader::Mxl, NodeKind::Area)
                    | (LogicalReader::Dcs, NodeKind::Field) => true,
                    (LogicalReader::Dcs, NodeKind::DataSet) => value["kind"] == "Union",
                    _ => false,
                };
            (count > 0 || empty_collection)
                .then(|| BranchRef::new(format!("{}.{}", address, kind.as_str()), count))
        })
        .take(MAX_PROJECTED_BRANCHES)
        .collect()
}

pub(super) fn safe_prop(key: &str, value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
        Value::String(text) => text.len() <= prop_limit(key),
        Value::Object(_) => false,
        Value::Array(_) => false,
    }
}

fn collection_items(
    reader: LogicalReader,
    address: &QualifiedAddress,
    kind: NodeKind,
    value: &Value,
) -> Vec<Value> {
    if matches!(kind, NodeKind::Query | NodeKind::Body) {
        return value
            .as_str()
            .unwrap_or_default()
            .lines()
            .enumerate()
            .map(|(index, text)| json!({"line": index + 1, "text": text}))
            .collect();
    }
    match value {
        Value::Array(items) => items
            .iter()
            .map(|item| collection_item(reader, address, kind, item))
            .collect(),
        Value::Object(_) => vec![collection_item(reader, address, kind, value)],
        Value::Null => Vec::new(),
        scalar => vec![data_row(scalar)],
    }
}

fn collection_item(
    reader: LogicalReader,
    address: &QualifiedAddress,
    kind: NodeKind,
    value: &Value,
) -> Value {
    let Some(name) = item_identity(value) else {
        return if value.is_object() {
            Value::Object(reader_node_props(reader, kind, value))
        } else {
            data_row(value)
        };
    };
    let Ok(at) = address.member(name) else {
        return Value::Object(reader_node_props(reader, kind, value));
    };
    serde_json::to_value(known_reader_node(reader, &at, kind, value))
        .unwrap_or_else(|_| Value::Object(reader_node_props(reader, kind, value)))
}

fn data_row(value: &Value) -> Value {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => json!({"value": value}),
        Value::String(text) if text.len() <= MAX_COMPACT_PROP_BYTES => json!({"value": text}),
        Value::String(_) | Value::Array(_) | Value::Object(_) => json!({"value": "<omitted>"}),
    }
}

#[cfg(test)]
mod dcs_structure_tests {
    use super::*;
    /// Итоги одного поля по разным группировкам адреса не получают: строка
    /// ветви без `at`, а адрес `Total.<путь>` их не выбирает.
    /// rule: INV.WIRE.OPERATION-TARGET-ADDRESS
    #[test]
    fn repeated_total_paths_stay_rows_and_are_not_chosen() {
        let base = "cf:Report.F05Report.Template.F05Schema";
        let payload = json!({"totalFields":[
            {"dataPath":"Amount","expression":"Сумма(Amount)","group":null},
            {"dataPath":"Amount","expression":"Сумма(Amount)","group":"Category"},
            {"dataPath":"Owner.Count","expression":"Сумма(Owner.Count)","group":null}
        ]});
        let read = |suffix: &str| {
            let address = QualifiedAddress::parse(&format!("{base}.{suffix}")).unwrap();
            let tail: Vec<_> = address.segments().iter().skip(2).cloned().collect();
            project_dcs(&address, &payload, &tail)
        };
        let branch = serde_json::to_value(read("Total").unwrap()).unwrap();
        let items = branch["items"].as_array().unwrap();
        assert!(items[0].get("at").is_none());
        assert!(items[1].get("at").is_none());
        assert_eq!(items[1]["dataPath"], "Amount");
        assert_eq!(items[2]["at"], json!(format!("{base}.Total.Owner\\.Count")));
        let node = serde_json::to_value(read("Total.Owner\\.Count").unwrap()).unwrap();
        assert_eq!(node["props"]["expression"], "Сумма(Owner.Count)");
        assert_eq!(
            read("Total.Amount").unwrap_err().code(),
            RefusalCode::NotFound
        );
    }

    /// Именованный элемент, единственный по имени на своём уровне, — узел
    /// с адресом; безымянный прозрачен и остаётся строкой, а одноимённые
    /// элементы одного уровня адреса не получают и не выбираются.
    /// rule: CTR.SOURCE.QUALIFIED-LOGICAL-ADDRESS
    #[test]
    fn setting_structure_rows_never_fabricate_or_choose_named_addresses() {
        let base = "cf:Report.F05Report.Template.F05Schema";
        let rows = json!([
            {"index":0,"parentIndex":null,"axis":null,"kind":"Group","name":null,"groupBy":[]},
            {"index":1,"parentIndex":0,"axis":null,"kind":"Group","name":"Repeated","groupBy":["Amount"]},
            {"index":2,"parentIndex":null,"axis":"row","kind":"Group","name":"Repeated","groupBy":[]},
            {"index":3,"parentIndex":0,"axis":null,"kind":"Group","name":"Unique (group)","groupBy":["Category"]},
            {"index":4,"parentIndex":3,"axis":null,"kind":"Group","name":"Nested.Name","groupBy":[]}
        ]);
        let payload = json!({"variants":[{"name":"Variant","structureItems":rows}]});
        let read = |suffix: &str| {
            let address = QualifiedAddress::parse(&format!("{base}.{suffix}")).unwrap();
            let tail: Vec<_> = address.segments().iter().skip(2).cloned().collect();
            project_dcs(&address, &payload, &tail)
        };
        let projected = serde_json::to_value(read("Setting.Variant.Item").unwrap()).unwrap();
        let unique = format!("{base}.Setting.Variant.Item.Unique (group)");
        assert_eq!(
            projected["items"],
            json!([
                rows[0],
                rows[1],
                rows[2],
                {"at":unique,"kind":"Item","title":"Unique (group)","props":{"kind":"Group","groupBy":["Category"]},
                 "branches":[{"at":format!("{unique}.Item"),"count":1}]}
            ])
        );
        let setting = serde_json::to_value(read("Setting.Variant").unwrap()).unwrap();
        assert_eq!(
            setting["branches"],
            json!([{"at":format!("{base}.Setting.Variant.Item"),"count":4}])
        );
        let nested =
            serde_json::to_value(read("Setting.Variant.Item.Unique (group).Item").unwrap())
                .unwrap();
        assert_eq!(
            nested["items"][0]["at"],
            json!(format!("{unique}.Item.Nested\\.Name"))
        );
        let node = serde_json::to_value(
            read("Setting.Variant.Item.Unique (group).Item.Nested\\.Name").unwrap(),
        )
        .unwrap();
        assert_eq!(node["title"], "Nested.Name");
        for suffix in [
            "Setting.Variant.Item.Repeated",
            "Setting.Variant.Item.Group",
            "Setting.Variant.Item.Nested\\.Name",
            "Setting.Variant.Item.Unique (group).Item.Repeated",
            "Setting.Variant.Item.Repeated.Item",
            "Setting.Missing.Item",
        ] {
            assert_eq!(
                read(suffix).unwrap_err().code(),
                RefusalCode::NotFound,
                "{suffix}"
            );
        }
        // Пути элементов для отказа по снятому аргументу: имя на двух
        // уровнях даёт пути обоих адресуемых, одноимённые на одном уровне —
        // ни одного.
        let rows = rows.as_array().unwrap();
        assert_eq!(
            unica_dcs::structure::dcs_structure_paths(rows, "Nested.Name"),
            (
                vec![vec![
                    "Unique (group)".to_string(),
                    "Nested.Name".to_string()
                ]],
                1
            )
        );
        assert_eq!(
            unica_dcs::structure::dcs_structure_paths(rows, "Repeated"),
            (Vec::new(), 2)
        );
        assert_eq!(
            unica_dcs::structure::dcs_structure_paths(rows, "Missing"),
            (Vec::new(), 0)
        );
    }
}

#[cfg(test)]
mod interface_command_tests {
    use super::*;

    /// Формы ссылок взяты из настоящего `CommandInterface.xml` конфигурации
    /// класса УТ: двухсегментная общая команда, четырёхсегментная команда
    /// объекта и повисшая ссылка по идентификатору — платформа так пишет
    /// указатель на исчезнувший объект.
    /// Адрес коллекции — тот самый, который объявляет ветвь узла. Прежде он
    /// нёс `Command` дважды: разбор шёл парами `<Вид>.<Имя>`, и безымянный
    /// `Interface` забирал первый `Command` себе под имя. С правилом
    /// безымянных видов объявленная ветвь и адрес коллекции — одно и то же.
    const COLLECTION: &str = "main:Subsystem.Администрирование.Interface.Command";

    fn payload() -> Value {
        json!({
            "commandInterface": {
                "visibility": [
                    {"command": "CommonCommand.ПанельОтчетовCRM", "visible": true},
                    {"command": "Catalog.Валюты.Command.СоздатьНаОсновании", "visible": true},
                    {"command": "0:78b4152e-8a04-45f1-a08f-397423e76fc8", "visible": false}
                ]
            }
        })
    }

    fn view(at: &str) -> NodeViewData {
        let address = QualifiedAddress::parse(at).expect("адрес разбирается");
        let suffix: Vec<AddressSegment> = address
            .segments()
            .iter()
            .skip_while(|segment| segment.kind() != NodeKind::Interface)
            .cloned()
            .collect();
        project_subsystem_interface(&address, &payload(), &suffix).expect("проекция отвечает")
    }

    #[test]
    fn a_command_item_is_addressed_where_the_command_actually_lives() {
        let NodeViewData::Collection(page) = view(COLLECTION) else {
            panic!("ожидалась страница");
        };
        let page = serde_json::to_value(&page).expect("страница сериализуется");
        let addresses: Vec<&str> = page["items"]
            .as_array()
            .expect("страница несёт элементы")
            .iter()
            .filter_map(|item| item["at"].as_str())
            .collect();
        assert_eq!(
            addresses,
            vec![
                "main:Catalog.Валюты.Command.СоздатьНаОсновании",
                "main:CommonCommand.ПанельОтчетовCRM",
            ],
            "команда живёт вне интерфейса, и адресуется по своему месту"
        );
    }

    #[test]
    fn the_branch_count_equals_what_the_page_can_show() {
        let NodeViewData::Node(node) = view("main:Subsystem.Администрирование.Interface")
        else {
            panic!("ожидался узел");
        };
        let declared = serde_json::to_value(&node).expect("узел сериализуется")["branches"][0]
            ["count"]
            .as_u64()
            .expect("ветвь объявляет счёт");

        let NodeViewData::Collection(page) = view(COLLECTION) else {
            panic!("ожидалась страница");
        };
        let page = serde_json::to_value(&page).expect("страница сериализуется");
        assert_eq!(
            declared as usize,
            page["items"].as_array().expect("элементы").len(),
            "счёт ветви и страница обязаны сойтись: расхождение и было дефектом"
        );
    }

    /// Ветвь, которую объявляет узел, обязана вести к коллекции. Это и был
    /// дефект целиком: счёт называл команды, а спуск по объявленному адресу
    /// возвращал тот же узел, потому что безымянный `Interface` забирал
    /// сегмент `Command` себе под имя.
    #[test]
    fn the_branch_the_node_declares_leads_to_the_collection() {
        let NodeViewData::Node(node) = view("main:Subsystem.Администрирование.Interface")
        else {
            panic!("ожидался узел");
        };
        let declared = serde_json::to_value(&node).expect("узел сериализуется")["branches"][0]
            ["at"]
            .as_str()
            .expect("ветвь объявляет адрес")
            .to_string();
        assert_eq!(
            declared, COLLECTION,
            "объявленный адрес — это адрес коллекции"
        );

        let NodeViewData::Collection(_) = view(&declared) else {
            panic!("спуск по объявленному адресу обязан дать страницу, а не тот же узел");
        };
    }

    #[test]
    fn a_reference_without_a_logical_address_is_named_not_dropped() {
        let NodeViewData::Node(node) = view("main:Subsystem.Администрирование.Interface")
        else {
            panic!("ожидался узел");
        };
        let limits = serde_json::to_value(&node).expect("узел сериализуется")["limits"].clone();
        let named = limits[0].as_str().unwrap_or_default().to_string();
        assert!(
            named.contains("78b4152e-8a04-45f1-a08f-397423e76fc8"),
            "повисшая ссылка обязана быть названа, иначе читатель считает, что \
             видел всё: {limits}"
        );
    }
}

#[cfg(test)]
mod composite_prop_tests {
    use super::*;

    #[test]
    fn xdto_root_comment_keeps_empty_damage_and_whole_value_reading() {
        let address = QualifiedAddress::parse("main:XDTOPackage.Contracts").unwrap();
        let node = |payload: &Value| {
            validate_reader_payload(LogicalReader::Xdto, payload).unwrap();
            let NodeViewData::Node(node) = project_xdto(&address, payload, &[]).unwrap() else {
                panic!("package root must be a node");
            };
            serde_json::to_value(node).unwrap()
        };
        assert_eq!(node(&json!({"Comment":""}))["props"]["Comment"], "");
        let damaged = node(&json!({"commentError":"duplicate canonical Comment"}));
        assert!(damaged["props"].get("Comment").is_none());
        assert!(damaged["limits"][0].as_str().unwrap().contains("Comment"));
        let payload = json!({"Comment":"Я".repeat(MAX_COMPACT_PROP_BYTES)});
        let compact = node(&payload);
        assert!(compact["props"].get("Comment").is_none());
        assert!(compact["limits"][0]
            .as_str()
            .unwrap()
            .contains(".Props.Comment"));
        let whole = with_whole_prop("Comment", || node(&payload));
        assert_eq!(whole["props"]["Comment"], payload["Comment"]);
    }

    /// A form declaration whose properties fit one by one but not
    /// together is named by its whole address and read there in full.
    #[test]
    fn a_large_form_declaration_is_read_whole_at_its_property_address() {
        let form = QualifiedAddress::parse("main:CommonForm.Main").unwrap();
        let metadata = QualifiedAddress::parse("main:CommonForm.Main.Metadata").unwrap();
        let text = |content: String| json!({"kind":"text","value":content});
        let mut properties = Map::new();
        for key in ["Comment", "FormType", "Name"] {
            properties.insert(key.to_string(), text("я".repeat(700)));
        }
        properties.insert(
            "uuid".to_string(),
            json!("e9455111-1111-4111-8111-111111111111"),
        );
        let (compact, limits) = form_declaration_prop(&form, &metadata, &properties);
        assert!(compact.is_none());
        assert_eq!(
            limits,
            [compact_limit("declaration", &form, "declaration")],
            "the whole object is named once, not its fitting parts"
        );
        let (whole, limits) = with_whole_prop("declaration", || {
            form_declaration_prop(&form, &metadata, &properties)
        });
        assert!(limits.is_empty(), "{limits:?}");
        let whole = whole.unwrap();
        assert_eq!(whole["Comment"], "я".repeat(700));
        assert!(whole.get("Name").is_none() && whole.get("uuid").is_none());
    }

    /// Значение заполнения — тот же объект, что принимает `apply`: булево
    /// не теряет вида, тогда как наблюдённый флаг описания разворачивается.
    #[test]
    fn typed_values_keep_their_shape_and_observed_values_lose_the_wrapper() {
        let boolean = json!({"kind":"boolean","value":false});
        assert_eq!(bounded_prop("fillValue", &boolean), Some(boolean.clone()));
        assert_eq!(
            bounded_observed_prop("MultiLine", &boolean),
            Some(json!(false))
        );
        assert_eq!(
            bounded_observed_prop("FillChecking", &json!({"kind":"text","value":"ShowError"})),
            Some(json!("ShowError"))
        );
        for empty in [
            json!({"kind":"nil"}),
            json!({"kind":"empty"}),
            json!({"kind":"localizedString","values":[]}),
        ] {
            assert_eq!(bounded_observed_prop("ToolTip", &empty), None, "{empty}");
        }
    }

    /// Ни одно значение не пропадает молча: превышение предела названо
    /// вместе с адресом, где свойство читается целиком; пустое наблюдение
    /// предела не даёт, ведь значения нет.
    /// rule: INV.SOURCE.METADATA-NODE-PROPERTIES
    #[test]
    fn an_oversize_value_names_its_whole_address_and_an_empty_one_does_not() {
        let owner = QualifiedAddress::parse("main:Constant.Limit").unwrap();
        let oversize =
            json!({"variants":[{"kind":"string","length":"x".repeat(MAX_COMPACT_PROP_BYTES)}]});
        let mut props = Map::new();
        let mut limits = Vec::new();
        place_prop(
            &mut props,
            &mut limits,
            &owner,
            "type",
            &oversize,
            false,
            "metadata type",
        );
        place_prop(
            &mut props,
            &mut limits,
            &owner,
            "ToolTip",
            &json!({"kind":"nil"}),
            true,
            "ToolTip",
        );
        let boolean = json!({"kind":"boolean","value":true});
        place_prop(
            &mut props,
            &mut limits,
            &owner,
            "fillValue",
            &boolean,
            false,
            "metadata fillValue",
        );
        assert!(props.get("type").is_none());
        assert!(props.get("ToolTip").is_none());
        assert_eq!(props["fillValue"], boolean);
        assert_eq!(
            limits,
            vec![format!(
                "metadata type exceeds the compact property limit of {MAX_COMPACT_PROP_BYTES} bytes; read it whole at main:Constant.Limit.Props.type"
            )]
        );
        // По этому адресу предел снят только с названного свойства.
        let mut whole = Map::new();
        let mut whole_limits = Vec::new();
        with_whole_prop("type", || {
            for key in ["type", "fillValue"] {
                place_prop(
                    &mut whole,
                    &mut whole_limits,
                    &owner,
                    key,
                    &oversize,
                    false,
                    key,
                );
            }
        });
        assert_eq!(whole["type"], oversize);
        assert!(whole.get("fillValue").is_none());
        assert_eq!(whole_limits.len(), 1);
        // Режим не переживает чтение.
        assert_eq!(prop_limit("type"), MAX_COMPACT_PROP_BYTES);
    }

    /// Скаляр профиля длиннее предела называет предел и адрес; составное
    /// значение, которое профиль скаляров не публикует вовсе, предела не даёт.
    #[test]
    fn a_profile_scalar_dropped_for_size_is_named_with_its_address() {
        let owner = QualifiedAddress::parse("main:Catalog.Items").unwrap();
        let keys: &[&str] = &["comment", "details"];
        let item = json!({
            "comment": "к".repeat(MAX_COMPACT_PROP_BYTES),
            "details": {"text": "x".repeat(MAX_COMPACT_PROP_BYTES)},
            "internal": "y".repeat(MAX_COMPACT_PROP_BYTES * 2),
        });
        let props = selected_scalar_props(&item, keys);
        assert!(props.is_empty());
        assert_eq!(
            dropped_by_size(&item, &props, &owner, |probe| selected_scalar_props(probe, keys)),
            vec![format!(
                "comment exceeds the compact property limit of {MAX_COMPACT_PROP_BYTES} bytes; read it whole at main:Catalog.Items.Props.comment"
            )]
        );
        let whole = with_whole_prop("comment", || selected_scalar_props(&item, keys));
        assert_eq!(whole["comment"], item["comment"]);
    }
}
