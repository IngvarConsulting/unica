//! Source class, event and handler are three independent proofs.
use super::*;
use unica_metadata::{
    EventHandlerFacts, EventHandlerMethodKind, EventSourceClass, MetaEventSource,
    MetaInfoPropertyValue,
};
use unica_metadata_designer::{
    module_identity::generated_sources, xml_model::parse_defined_type_event_sources,
};

pub(super) fn collect(
    sources: &Sources<'_, '_>,
    map: &ProjectSourceMap,
    selected: &Source<'_, '_>,
    current: &Module,
    method: Option<&str>,
    evidence: &mut Evidence,
) -> Result<(), ViewError> {
    let role = selected
        .reader
        .profile
        .module_capability(&current.at)
        .ok_or_else(|| invalid("bad module"))?
        .role();
    let reverse = role == ModuleRole::Common;
    if !reverse
        && !matches!(
            role,
            ModuleRole::Object
                | ModuleRole::Manager
                | ModuleRole::ValueManager
                | ModuleRole::RecordSet
        )
    {
        return Ok(());
    }
    let mut type_indexes = BTreeMap::new();
    for set in sources.values() {
        if reverse && set.name() != selected.name() {
            continue;
        }
        if !reverse
            && set.name() != selected.name()
            && (set.kind() != SourceSetKind::Extension
                || !parents(map, set.name()).0.contains(&selected.name()))
        {
            continue;
        }
        for name in set.names("EventSubscription") {
            set.reader.read_checkpoint()?;
            let Some(sub) = subscription(set, name, evidence) else {
                evidence.complete = false;
                continue;
            };
            if reverse
                && (sub.handler.prefix(1) != current.at
                    || method.is_some_and(|at| {
                        sub.handler.to_string().to_lowercase() != at.to_lowercase()
                    }))
            {
                continue;
            }
            let mut members = Vec::new();
            let mut seen = BTreeSet::new();
            let mut valid = true;
            for member in sub.sources {
                if !expand(set, member, &mut seen, &mut members, evidence) {
                    valid = false;
                    break;
                }
            }
            let (bases, _) = parents(map, set.name());
            let base = match bases.as_slice() {
                [name] if set.kind() == SourceSetKind::Extension => sources.get(name),
                _ => None,
            };
            for id in sub.ids {
                let Some(parent) = base else {
                    valid = false;
                    break;
                };
                let index = match type_indexes.entry(parent.name()) {
                    std::collections::btree_map::Entry::Occupied(index) => index.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(type_index(parent, evidence)?)
                    }
                };
                let Some(member) = uuid::Uuid::parse_str(&id)
                    .ok()
                    .and_then(|id| index.as_ref()?.get(&id)?.clone())
                else {
                    valid = false;
                    break;
                };
                members.push((member, true));
            }
            let Some(classes) = members
                .iter()
                .map(|(s, _)| s.event_source_class().ok().flatten())
                .collect::<Option<Vec<_>>>()
            else {
                evidence.complete = false;
                continue;
            };
            if !valid
                || unica_metadata::validate_event_subscription_sources(&classes, &sub.event)
                    .is_err()
            {
                evidence.complete = false;
                continue;
            }
            let mut endpoints = BTreeSet::new();
            for ((member, in_base), class) in members.iter().zip(&classes) {
                let Some((kind, role)) = class_route(*class) else {
                    evidence.complete = false;
                    continue;
                };
                let owner = if *in_base {
                    base.expect("resolved type has a base")
                } else {
                    set
                };
                if let Some(path) = member.metadata_path() {
                    let item = path.segments().nth(1).unwrap_or_default();
                    if let Some((source, name)) = endpoint(owner, base, &kind, item, map, evidence)
                    {
                        endpoints.insert((source, format!("{kind}.{name}"), role));
                    } else {
                        evidence.complete = false;
                        valid = false;
                    }
                } else {
                    if owner.kind() == SourceSetKind::Extension && base.is_none() {
                        evidence.complete = false;
                    }
                    // A borrowed object belongs to its proven base even in a family.
                    for source in std::iter::once(owner).chain(base) {
                        for obj in source.names(&kind) {
                            if let Some((source, name)) =
                                endpoint(source, base, &kind, obj, map, evidence)
                            {
                                endpoints.insert((source, format!("{kind}.{name}"), role));
                            } else {
                                evidence.complete = false;
                            }
                        }
                    }
                }
            }
            if !valid {
                continue;
            }
            for (set_name, path, role) in endpoints {
                let source_at = format!("{set_name}:{path}");
                let module_at = format!("{source_at}.Module.{role}");
                if !reverse && current.at.to_string() != module_at {
                    continue;
                }
                let Ok(address) = QualifiedAddress::parse(&module_at) else {
                    evidence.complete = false;
                    continue;
                };
                let Ok(module) = sources[set_name].module(&address, evidence) else {
                    evidence.complete = false;
                    continue;
                };
                let Some(event) = module
                    .projection
                    .events()
                    .iter()
                    .find(|ev| ev.event_id == sub.event)
                else {
                    evidence.complete = false;
                    continue;
                };
                if !reverse && method.is_some() && event.implementation_at.as_deref() != method {
                    continue;
                }
                let Some(declaration) = handler(set, &sub.handler, &classes, &sub.event, evidence)
                else {
                    evidence.complete = false;
                    continue;
                };
                let subscription = format!("{}:EventSubscription.{name}", set.name());
                evidence.edge(vec![source_at.clone(),event.at.clone(),subscription.clone(),declaration["at"].to_string()],
                    json!({"kind":"subscription","parentAt":event.at,"sourceAt":source_at,"subscriptionAt":subscription,"declaration":declaration}));
            }
        }
    }
    Ok(())
}

struct Subscription {
    event: String,
    handler: QualifiedAddress,
    sources: Vec<MetaEventSource>,
    ids: Vec<String>,
}

fn subscription(set: &Source<'_, '_>, name: &str, evidence: &mut Evidence) -> Option<Subscription> {
    let path = MetadataAddress::parse_logical(&format!("EventSubscription.{name}")).ok()?;
    let info = set
        .reader
        .read
        .metadata_local(&path, &mut || set.reader.read_checkpoint())
        .ok()?
        .info;
    if info.name != name || !info.diagnostics.is_empty() {
        return None;
    }
    let field = |key: &str| {
        info.properties.iter().find_map(|p| match &p.value {
            MetaInfoPropertyValue::String(value) if p.key == key => Some(value.clone()),
            _ => None,
        })
    };
    let event = field("Event")?;
    let handler = unica_metadata::subscription_handler_address(set.name(), &field("Handler")?)?;
    evidence.observe(name);
    evidence.observe(&event);
    evidence.observe(handler.to_string());
    evidence.observe(json!(info.relations.source).to_string());
    evidence.observe(json!(info.relations.source_type_ids).to_string());
    Some(Subscription {
        event,
        handler,
        sources: info.relations.source,
        ids: info.relations.source_type_ids,
    })
}

fn expand(
    set: &Source<'_, '_>,
    item: MetaEventSource,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<(MetaEventSource, bool)>,
    ev: &mut Evidence,
) -> bool {
    let mut pending = vec![item];
    while let Some(next) = pending.pop() {
        if let MetaEventSource::DefinedType { metadata_path } = next {
            if !seen.insert(metadata_path.as_str().to_owned())
                || !set
                    .names("DefinedType")
                    .iter()
                    .any(|n| Some(n.as_str()) == metadata_path.segments().nth(1))
            {
                return false;
            }
            let Ok(bytes) = set.reader.read.metadata_descriptor(&metadata_path) else {
                return false;
            };
            ev.observe(&bytes);
            let Ok(members) = parse_defined_type_event_sources(&bytes) else {
                return false;
            };
            pending.extend(members);
        } else {
            out.push((next, false));
        }
    }
    true
}

fn handler(
    set: &Source<'_, '_>,
    at: &QualifiedAddress,
    classes: &[EventSourceClass],
    event: &str,
    evidence: &mut Evidence,
) -> Option<Value> {
    let module = set.module(&at.prefix(1), evidence).ok()?;
    let flags = module.projection.summary().props.common_module.as_ref()?;
    let method = module.unique(at.segments().last()?.name()?)?;
    let facts = EventHandlerFacts {
        module_global: flags.global,
        module_server: flags.server,
        exported: method.export,
        parameter_count: method.parameters.len(),
        method_kind: match method.method_kind {
            unica_bsl::projection::MethodKind::Procedure => EventHandlerMethodKind::Procedure,
            unica_bsl::projection::MethodKind::Function => EventHandlerMethodKind::Function,
        },
    };
    unica_metadata::validate_event_subscription_binding(classes, event, facts).ok()?;
    module.point(method)
}

fn class_route(class: EventSourceClass) -> Option<(String, &'static str)> {
    for suffix in ["ValueManager", "Manager", "RecordSet", "Object"] {
        if let Some(kind) = class.as_str().strip_suffix(suffix) {
            let mut chars = kind.chars();
            return Some((
                format!("{}{}", chars.next()?.to_uppercase(), chars.as_str()),
                suffix,
            ));
        }
    }
    None
}

fn endpoint<'s>(
    owner: &'s Source<'_, '_>,
    base: Option<&'s Source<'_, '_>>,
    kind: &str,
    item: &str,
    map: &ProjectSourceMap,
    ev: &mut Evidence,
) -> Option<(&'s str, String)> {
    let mut registered = owner
        .names(kind)
        .iter()
        .filter(|n| n.to_lowercase() == item.to_lowercase());
    let local = registered.next()?;
    if registered.next().is_some() {
        return None;
    }
    if owner.kind() == SourceSetKind::Configuration {
        return Some((owner.name(), local.clone()));
    }
    let identity = owner.owner(kind, local, ev)?;
    if !identity.adopted {
        return Some((owner.name(), local.clone()));
    }
    let parent = base?;
    let mut matched = None;
    for name in parent.names(kind) {
        if identity.parent.is_none() && name.to_lowercase() != local.to_lowercase() {
            continue;
        }
        let origin = parent.owner(kind, name, ev)?;
        if identity
            .parent
            .map_or(owner.by_name && parents(map, owner.name()).1, |id| {
                origin.uuid == id
            })
        {
            if matched.is_some() {
                return None;
            }
            matched = Some((parent.name(), name.clone()));
        }
    }
    matched
}

type TypeIndex = BTreeMap<uuid::Uuid, Option<MetaEventSource>>;

fn type_index(base: &Source<'_, '_>, ev: &mut Evidence) -> Result<Option<TypeIndex>, ViewError> {
    let mut index = TypeIndex::new();
    for (kind, names) in &base.objects {
        for name in names {
            base.reader.read_checkpoint()?;
            let Ok(path) = MetadataAddress::parse_logical(&format!("{kind}.{name}")) else {
                return Ok(None);
            };
            let Ok(bytes) = base.reader.read.metadata_descriptor(&path) else {
                return Ok(None);
            };
            let Some(claims) = generated_sources(&bytes, kind, name) else {
                return Ok(None);
            };
            for (id, source) in claims {
                ev.observe(id.as_bytes());
                index
                    .entry(id)
                    .and_modify(|previous| *previous = None)
                    .or_insert(source);
            }
        }
    }
    Ok(Some(index))
}
