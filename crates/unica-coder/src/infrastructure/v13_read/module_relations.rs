//! Explicit cross-set navigation. A link needs both an owner proof and an
//! unambiguous declaration. A partial answer contains only proved links.
use super::*;
use crate::infrastructure::family_codecs::metadata_read_codec;
use crate::infrastructure::v13_read_port::DescriptorBatch;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Mutex;
use unica_metadata::read_codec::ModuleOwner;
use unica_source_contract::{read::module_text_revision, ProjectSourceMap};

pub mod control;
mod subscriptions;
#[cfg(test)]
mod tests;

pub struct Relations {
    pub revision: String,
    pub complete: bool,
    pub items: Vec<Value>,
}

// resource-limit: relations.owner-open-threads
// class: concurrency
// unit: count
// scope: request
// value: 16
// resource: Потоки и открытые файлы при поиске владельца по UUID в Windows.
// status: unproven
// origin: #3751
// problem: Первое открытие файлов занимает основную часть времени проверки большой коллекции.
// on-reach: Потоки по очереди открывают остальные файлы своей части списка.
const MAX_OWNER_OPEN_THREADS: usize = 16;

// resource-limit: relations.owner-read-threads
// class: concurrency
// unit: count
// scope: request
// value: 8
// resource: Одновременный разбор дескрипторов для одной карточки перехватчика.
// status: unproven
// origin: #3751
// problem: При разборе каждого дескриптора в памяти остаются XML и дерево.
// on-reach: Остальные дескрипторы проверяются последовательно в тех же потоках.
const MAX_OWNER_READ_THREADS: usize = 8;

struct Source<'s, 'a> {
    reader: &'s LogicalViewReadAuthority<'a>,
    objects: BTreeMap<String, Vec<String>>,
    by_name: bool,
}

#[derive(Default)]
struct Evidence {
    target_only: bool,
    digest: Sha256,
    complete: bool,
    items: BTreeMap<Vec<String>, Value>,
    inputs: Option<control::Inputs>,
    drafts: BTreeMap<String, Module>,
}

impl Evidence {
    fn for_target() -> Self {
        Self {
            target_only: true,
            complete: true,
            ..Self::default()
        }
    }

    fn observe(&mut self, data: impl AsRef<[u8]>) {
        if self.target_only {
            return;
        }
        let bytes = data.as_ref();
        self.digest.update((bytes.len() as u64).to_be_bytes());
        self.digest.update(bytes);
    }

    fn edge(&mut self, key: Vec<String>, item: Value) {
        self.items.insert(key, item);
    }

    fn finish(mut self) -> Relations {
        let items: Vec<_> = std::mem::take(&mut self.items).into_values().collect();
        self.observe([self.complete as u8]);
        for item in &items {
            self.observe(item.to_string());
        }
        Relations {
            revision: format!("{:x}", self.digest.finalize()),
            complete: self.complete,
            items,
        }
    }
}

fn invalid(message: &str) -> ViewError {
    ViewError::new(RefusalCode::BadValue, message)
}

impl<'s, 'a> Source<'s, 'a> {
    fn load(
        reader: &'s LogicalViewReadAuthority<'a>,
        evidence: &mut Evidence,
    ) -> Result<Self, ViewError> {
        let payload = reader
            .read
            .configuration_payload_with_checkpoint(&mut || reader.read_checkpoint())?;
        let mut objects: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let entries = payload["registeredObjects"]
            .as_array()
            .ok_or_else(|| invalid("registration facts are unavailable"))?;
        for obj in entries {
            let (Some(kind), Some(name)) = (obj["kind"].as_str(), obj["name"].as_str()) else {
                evidence.complete = false;
                continue;
            };
            objects
                .entry(kind.to_owned())
                .or_default()
                .push(name.to_owned());
        }
        for (kind, names) in &mut objects {
            names.sort();
            evidence.observe(kind);
            for name in names.iter() {
                evidence.observe(name);
            }
        }
        let by_name = if reader.read.source_set_kind() == SourceSetKind::Extension {
            let xml = reader
                .read
                .read_relative_whole(std::path::Path::new("Configuration.xml"))?;
            evidence.observe(&xml);
            metadata_read_codec().maps_by_name(&xml)
        } else {
            false
        };
        Ok(Self {
            reader,
            objects,
            by_name,
        })
    }

    fn name(&self) -> &str {
        self.reader.read.source_set()
    }
    fn kind(&self) -> SourceSetKind {
        self.reader.read.source_set_kind()
    }
    fn names(&self, kind: &str) -> &[String] {
        self.objects
            .get(kind)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn owner(&self, kind: &str, name: &str, evidence: &mut Evidence) -> Option<ModuleOwner> {
        let path = MetadataAddress::parse_logical(&format!("{kind}.{name}")).ok()?;
        let xml = self
            .reader
            .read
            .metadata_descriptor_with_checkpoint(&path, &mut || self.reader.read_checkpoint())
            .ok()?;
        evidence.observe(&xml);
        if let Some(inputs) = &mut evidence.inputs {
            inputs.descriptor(self, &path, &xml)?;
        }
        metadata_read_codec().module_owner(&xml, MetadataKind::parse(kind).ok()?, name)
    }

    // A card needs a single proof, not an ordered revision of all descriptors.
    // Even after a hit every other registration must be readable and distinct.
    fn unique_owner<'b>(
        &'b self,
        kind: &str,
        id: uuid::Uuid,
        batch: &DescriptorBatch<'_>,
    ) -> Option<&'b str> {
        let names = self.names(kind);
        let workers = crate::infrastructure::platform::file_open_parallelism(
            MAX_OWNER_READ_THREADS,
            MAX_OWNER_OPEN_THREADS,
        );
        let slots = [const { Mutex::new(()) }; MAX_OWNER_READ_THREADS];
        let mut chunks = names.chunks(names.len().div_ceil(workers).max(1));
        let first = chunks.next()?;
        let found = std::sync::OnceLock::new();
        let metadata_kind = MetadataKind::parse(kind).ok()?;
        let scan = |index: usize, chunk: &'b [String]| {
            let slot = &slots[index % slots.len()];
            for name in chunk {
                self.reader.read_checkpoint().ok()?;
                let path = MetadataAddress::parse_logical(&format!("{kind}.{name}")).ok()?;
                let owner = batch
                    .inspect(
                        &path,
                        slot,
                        || self.reader.read_checkpoint(),
                        |xml| metadata_read_codec().module_owner(xml, metadata_kind, name),
                    )
                    .ok()??;
                if owner.uuid == id {
                    found.set(name.as_str()).ok()?;
                }
            }
            Some(())
        };
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            let mut complete = true;
            for (index, chunk) in chunks.enumerate() {
                let run = move || scan(index + 1, chunk);
                match std::thread::Builder::new().spawn_scoped(scope, run) {
                    Ok(handle) => handles.push(handle),
                    Err(_) => complete &= run().is_some(),
                }
            }
            complete &= scan(0, first).is_some();
            for handle in handles {
                complete &= matches!(handle.join(), Ok(Some(())));
            }
            complete.then_some(())
        })?;
        found.into_inner()
    }

    fn module(&self, at: &QualifiedAddress, evidence: &mut Evidence) -> Result<Module, ViewError> {
        if let Some(module) = evidence.drafts.get(&at.to_string()) {
            return Ok(module.clone());
        }
        let reader = self.reader;
        let snapshot = reader.snapshot(at)?;
        let cap = reader
            .profile
            .module_capability(at)
            .ok_or_else(|| invalid("expected a module address"))?;
        if module_prefix(at, reader.profile, cap)?.0 != *at {
            return Err(invalid("Relations requires a module or named method"));
        }
        reader.verify_module_owner(at, cap, &snapshot)?;
        let projection = reader.module_projection(at, cap, &snapshot)?;
        let rev = module_text_revision(projection.source_text().as_bytes());
        evidence.observe(at.to_string());
        evidence.observe(&rev);
        if let Some(inputs) = &mut evidence.inputs {
            let address = module_source_address(at, cap)?;
            let path = unica_source_designer::module_layout::module_relative(&address, self.kind())
                .map_err(|_| invalid("no module layout"))?;
            inputs
                .modules
                .insert(at.to_string(), (path, projection.source_text().to_string()));
        }
        Ok(Module {
            at: at.clone(),
            projection,
            rev,
        })
    }
}

#[derive(Clone)]
struct Module {
    at: QualifiedAddress,
    projection: Arc<ModuleProjectionSet>,
    rev: String,
}

impl Module {
    fn unique(&self, name: &str) -> Option<&MethodProjection> {
        unique_method(&self.projection, name)
    }
    fn point(&self, m: &MethodProjection) -> Option<Value> {
        let line = m.name_line?.checked_sub(1)?;
        let start = m.name_column?.checked_sub(1)?;
        let end = start + m.name.encode_utf16().count();
        Some(
            json!({"moduleAt":self.at.to_string(),"at":m.at,"rev":self.rev,
            "range":{"start":{"line":line,"character":start},"end":{"line":line,"character":end}}}),
        )
    }
}

fn argument(text: &str, range: Range<usize>) -> Option<(&str, Value)> {
    let name = text.get(range.clone())?;
    if !unica_metadata::identifier::is_1c_identifier(name) {
        return None;
    }
    let before = text.get(..range.start)?;
    let line = before.bytes().filter(|&b| b == b'\n').count();
    let start = before.rsplit('\n').next()?.encode_utf16().count();
    Some((
        name,
        json!({"start":{"line":line,"character":start},
        "end":{"line":line,"character":start+name.encode_utf16().count()}}),
    ))
}

fn hooks(base: &Module, ext: &Module, selected: Option<&str>, evidence: &mut Evidence) {
    for method in ext.projection.methods() {
        let Some(hook) = &method.extension else {
            continue;
        };
        if selected.is_some_and(|at| at.starts_with(&format!("{}.", ext.at)) && method.at != at) {
            continue;
        }
        let Some((name, span)) = hook
            .argument_bytes
            .clone()
            .and_then(|r| argument(ext.projection.source_text(), r))
        else {
            evidence.complete = false;
            continue;
        };
        let Some(target) = base.unique(name) else {
            evidence.complete = false;
            continue;
        };
        if selected.is_some_and(|at| at != method.at && at != target.at) {
            continue;
        }
        if ext.unique(&method.name).is_none() {
            evidence.complete = false;
            continue;
        }
        let (Some(from), Some(to)) = (ext.point(method), base.point(target)) else {
            evidence.complete = false;
            continue;
        };
        let kind = json!(hook.kind);
        evidence.edge(
            vec![target.at.clone(), kind.to_string(), method.at.clone()],
            json!({"kind":kind,"parentAt":target.at,"sourceAt":base.at.to_string(),
                "target":to,"declaration":from,"argumentRange":span}),
        );
    }
}

pub(super) fn unique_method<'a>(
    projection: &'a ModuleProjectionSet,
    name: &str,
) -> Option<&'a MethodProjection> {
    let key = name.to_lowercase();
    let mut hits = projection
        .methods()
        .iter()
        .filter(|m| m.name.to_lowercase() == key);
    let item = hits.next()?;
    hits.next().is_none().then_some(item)
}

/// Допуск к основе запрашивается только для карточки перехватчика.
pub type MethodParent<'a> =
    dyn Fn() -> Option<(&'a ProjectSourceMap, LogicalViewReadAuthority<'a>)> + Sync + 'a;

pub(super) fn hook_target(
    reader: &LogicalViewReadAuthority<'_>,
    module: &QualifiedAddress,
    projection: &Arc<ModuleProjectionSet>,
    method: &MethodProjection,
) -> Option<String> {
    let (map, parent) = reader.method_parent?()?;
    let mut evidence = Evidence::for_target();
    let ext = Source::load(reader, &mut evidence).ok()?;
    let base = Source::load(&parent, &mut evidence).ok()?;
    let sources = BTreeMap::from([
        (reader.read.source_set(), ext),
        (parent.read.source_set(), base),
    ]);
    let source = sources.get(module.source_set())?;
    // Аннотация и адрес должны относиться к одному разбору текста карточки.
    let current = Module {
        at: module.clone(),
        projection: Arc::clone(projection),
        rev: module_text_revision(projection.source_text().as_bytes()),
    };
    find_hooks(
        &sources,
        map,
        source,
        &current,
        Some(&method.at),
        &mut evidence,
    )
    .ok()?;
    parent.read_checkpoint().ok()?;
    let mut edges = evidence.items.into_values();
    let edge = edges.next()?;
    if !evidence.complete || edges.next().is_some() {
        return None;
    }
    Some(edge["target"]["at"].as_str()?.to_owned())
}

fn parents<'s>(map: &'s ProjectSourceMap, extension: &str) -> (Vec<&'s str>, bool) {
    let explicit = map
        .declared_dependencies
        .iter()
        .find(|(name, _)| name == extension)
        .and_then(|(_, set)| set.as_ref());
    let parents = map
        .source_sets
        .iter()
        .filter(|s| {
            s.kind == SourceSetKind::Configuration
                && explicit.is_none_or(|deps| deps.contains(&s.name))
        })
        .map(|s| s.name.as_str())
        .collect();
    (parents, explicit.is_some())
}

pub struct Draft<'a> {
    pub at: QualifiedAddress,
    pub if_rev: &'a str,
    pub text: &'a str,
}

fn prepare_drafts(
    drafts: BTreeMap<String, Draft<'_>>,
    sources: &Sources<'_, '_>,
    evidence: &mut Evidence,
) -> Result<(), ViewError> {
    // Check even unreferenced modules up front. Optional links may turn a
    // lookup failure into partial coverage, but never a failed precondition.
    let mut checked = Vec::new();
    for (key, draft) in drafts {
        let reader = sources
            .get(draft.at.source_set())
            .ok_or_else(|| {
                ViewError::detailed(RefusalDetail::ProviderAbsent, "draft source unavailable")
            })?
            .reader;
        let snapshot = reader.snapshot(&draft.at)?;
        let cap = reader
            .profile
            .module_capability(&draft.at)
            .ok_or_else(|| invalid("expected a module address"))?;
        reader.verify_module_owner(&draft.at, cap, &snapshot)?;
        let address = module_source_address(&draft.at, cap)?;
        let saved = reader.read.module_source(&address)?;
        if module_text_revision(saved.as_deref().unwrap_or_default().as_bytes()) != draft.if_rev {
            return Err(ViewError::new(
                RefusalCode::StaleRevision,
                "draft requires the current saved module Body revision",
            ));
        }
        checked.push((key, draft, reader, cap, snapshot));
    }
    for (key, draft, reader, cap, snapshot) in checked {
        reader.read_checkpoint()?;
        let projection =
            reader.project_module_text(&draft.at, cap, &snapshot, Some(draft.text), |_| {
                // The saved Body is not the failing text and cannot diagnose it.
                reader
                    .read_checkpoint()
                    .err()
                    .unwrap_or_else(|| invalid("cannot resolve the structure of the draft module"))
            })?;
        let rev = module_text_revision(draft.text.as_bytes());
        evidence.observe(b"Relations.draft");
        evidence.observe(&key);
        evidence.observe(draft.if_rev);
        evidence.observe(&rev);
        evidence.drafts.insert(
            key,
            Module {
                at: draft.at,
                projection,
                rev,
            },
        );
    }
    Ok(())
}

pub fn collect(
    owner: &QualifiedAddress,
    drafts: BTreeMap<String, Draft<'_>>,
    readers: &[LogicalViewReadAuthority<'_>],
    map: &ProjectSourceMap,
) -> Result<Relations, ViewError> {
    let last = owner
        .segments()
        .last()
        .ok_or_else(|| invalid("missing relation owner"))?;
    let selected = if last.kind() == NodeKind::Method {
        if last.name().is_none() || owner.segments().len() < 2 {
            return Err(invalid("expected a named method"));
        }
        Some(owner.to_string())
    } else {
        None
    };
    let module_at = if selected.is_some() {
        owner.prefix(owner.segments().len() - 1)
    } else {
        owner.clone()
    };
    let mut evidence = Evidence {
        complete: true,
        ..Evidence::default()
    };
    evidence.observe(owner.to_string());
    if let Some(stamp) = map.declaration_revision {
        evidence.observe(stamp);
    }
    let mut sources = BTreeMap::new();
    for declared in map.source_sets.iter().filter(|s| {
        matches!(
            s.kind,
            SourceSetKind::Extension | SourceSetKind::Configuration
        )
    }) {
        evidence.observe(&declared.name);
        evidence.observe([declared.kind.stable_discriminant()]);
        let Some(reader) = readers
            .iter()
            .find(|r| r.read.source_set() == declared.name)
        else {
            evidence.complete = false;
            continue;
        };
        match Source::load(reader, &mut evidence) {
            Ok(source) => {
                sources.insert(declared.name.as_str(), source);
            }
            Err(err) if declared.name == owner.source_set() => return Err(err),
            Err(_) => evidence.complete = false,
        }
    }
    let source = sources
        .get(owner.source_set())
        .ok_or_else(|| invalid("Relations requires a configuration or extension"))?;
    prepare_drafts(drafts, &sources, &mut evidence)?;
    let current = source.module(&module_at, &mut evidence)?;
    if let Some(at) = &selected {
        match current.unique(last.name().unwrap_or_default()) {
            Some(method) if &method.at == at => {}
            _ => {
                return Err(ViewError::new(
                    RefusalCode::NotFound,
                    "method is missing or ambiguous",
                ))
            }
        }
    }
    find_hooks(
        &sources,
        map,
        source,
        &current,
        selected.as_deref(),
        &mut evidence,
    )?;
    subscriptions::collect(
        &sources,
        map,
        source,
        &current,
        selected.as_deref(),
        &mut evidence,
    )?;
    for source in sources.values() {
        source.reader.read_checkpoint()?;
    }
    Ok(evidence.finish())
}

type Sources<'s, 'a> = BTreeMap<&'s str, Source<'s, 'a>>;

fn find_hooks(
    sources: &Sources<'_, '_>,
    map: &ProjectSourceMap,
    source: &Source<'_, '_>,
    current: &Module,
    selected: Option<&str>,
    evidence: &mut Evidence,
) -> Result<(), ViewError> {
    let from_extension = source.kind() == SourceSetKind::Extension;
    let has_hook = current
        .projection
        .methods()
        .iter()
        .any(|m| m.extension.is_some() && selected.is_none_or(|at| m.at == at));
    if from_extension && !has_hook {
        return Ok(());
    }
    visit_counterparts(
        sources,
        map,
        source,
        &current.at,
        evidence,
        |other, address, evidence| {
            let Ok(module) = other.module(&address, evidence) else {
                evidence.complete = false;
                return;
            };
            if from_extension {
                hooks(&module, current, selected, evidence)
            } else {
                hooks(current, &module, selected, evidence)
            }
        },
    )
}

// Resolve the adopted owner independently of the method list. A manual
// draft may remove the last hook or contain a temporarily broken directive.
fn visit_counterparts(
    sources: &Sources<'_, '_>,
    map: &ProjectSourceMap,
    source: &Source<'_, '_>,
    current: &QualifiedAddress,
    evidence: &mut Evidence,
    mut visit: impl FnMut(&Source<'_, '_>, QualifiedAddress, &mut Evidence),
) -> Result<(), ViewError> {
    let from_extension = source.kind() == SourceSetKind::Extension;
    let root = &current.segments()[0];
    let kind = root.kind().as_str();
    let path = current.logical_path();
    let rest = path
        .strip_prefix(&current.prefix(1).logical_path())
        .unwrap_or_default();
    for ext in sources
        .values()
        .filter(|s| s.kind() == SourceSetKind::Extension)
    {
        if from_extension && source.name() != ext.name() {
            continue;
        }
        let (bases, explicit) = parents(map, ext.name());
        if !from_extension && !bases.contains(&source.name()) {
            continue;
        }
        let [base_name] = bases.as_slice() else {
            evidence.complete = false;
            continue;
        };
        let Some(base) = sources.get(base_name) else {
            evidence.complete = false;
            continue;
        };
        let mut owner_batch = None;
        let mut pairs = Vec::new();
        if root.kind() == NodeKind::Module {
            if !explicit {
                evidence.complete = false;
                continue;
            }
            pairs.push((path.clone(), path.clone()));
        } else {
            let mut ext_owners = Vec::new();
            for name in ext.names(kind) {
                if from_extension && root.name() != Some(name.as_str()) {
                    continue;
                }
                ext.reader.read_checkpoint()?;
                match ext.owner(kind, name, evidence) {
                    Some(info) if info.adopted => ext_owners.push((name, info)),
                    None => evidence.complete = false,
                    _ => {}
                }
            }
            if ext_owners.is_empty() {
                if from_extension {
                    evidence.complete = false;
                }
                continue;
            }
            // An unreadable registration could hide another instance of a UUID.
            // For explicit name mapping only the matching descriptors are needed.
            let need_ids = ext_owners.iter().any(|(_, info)| info.parent.is_some());
            let mut all_ids_known = true;
            let mut by_uuid = BTreeMap::<_, Vec<&str>>::new();
            let mut by_name = BTreeMap::<_, Vec<&str>>::new();
            let single_id = match ext_owners.as_slice() {
                [(_, owner)] if evidence.target_only && from_extension => owner.parent,
                _ => None,
            };
            if let Some(id) = single_id {
                let batch = owner_batch.insert(base.reader.read.descriptor_batch());
                if let Some(name) = base.unique_owner(kind, id, batch) {
                    by_uuid.insert(id, vec![name]);
                }
            } else {
                for name in base.names(kind) {
                    by_name.entry(name.to_lowercase()).or_default().push(name);
                    if need_ids {
                        base.reader.read_checkpoint()?;
                        if let Some(info) = base.owner(kind, name, evidence) {
                            by_uuid.entry(info.uuid).or_default().push(name);
                        } else {
                            all_ids_known = false;
                            evidence.complete = false;
                        }
                    }
                }
            }
            for (name, info) in ext_owners {
                let names = match info.parent {
                    Some(id) if all_ids_known => by_uuid.get(&id),
                    Some(_) => None,
                    None if ext.by_name && explicit => by_name.get(&name.to_lowercase()),
                    None => None,
                };
                let Some([parent]) = names.map(Vec::as_slice) else {
                    evidence.complete = false;
                    continue;
                };
                if !from_extension && root.name() != Some(*parent) {
                    continue;
                }
                if info.parent.is_none() && base.owner(kind, parent, evidence).is_none() {
                    evidence.complete = false;
                    continue;
                }
                let main_path = format!("{kind}.{parent}{rest}");
                let ext_path = format!("{kind}.{name}{rest}");
                // A nested form or command has its own identity. Prove it too.
                if current.segments().len() > 2 {
                    let child = &current.segments()[1];
                    let Some(child_name) = child.name() else {
                        evidence.complete = false;
                        continue;
                    };
                    let child_kind = child.kind().as_str();
                    let child_info = |set: &Source<'_, '_>, owner: &str, ev: &mut Evidence| {
                        let target = MetadataAddress::parse_logical(&format!(
                            "{kind}.{owner}.{child_kind}.{child_name}"
                        ))
                        .ok()?;
                        let xml = set.reader.read.metadata_descriptor(&target).ok()?;
                        ev.observe(&xml);
                        if let Some(inputs) = &mut ev.inputs {
                            inputs.descriptor(set, &target, &xml)?;
                        }
                        metadata_read_codec().module_owner(
                            &xml,
                            MetadataKind::parse(child_kind).ok()?,
                            child_name,
                        )
                    };
                    let Some(child_ext) = child_info(ext, name, evidence) else {
                        evidence.complete = false;
                        continue;
                    };
                    let Some(child_base) = child_info(base, parent, evidence) else {
                        evidence.complete = false;
                        continue;
                    };
                    if !child_ext.adopted
                        || !child_ext
                            .parent
                            .map_or(ext.by_name && explicit, |id| id == child_base.uuid)
                    {
                        evidence.complete = false;
                        continue;
                    }
                }
                pairs.push((main_path, ext_path));
            }
        }
        for (main_path, ext_path) in pairs {
            let at = if from_extension {
                format!("{}:{main_path}", base.name())
            } else {
                format!("{}:{ext_path}", ext.name())
            };
            let other = if from_extension { base } else { ext };
            let Ok(address) = QualifiedAddress::parse(&at) else {
                evidence.complete = false;
                continue;
            };
            visit(other, address, evidence);
        }
        // The visit reads the method through the source root. Its directory
        // must still be the one that proved the owner's UUID.
        if owner_batch.is_some_and(|batch| batch.validate().is_err()) {
            evidence.complete = false;
        }
    }
    Ok(())
}
