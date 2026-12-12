//! Symbols of BSL code in Unica's own model: where a name is declared, what it
//! is, where it is used and which methods call each other.
//!
//! The answer never names its provider. The module's own text answers for the
//! names it declares and for metadata it names (`Справочники.Валюты`); a
//! [`SymbolProvider`] answers for the rest. A provider reads saved files only,
//! so an edited buffer is answered from its own text, and anything a provider
//! still answers is marked [`Incompleteness::Stale`]: it describes the saved
//! revision, not the buffer.

use std::cell::RefCell;
use std::collections::HashMap;
use unica_bsl_parser::symbols::{
    same_name, LineIndex, LocalMethod, LocalSymbol, LocalSymbolKind, NamePath,
};
use unica_bsl_parser::ParsedModule;
use unica_work_control::cancellation::CancellationToken;

pub use unica_code_model::symbols::{
    Incompleteness, SymbolAnswer, SymbolInfo, SymbolKind, SymbolLocation, SymbolPosition,
    SymbolRange, SymbolRequestContext,
};

/// What a provider is asked about: a position in a saved module, or a name
/// when the buffer has moved positions away from the saved file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SymbolQuery {
    At {
        /// Source-root-relative, `/`-separated path of the saved module.
        path: String,
        position: SymbolPosition,
    },
    Named {
        name: String,
        /// The module the name is written in: a bare name is looked up there
        /// first, so another module's method of the same name is not taken.
        path: String,
    },
}

/// A place in a provider's terms: a file range, or a metadata node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderPlace {
    Code {
        path: String,
        range: SymbolRange,
    },
    /// `kind` is the canonical English metadata kind (`Catalog`); `member` an
    /// attribute, dimension or resource of the object.
    Metadata {
        kind: String,
        object: String,
        member: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub signature: Option<String>,
    pub return_type: Option<String>,
    pub definitions: Vec<ProviderPlace>,
    /// `false` when the provider's index is behind the sources or its lookup
    /// was capped.
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderPlaces {
    pub places: Vec<ProviderPlace>,
    /// `false` when the provider capped or could not finish its answer.
    pub complete: bool,
}

/// Why a provider gave no answer, in Unica's terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderFailure {
    /// Still indexing, or out of the time this request allowed.
    NotReady,
    Unavailable,
}

impl ProviderFailure {
    const fn reason(self) -> Incompleteness {
        match self {
            Self::NotReady => Incompleteness::ProviderNotReady,
            Self::Unavailable => Incompleteness::ProviderUnavailable,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallDirection {
    Incoming,
    Outgoing,
}

/// The replaceable source of symbols beyond a module's own text. It answers in
/// file paths and metadata names; the service turns them into Unica places.
pub trait SymbolProvider: Send + Sync {
    fn symbol(
        &self,
        query: &SymbolQuery,
        context: &SymbolRequestContext<'_>,
    ) -> Result<Option<ProviderSymbol>, ProviderFailure>;

    /// Every place that names the symbol, by a walk over the configuration.
    /// The editor's references do not call it: the walk is the slow first
    /// pass the background index of #2190 is to run instead, and the shipped
    /// analyzer session does not enable its `references` tool until then.
    fn references(
        &self,
        query: &SymbolQuery,
        context: &SymbolRequestContext<'_>,
    ) -> Result<ProviderPlaces, ProviderFailure>;

    /// The methods that call (`Incoming`) or are called by (`Outgoing`) the
    /// method the query names, each as the place of the other method's name.
    fn calls(
        &self,
        query: &SymbolQuery,
        direction: CallDirection,
        context: &SymbolRequestContext<'_>,
    ) -> Result<ProviderPlaces, ProviderFailure>;
}

/// Find the qualified address of a visible metadata object by kind and name.
pub type MetadataDefinitionLookup<'a> =
    dyn Fn(&str, &str) -> Result<Option<String>, Incompleteness> + 'a;

/// What the service needs from the source set: module addresses and texts,
/// and proof that a metadata node exists.
pub trait SymbolEnvironment {
    /// The module address of a source-root-relative file path.
    fn module_address(&self, path: &str) -> Option<String>;
    /// The address of a metadata node the source set declares: the object
    /// `kind.object`, or its field `member` of whatever field kind it is.
    fn metadata_address(&self, kind: &str, object: &str, member: Option<&str>) -> Option<String>;
    /// The saved text of the module at a logical address, for a common
    /// module named in code.
    fn module_text(&self, at: &str) -> Option<String>;
    /// What the module at a logical address belongs to, for the way other
    /// modules name its exports.
    fn module_owner(&self, at: &str) -> ModuleOwner;
    /// The saved text of the module at a source-root-relative path.
    fn module_source(&self, path: &str) -> Option<String>;
}

/// What a module belongs to, as far as other modules name its exports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleOwner {
    /// A common module: its exports are `Name.Method`, or bare when global.
    Common { name: String, global: bool },
    /// The manager module of an object: `Справочники.Name.Method`.
    Manager { kind: String, object: String },
    /// Any other module: its exports are reached through objects.
    Other,
}

/// The modules a name index lists for a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedModules {
    /// Source-root-relative paths of the modules that spell the name.
    pub paths: Vec<String>,
    /// `false` when the index left modules out (it reached its budget).
    pub complete: bool,
}

/// Which modules of the source set may spell a name: the name index.
pub trait NameLookup {
    /// The modules that spell `name` in any letter case, or `None` while the
    /// index is not built yet.
    fn modules_naming(&self, name: &str) -> Option<NamedModules>;
}

/// `Справочники.Валюты.Метод` with the cursor on the method: an export of
/// the catalog's manager module.
fn manager_method(path: &NamePath) -> Option<Target> {
    if !path.plain || path.cursor != 2 || path.segments.len() < 3 {
        return None;
    }
    let kind = unica_address::source_target::metadata_collection_kind(&path.segments[0].0)?;
    Some(Target::Manager {
        kind: kind.to_string(),
        object: path.segments[1].0.clone(),
        method: path.segments[2].0.clone(),
    })
}

/// The most threads one reference search parses candidate modules on; the
/// rest of the machine stays with the agent's calls.
// resource-limit: symbols.reference-parse-threads
// class: concurrency
// unit: count
// scope: request
// value: 8
// resource: Наибольшее число потоков, на которых один поиск ссылок разбирает модули-кандидаты.
// status: unproven
// origin: #2190
// problem: неизвестно
// on-reach: разбор идёт на меньшем числе потоков; остальные ядра остаются вызовам MCP
pub const MAX_REFERENCE_PARSE_THREADS: usize = 8;

/// The target's uses in each module text, the texts parsed in parallel.
fn uses_in<'a>(
    target: &Target,
    texts: impl Iterator<Item = &'a (String, String)>,
    cancellation: &CancellationToken,
) -> Vec<SymbolLocation> {
    let texts: Vec<_> = texts.collect();
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(MAX_REFERENCE_PARSE_THREADS);
    let chunk = texts.len().div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        texts
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    let mut found = Vec::new();
                    for (at, text) in part {
                        if cancellation.is_cancelled() {
                            break;
                        }
                        let module = unica_bsl_parser::parse(text);
                        let index = LineIndex::new(text);
                        found.extend(target.uses(&module).into_iter().map(|bytes| {
                            SymbolLocation {
                                at: at.clone(),
                                range: Some(range(&index, bytes)),
                            }
                        }));
                    }
                    found
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .flat_map(|handle| handle.join().unwrap_or_default())
            .collect()
    })
}

/// What other modules call a symbol by, for finding its uses there.
enum Target {
    /// `module.method`, or a bare `method` when the module is global.
    Common {
        module: String,
        method: String,
        global: bool,
    },
    /// `Справочники.object.method` and the like.
    Manager {
        kind: String,
        object: String,
        method: String,
    },
    /// `Справочники.object`, or a common module's own name.
    Metadata { kind: String, object: String },
}

impl Target {
    /// The modules that may use the target: those spelling every name a use
    /// must spell. `None` while the index is not built.
    fn candidates(&self, names: &dyn NameLookup) -> Option<NamedModules> {
        let mut named = names.modules_naming(self.name())?;
        let also = match self {
            Self::Common {
                module,
                global: false,
                ..
            } => Some(module),
            Self::Manager { object, .. } => Some(object),
            _ => None,
        };
        if let Some(also) = also {
            let spelling = names.modules_naming(also)?;
            named.complete &= spelling.complete;
            let spelling: std::collections::HashSet<String> = spelling.paths.into_iter().collect();
            named.paths.retain(|path| spelling.contains(path));
        }
        Some(named)
    }

    fn receiver(&self) -> Option<DefinitionModule<'_>> {
        match self {
            Self::Common { module, .. } => Some(DefinitionModule::Common {
                name: module,
                local_address: None,
            }),
            Self::Manager { kind, object, .. } => Some(DefinitionModule::Manager { kind, object }),
            Self::Metadata { kind, object } if kind == "CommonModule" => {
                Some(DefinitionModule::Common {
                    name: object,
                    local_address: None,
                })
            }
            Self::Metadata { .. } => None,
        }
    }

    /// The name every use spells: the last segment.
    fn name(&self) -> &str {
        match self {
            Self::Common { method, .. } | Self::Manager { method, .. } => method,
            Self::Metadata { object, .. } => object,
        }
    }

    /// The range of this target's name in each path that names it.
    fn uses(&self, module: &ParsedModule<'_>) -> Vec<std::ops::Range<usize>> {
        let collection = |raw: &str, kind: &str| {
            unica_address::source_target::metadata_collection_kind(raw) == Some(kind)
        };
        module
            .paths_naming(&unica_bsl_parser::symbols::name_key(self.name()))
            .into_iter()
            .filter(|path| path.plain || path.cursor == 0)
            .filter(|path| {
                let segment = |at: usize| path.segments.get(at).map(|(name, _)| name.as_str());
                match self {
                    Self::Common {
                        module: name,
                        global,
                        ..
                    } => match path.cursor {
                        1 => segment(0).is_some_and(|head| same_name(head, name)),
                        0 => {
                            *global
                                && path.is_call
                                && module
                                    .local_definition(
                                        &path.segments[0].0,
                                        path.segments[0].1.start,
                                        true,
                                    )
                                    .is_none()
                        }
                        _ => false,
                    },
                    Self::Manager { kind, object, .. } => {
                        path.cursor == 2
                            && segment(0).is_some_and(|head| collection(head, kind))
                            && segment(1).is_some_and(|name| same_name(name, object))
                    }
                    Self::Metadata { kind, .. } if kind == "CommonModule" => {
                        path.cursor == 0
                            && path.plain
                            && path.segments.len() >= 2
                            && module
                                .local_definition(
                                    &path.segments[0].0,
                                    path.segments[0].1.start,
                                    false,
                                )
                                .is_none()
                    }
                    Self::Metadata { kind, .. } => {
                        path.cursor == 1 && segment(0).is_some_and(|head| collection(head, kind))
                    }
                }
            })
            .map(|path| path.segments[path.cursor].1.clone())
            .collect()
    }
}

/// A matching name in a different source set must resolve to the same owner.
fn visible_buffer_uses(
    target: &Target,
    asked_at: &str,
    declaration_at: Option<&str>,
    buffers: &[(String, String)],
    read_module: Option<&ReferenceModuleRead<'_>>,
    context: &SymbolRequestContext<'_>,
    reasons: &mut Vec<Incompleteness>,
) -> Vec<SymbolLocation> {
    let mut locations = Vec::new();
    let open = buffers.iter().filter(|(at, _)| at != asked_at);
    let asked_set = asked_at.split_once(':').map(|(set, _)| set);
    let mut visible_sets = HashMap::new();
    for place in uses_in(target, open, context.cancellation) {
        let set = place.at.split_once(':').map(|(set, _)| set);
        if set != asked_set {
            let visible = visible_sets
                .entry(set.map(str::to_owned))
                .or_insert_with(|| {
                    let Some(receiver) = target.receiver() else {
                        return false;
                    };
                    match read_module.map(|read| read(&place.at, receiver)) {
                        Some(Ok(Some((at, _)))) => Some(at.as_str()) == declaration_at,
                        Some(Err(reason)) => {
                            if !reasons.contains(&reason) {
                                reasons.push(reason);
                            }
                            false
                        }
                        _ => false,
                    }
                });
            if !*visible {
                continue;
            }
        }
        locations.push(place);
    }
    locations
}

/// The module a request is made in.
pub struct SymbolDocument<'a> {
    /// Logical address of the module.
    pub at: &'a str,
    /// Source-root-relative path of the saved module.
    pub path: &'a str,
    /// The text being edited.
    pub text: &'a str,
    /// The saved text of the module.
    pub saved: &'a str,
}

impl SymbolDocument<'_> {
    fn is_saved(&self) -> bool {
        self.text.trim_start_matches('\u{feff}') == self.saved.trim_start_matches('\u{feff}')
    }
}

/// The answer for an edited buffer whose name the provider cannot be asked
/// about: what the buffer alone tells, marked stale.
fn unasked<T>(value: T) -> SymbolAnswer<T> {
    SymbolAnswer::partial(value, vec![Incompleteness::Stale])
}

/// What a position names, as far as the module's own text tells.
enum Resolved {
    Local(LocalSymbol),
    /// A metadata object: its location, name and kind.
    Metadata(SymbolLocation, String, &'static str),
    /// An exported method: its location and name.
    ExportedMethod(SymbolLocation, String),
    Unknown(NamePath),
}

/// The exports of a module named in code.
struct ModuleExports {
    text: String,
    methods: Vec<LocalMethod>,
}

/// The receiver of a qualified call whose export an editor can look up.
#[derive(Debug, Clone, Copy)]
pub enum DefinitionModule<'a> {
    Common {
        name: &'a str,
        local_address: Option<&'a str>,
    },
    Manager {
        kind: &'a str,
        object: &'a str,
    },
}

/// Reads the canonical address and current text of one visible module.
pub type DefinitionModuleRead<'a> =
    dyn Fn(DefinitionModule<'_>) -> Result<Option<(String, String)>, Incompleteness> + 'a;

/// Resolves a module from the source set of a potential reference.
pub type ReferenceModuleRead<'a> =
    dyn Fn(&str, DefinitionModule<'_>) -> Result<Option<(String, String)>, Incompleteness> + 'a;

/// Finds a visible common module in the dependencies of the current source set.
pub type DependencyCommonModule<'a> =
    dyn Fn(&str) -> Result<Option<(String, String)>, Incompleteness> + 'a;

enum DefinitionSources<'a> {
    Saved(&'a DependencyCommonModule<'a>),
    Editor(&'a DefinitionModuleRead<'a>),
}

impl ModuleExports {
    fn parse(text: String) -> Self {
        let methods = unica_bsl_parser::parse(&text).local_methods();
        Self { text, methods }
    }

    fn exported_method(&self, at: &str, name: &str) -> Option<SymbolLocation> {
        let method = self
            .methods
            .iter()
            .find(|method| method.is_export && same_name(&method.name, name))?;
        Some(SymbolLocation {
            at: at.to_owned(),
            range: Some(range(
                &LineIndex::new(&self.text),
                method.name_range.clone(),
            )),
        })
    }
}

pub struct SymbolService<'a> {
    provider: Option<&'a dyn SymbolProvider>,
    environment: &'a dyn SymbolEnvironment,
    names: Option<&'a dyn NameLookup>,
    common_modules: RefCell<HashMap<String, Option<ModuleExports>>>,
}

/// One request's parsed module and its line index.
struct Request<'d, 't> {
    document: &'d SymbolDocument<'t>,
    module: ParsedModule<'t>,
    index: LineIndex<'t>,
    offset: usize,
    position: SymbolPosition,
}

impl<'d, 't> Request<'d, 't> {
    fn new(document: &'d SymbolDocument<'t>, position: SymbolPosition) -> Self {
        let index = LineIndex::new(document.text);
        let offset = index.offset(position.line, position.column);
        Self {
            document,
            module: unica_bsl_parser::parse(document.text),
            index,
            offset,
            position,
        }
    }

    fn location(&self, bytes: std::ops::Range<usize>) -> SymbolLocation {
        SymbolLocation {
            at: self.document.at.to_string(),
            range: Some(range(&self.index, bytes)),
        }
    }
}

impl<'a> SymbolService<'a> {
    pub fn new(
        provider: Option<&'a dyn SymbolProvider>,
        environment: &'a dyn SymbolEnvironment,
    ) -> Self {
        Self {
            provider,
            environment,
            names: None,
            common_modules: RefCell::new(HashMap::new()),
        }
    }

    /// Answers references in other modules from the source set's name index.
    pub fn with_names(mut self, names: &'a dyn NameLookup) -> Self {
        self.names = Some(names);
        self
    }

    fn resolve(&self, request: &Request<'_, '_>) -> Option<Resolved> {
        self.resolve_with_modules(request, |module, method| match module {
            DefinitionModule::Common {
                local_address: Some(at),
                ..
            } => self.common_method(at, method),
            _ => None,
        })
    }

    fn resolve_with_modules(
        &self,
        request: &Request<'_, '_>,
        visible_method: impl FnOnce(DefinitionModule<'_>, &str) -> Option<SymbolLocation>,
    ) -> Option<Resolved> {
        let path = request.module.name_path_at(request.offset)?;
        if !path.plain {
            return Some(Resolved::Unknown(path));
        }
        let (head, _) = &path.segments[0];
        if path.cursor == 0 {
            let is_call = path.is_call && path.segments.len() == 1;
            if let Some(local) = request
                .module
                .local_definition(head, request.offset, is_call)
            {
                return Some(Resolved::Local(local));
            }
        }
        if path.cursor > 0
            && crate::completion::has_variable_binding(&request.module, request.offset, head)
        {
            return Some(Resolved::Unknown(path));
        }
        if let Some(kind) = unica_address::source_target::metadata_collection_kind(head) {
            if path.cursor == 0 {
                return None;
            }
            if path.cursor == 1 {
                let object = &path.segments[1].0;
                if let Some(at) = self.environment.metadata_address(kind, object, None) {
                    return Some(Resolved::Metadata(
                        SymbolLocation { at, range: None },
                        object.clone(),
                        kind,
                    ));
                }
            }
            if path.cursor == 2 && path.segments.len() == 3 && path.is_call {
                let object = &path.segments[1].0;
                let method = &path.segments[2].0;
                if let Some(location) =
                    visible_method(DefinitionModule::Manager { kind, object }, method)
                {
                    return Some(Resolved::ExportedMethod(location, method.clone()));
                }
            }
            return Some(Resolved::Unknown(path));
        }
        if path.segments.len() >= 2 && path.cursor <= 1 {
            let local = self
                .environment
                .metadata_address("CommonModule", head, None);
            if path.cursor == 0 {
                if let Some(at) = local {
                    return Some(Resolved::Metadata(
                        SymbolLocation { at, range: None },
                        head.clone(),
                        "CommonModule",
                    ));
                }
            } else if local.is_some() || (path.segments.len() == 2 && path.is_call) {
                let module = DefinitionModule::Common {
                    name: head,
                    local_address: local.as_deref(),
                };
                let method = &path.segments[1].0;
                if let Some(location) = visible_method(module, method) {
                    return Some(Resolved::ExportedMethod(location, method.clone()));
                }
            }
        }
        Some(Resolved::Unknown(path))
    }

    /// An exported method of a common module, by the module's saved text.
    fn common_method(&self, module_at: &str, name: &str) -> Option<SymbolLocation> {
        let mut modules = self.common_modules.borrow_mut();
        modules
            .entry(module_at.to_string())
            .or_insert_with(|| {
                self.environment
                    .module_text(module_at)
                    .map(ModuleExports::parse)
            })
            .as_ref()?
            .exported_method(module_at, name)
    }

    /// The provider query for the name under the position. A saved module is
    /// asked by position. In an edited buffer a name the module declares is
    /// asked at its declaration in the saved text, and any other by name.
    /// A name declared only in the buffer has no query: the provider has not
    /// seen it.
    fn query(&self, request: &Request<'_, '_>, resolved: &Resolved) -> Option<SymbolQuery> {
        let document = request.document;
        if document.is_saved() {
            return Some(SymbolQuery::At {
                path: document.path.to_string(),
                position: request.position,
            });
        }
        if let Resolved::Local(local) = resolved {
            let saved = unica_bsl_parser::parse(document.saved);
            let declared = match local.kind {
                LocalSymbolKind::Method => saved
                    .local_methods()
                    .into_iter()
                    .find(|method| same_name(&method.name, &local.name))
                    .map(|method| method.name_range),
                LocalSymbolKind::ModuleVariable => saved
                    .local_definition(&local.name, 0, false)
                    .filter(|symbol| symbol.kind == LocalSymbolKind::ModuleVariable)
                    .map(|symbol| symbol.range),
                _ => None,
            }?;
            let (line, column) = LineIndex::new(document.saved).position(declared.start);
            return Some(SymbolQuery::At {
                path: document.path.to_string(),
                position: SymbolPosition { line, column },
            });
        }
        let path = match resolved {
            Resolved::Unknown(path) => path.clone(),
            _ => request.module.name_path_at(request.offset)?,
        };
        let head = &path.segments.first()?.0;
        // A name-only query over the saved source cannot distinguish an edited
        // local receiver from an identically named metadata namespace.
        if path.cursor > 0
            && crate::completion::has_variable_binding(&request.module, request.offset, head)
            && (unica_address::source_target::metadata_collection_kind(head).is_some()
                || self
                    .environment
                    .metadata_address("CommonModule", head, None)
                    .is_some())
        {
            return None;
        }
        Some(SymbolQuery::Named {
            name: path.segments[..=path.cursor]
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>()
                .join("."),
            path: document.path.to_string(),
        })
    }

    fn place(&self, place: &ProviderPlace) -> Option<SymbolLocation> {
        match place {
            ProviderPlace::Code { path, range } => Some(SymbolLocation {
                at: self.environment.module_address(path)?,
                range: Some(*range),
            }),
            ProviderPlace::Metadata {
                kind,
                object,
                member,
            } => Some(SymbolLocation {
                at: self
                    .environment
                    .metadata_address(kind, object, member.as_deref())?,
                range: None,
            }),
        }
    }

    fn places(
        &self,
        places: &[ProviderPlace],
        reasons: &mut Vec<Incompleteness>,
    ) -> Vec<SymbolLocation> {
        let mut unaddressable = 0;
        let locations = places
            .iter()
            .filter_map(|place| {
                let location = self.place(place);
                unaddressable += usize::from(location.is_none());
                location
            })
            .collect();
        if unaddressable > 0 {
            reasons.push(Incompleteness::Unaddressable(unaddressable));
        }
        locations
    }

    fn ask<T>(
        &self,
        request: &Request<'_, '_>,
        ask: impl FnOnce(&dyn SymbolProvider) -> Result<T, ProviderFailure>,
    ) -> (Option<T>, Vec<Incompleteness>) {
        let Some(provider) = self.provider else {
            return (None, vec![Incompleteness::ProviderUnavailable]);
        };
        let stale = if request.document.is_saved() {
            Vec::new()
        } else {
            vec![Incompleteness::Stale]
        };
        match ask(provider) {
            Ok(value) => (Some(value), stale),
            Err(failure) => (None, vec![failure.reason()]),
        }
    }

    /// Provider places joined to `locations`. Where the module's own text has
    /// already answered for this module, the provider's places in it are not
    /// repeated: the buffer may have moved them.
    fn join(
        &self,
        answer: Option<ProviderPlaces>,
        reasons: &mut Vec<Incompleteness>,
        locations: &mut Vec<SymbolLocation>,
        own_module: Option<&str>,
    ) {
        let Some(answer) = answer else {
            return;
        };
        if !answer.complete {
            reasons.push(Incompleteness::Capped);
        }
        for location in self.places(&answer.places, reasons) {
            if Some(location.at.as_str()) != own_module && !locations.contains(&location) {
                locations.push(location);
            }
        }
    }

    /// Where the name under `position` is declared.
    pub fn definition(
        &self,
        document: &SymbolDocument<'_>,
        position: SymbolPosition,
        context: &SymbolRequestContext<'_>,
    ) -> SymbolAnswer<Vec<SymbolLocation>> {
        self.definition_with_dependencies(document, position, context, &|_| Ok(None))
    }

    /// Also resolves qualified calls to exported methods in visible dependencies.
    pub fn definition_with_dependencies(
        &self,
        document: &SymbolDocument<'_>,
        position: SymbolPosition,
        context: &SymbolRequestContext<'_>,
        dependency_module: &DependencyCommonModule<'_>,
    ) -> SymbolAnswer<Vec<SymbolLocation>> {
        self.definition_from(
            document,
            position,
            context,
            DefinitionSources::Saved(dependency_module),
        )
    }

    /// Resolves qualified calls using the target module visible to this editor.
    pub fn definition_with_modules(
        &self,
        document: &SymbolDocument<'_>,
        position: SymbolPosition,
        context: &SymbolRequestContext<'_>,
        read_module: &DefinitionModuleRead<'_>,
    ) -> SymbolAnswer<Vec<SymbolLocation>> {
        self.definition_from(
            document,
            position,
            context,
            DefinitionSources::Editor(read_module),
        )
    }

    /// Resolves a metadata object under the cursor in BSL or in a query table source.
    pub fn metadata_definition(
        &self,
        document: &SymbolDocument<'_>,
        position: SymbolPosition,
        find: &MetadataDefinitionLookup<'_>,
    ) -> Option<SymbolAnswer<Vec<SymbolLocation>>> {
        let request = Request::new(document, position);
        let (kind, name) = match request.module.name_path_at(request.offset) {
            Some(path) => {
                let head = &path.segments.first()?.0;
                if !path.plain
                    || path.cursor != 1
                    || crate::completion::has_variable_binding(
                        &request.module,
                        request.offset,
                        head,
                    )
                {
                    return None;
                }
                let kind = unica_address::source_target::metadata_collection_kind(head)?;
                (kind.to_owned(), path.segments[1].0.clone())
            }
            None => {
                let (spelling, name) = request.module.query_table_at(request.offset)?;
                let kind = unica_address::source_target::metadata_manager_kinds().find(|kind| {
                    unica_address::source_target::metadata_address_kind_spellings(kind).is_some_and(
                        |spellings| spellings.iter().any(|alias| same_name(alias, &spelling)),
                    )
                })?;
                (kind.to_owned(), name)
            }
        };
        Some(match find(&kind, &name) {
            Ok(Some(at)) => SymbolAnswer::complete(vec![SymbolLocation { at, range: None }]),
            Ok(None) => return None,
            Err(reason) => SymbolAnswer::partial(Vec::new(), vec![reason]),
        })
    }

    fn definition_from(
        &self,
        document: &SymbolDocument<'_>,
        position: SymbolPosition,
        context: &SymbolRequestContext<'_>,
        sources: DefinitionSources<'_>,
    ) -> SymbolAnswer<Vec<SymbolLocation>> {
        if context.cancellation.is_cancelled() {
            return SymbolAnswer::partial(Vec::new(), vec![Incompleteness::ProviderNotReady]);
        }
        let request = Request::new(document, position);
        let mut dependency_gap = None;
        let mut checked_module = Ok(None);
        let resolved = self.resolve_with_modules(&request, |module, method| {
            let result = match sources {
                DefinitionSources::Editor(read) => read(module),
                DefinitionSources::Saved(dependency) => match module {
                    DefinitionModule::Common {
                        local_address: Some(at),
                        ..
                    } => return self.common_method(at, method),
                    DefinitionModule::Common { name, .. } => dependency(name),
                    DefinitionModule::Manager { .. } => return None,
                },
            };
            match result {
                Ok(Some((at, text))) => {
                    let location = ModuleExports::parse(text).exported_method(&at, method);
                    if matches!(sources, DefinitionSources::Editor(_)) {
                        checked_module = Ok(Some(at));
                    }
                    location
                }
                Ok(None) => None,
                Err(gap) => {
                    match module {
                        DefinitionModule::Common {
                            local_address: None,
                            ..
                        } => dependency_gap = Some(gap),
                        _ => checked_module = Err(gap),
                    }
                    None
                }
            }
        });
        let checked_module = match checked_module {
            Ok(module) => module,
            Err(reason) => return SymbolAnswer::partial(Vec::new(), vec![reason]),
        };
        match resolved {
            None => SymbolAnswer::complete(Vec::new()),
            Some(Resolved::Local(local)) => {
                SymbolAnswer::complete(vec![request.location(local.range)])
            }
            Some(Resolved::Metadata(location, ..))
            | Some(Resolved::ExportedMethod(location, _)) => SymbolAnswer::complete(vec![location]),
            Some(unknown @ Resolved::Unknown(_)) => {
                let Some(query) = self.query(&request, &unknown) else {
                    return unasked(Vec::new());
                };
                let (symbol, mut reasons) =
                    self.ask(&request, |provider| provider.symbol(&query, context));
                let mut locations = symbol
                    .flatten()
                    .map(|symbol| {
                        if !symbol.complete {
                            reasons.push(Incompleteness::Capped);
                        }
                        self.places(&symbol.definitions, &mut reasons)
                    })
                    .unwrap_or_default();
                // The provider knows the saved module. Its old range cannot
                // locate an export absent from the text we just checked.
                locations.retain(|place| Some(&place.at) != checked_module.as_ref());
                reasons.extend(dependency_gap);
                SymbolAnswer::partial(locations, reasons)
            }
        }
    }

    /// What the name under `position` is.
    pub fn hover(
        &self,
        document: &SymbolDocument<'_>,
        position: SymbolPosition,
        context: &SymbolRequestContext<'_>,
    ) -> SymbolAnswer<Option<SymbolInfo>> {
        if context.cancellation.is_cancelled() {
            return SymbolAnswer::partial(None, vec![Incompleteness::ProviderNotReady]);
        }
        let request = Request::new(document, position);
        let info = |name, kind, location| SymbolInfo {
            name,
            kind,
            signature: None,
            return_type: None,
            location: Some(location),
        };
        match self.resolve(&request) {
            None => SymbolAnswer::complete(None),
            Some(Resolved::Local(local)) => {
                let kind = match local.kind {
                    LocalSymbolKind::Method => SymbolKind::Method,
                    LocalSymbolKind::Parameter => SymbolKind::Parameter,
                    LocalSymbolKind::Variable | LocalSymbolKind::ModuleVariable => {
                        SymbolKind::Variable
                    }
                };
                let location = request.location(local.range.clone());
                SymbolAnswer::complete(Some(info(local.name, kind, location)))
            }
            Some(Resolved::Metadata(location, name, _)) => {
                SymbolAnswer::complete(Some(info(name, SymbolKind::Metadata, location)))
            }
            Some(Resolved::ExportedMethod(location, name)) => {
                SymbolAnswer::complete(Some(info(name, SymbolKind::Method, location)))
            }
            Some(unknown @ Resolved::Unknown(_)) => {
                let Some(query) = self.query(&request, &unknown) else {
                    return unasked(None);
                };
                let (symbol, mut reasons) =
                    self.ask(&request, |provider| provider.symbol(&query, context));
                let info = symbol.flatten().map(|symbol| {
                    if !symbol.complete {
                        reasons.push(Incompleteness::Capped);
                    }
                    let location = self
                        .places(&symbol.definitions, &mut reasons)
                        .into_iter()
                        .next();
                    SymbolInfo {
                        name: symbol.name,
                        kind: symbol.kind,
                        signature: symbol.signature,
                        return_type: symbol.return_type,
                        location,
                    }
                });
                SymbolAnswer::partial(info, reasons)
            }
        }
    }

    /// Every place that names the symbol under `position`, its declaration
    /// included. A parameter or local variable is answered from the module
    /// alone. A symbol other modules name is looked for in the modules the
    /// name index says spell its name, each parsed and its paths resolved;
    /// the provider is never asked, since its walk reads the whole corpus.
    pub fn references(
        &self,
        document: &SymbolDocument<'_>,
        position: SymbolPosition,
        context: &SymbolRequestContext<'_>,
    ) -> SymbolAnswer<Vec<SymbolLocation>> {
        self.references_with_buffers(document, position, context, &[], true, None)
    }

    /// Searches the editor's current module texts alongside indexed saved modules.
    /// Buffer keys are canonical module addresses visible to this session.
    pub fn references_with_buffers(
        &self,
        document: &SymbolDocument<'_>,
        position: SymbolPosition,
        context: &SymbolRequestContext<'_>,
        buffers: &[(String, String)],
        include_declaration: bool,
        read_module: Option<&ReferenceModuleRead<'_>>,
    ) -> SymbolAnswer<Vec<SymbolLocation>> {
        if context.cancellation.is_cancelled() {
            return SymbolAnswer::partial(Vec::new(), vec![Incompleteness::ProviderNotReady]);
        }
        let request = Request::new(document, position);
        let mut locations = Vec::new();
        let mut receiver = None;
        let mut gap = None;
        let resolved = match read_module {
            None => self.resolve(&request),
            Some(read) => self.resolve_with_modules(&request, |module, method| {
                match read(document.at, module) {
                    Ok(Some((at, text))) => {
                        let parsed = unica_bsl_parser::parse(&text);
                        let local = parsed.local_definition(method, 0, true)?;
                        if !parsed.is_exported(&local) {
                            return None;
                        }
                        let index = LineIndex::new(&text);
                        let place = |bytes| SymbolLocation {
                            at: at.clone(),
                            range: Some(range(&index, bytes)),
                        };
                        locations.extend(
                            parsed
                                .local_references(&local)
                                .into_iter()
                                .filter(|bytes| include_declaration || bytes != &local.range)
                                .map(place),
                        );
                        receiver = Some(match module {
                            DefinitionModule::Common { name, .. } => Target::Common {
                                module: name.to_owned(),
                                method: method.to_owned(),
                                global: false,
                            },
                            DefinitionModule::Manager { kind, object } => Target::Manager {
                                kind: kind.to_owned(),
                                object: object.to_owned(),
                                method: method.to_owned(),
                            },
                        });
                        Some(place(local.range))
                    }
                    Ok(None) => None,
                    Err(reason) => {
                        gap = Some(reason);
                        None
                    }
                }
            }),
        };
        if let Some(reason) = gap {
            return SymbolAnswer::partial(Vec::new(), vec![reason]);
        }
        let Some(resolved) = resolved else {
            return SymbolAnswer::complete(Vec::new());
        };
        let mut reasons = Vec::new();
        let target = match &resolved {
            Resolved::Local(local) => {
                locations.extend(
                    request
                        .module
                        .local_references(local)
                        .into_iter()
                        .filter(|range| include_declaration || range != &local.range)
                        .map(|range| request.location(range)),
                );
                if matches!(
                    local.kind,
                    LocalSymbolKind::Parameter | LocalSymbolKind::Variable
                ) || !request.module.is_exported(local)
                {
                    return SymbolAnswer::complete(locations);
                }
                match (local.kind, self.environment.module_owner(document.at)) {
                    (LocalSymbolKind::Method, ModuleOwner::Common { name, global }) => {
                        Target::Common {
                            module: name,
                            method: local.name.clone(),
                            global,
                        }
                    }
                    (LocalSymbolKind::Method, ModuleOwner::Manager { kind, object }) => {
                        Target::Manager {
                            kind,
                            object,
                            method: local.name.clone(),
                        }
                    }
                    _ => {
                        return SymbolAnswer::partial(
                            locations,
                            vec![Incompleteness::UntypedReferences],
                        )
                    }
                }
            }
            Resolved::Metadata(_, object, kind) => Target::Metadata {
                kind: (*kind).to_string(),
                object: object.clone(),
            },
            Resolved::ExportedMethod(location, method) => {
                match self.environment.module_owner(&location.at) {
                    ModuleOwner::Common { name, global } => Target::Common {
                        module: name,
                        method: method.clone(),
                        global,
                    },
                    ModuleOwner::Manager { kind, object } => Target::Manager {
                        kind,
                        object,
                        method: method.clone(),
                    },
                    _ => {
                        if let Some(receiver) = receiver {
                            reasons.push(Incompleteness::OtherModules);
                            receiver
                        } else {
                            return SymbolAnswer::partial(
                                locations,
                                vec![Incompleteness::OtherModules],
                            );
                        }
                    }
                }
            }
            Resolved::Unknown(path) => match manager_method(path).filter(|_| read_module.is_none())
            {
                Some(target) => target,
                None => {
                    return SymbolAnswer::partial(Vec::new(), vec![Incompleteness::OtherModules])
                }
            },
        };
        for range in target.uses(&request.module) {
            let location = request.location(range);
            if !locations.contains(&location) {
                locations.push(location);
            }
        }
        let declaration_at = match &resolved {
            Resolved::Local(_) => Some(document.at),
            Resolved::ExportedMethod(location, _) | Resolved::Metadata(location, ..) => {
                Some(location.at.as_str())
            }
            Resolved::Unknown(_) => None,
        };
        locations.extend(visible_buffer_uses(
            &target,
            document.at,
            declaration_at,
            buffers,
            read_module,
            context,
            &mut reasons,
        ));
        let Some(names) = self.names else {
            return SymbolAnswer::partial(locations, vec![Incompleteness::OtherModules]);
        };
        let Some(NamedModules { paths, complete }) = target.candidates(names) else {
            return SymbolAnswer::partial(locations, vec![Incompleteness::NamesNotIndexed]);
        };
        if !complete {
            reasons.push(Incompleteness::Capped);
        }
        let open_addresses: std::collections::HashSet<&str> =
            buffers.iter().map(|(at, _)| at.as_str()).collect();
        let mut saved_texts = Vec::with_capacity(paths.len());
        let mut unaddressable = 0;
        for path in paths {
            if context.cancellation.is_cancelled() {
                reasons.push(Incompleteness::ProviderNotReady);
                break;
            }
            let Some(at) = self.environment.module_address(&path) else {
                unaddressable += 1;
                continue;
            };
            if at == document.at || open_addresses.contains(at.as_str()) {
                continue;
            }
            let Some(text) = self.environment.module_source(&path) else {
                unaddressable += 1;
                continue;
            };
            saved_texts.push((at, text));
        }
        locations.extend(uses_in(&target, saved_texts.iter(), context.cancellation));
        if context.cancellation.is_cancelled()
            && !reasons.contains(&Incompleteness::ProviderNotReady)
        {
            reasons.push(Incompleteness::ProviderNotReady);
        }
        if unaddressable > 0 {
            reasons.push(Incompleteness::Unaddressable(unaddressable));
        }
        if matches!(target, Target::Manager { .. }) {
            // The manager's exports are also reached through a variable
            // holding the manager, which the code does not type.
            reasons.push(Incompleteness::UntypedReferences);
        }
        if reasons.is_empty() {
            SymbolAnswer::complete(locations)
        } else {
            SymbolAnswer::partial(locations, reasons)
        }
    }

    /// The methods calling, or called by, the method under `position`.
    pub fn calls(
        &self,
        document: &SymbolDocument<'_>,
        position: SymbolPosition,
        direction: CallDirection,
        context: &SymbolRequestContext<'_>,
    ) -> SymbolAnswer<Vec<SymbolLocation>> {
        if context.cancellation.is_cancelled() {
            return SymbolAnswer::partial(Vec::new(), vec![Incompleteness::ProviderNotReady]);
        }
        let request = Request::new(document, position);
        let Some(resolved) = self.resolve(&request) else {
            return SymbolAnswer::complete(Vec::new());
        };
        let mut locations: Vec<SymbolLocation> = Vec::new();
        let mut own_module = None;
        if let Resolved::Local(local) = &resolved {
            if local.kind != LocalSymbolKind::Method {
                return SymbolAnswer::complete(Vec::new());
            }
            let methods = request.module.local_methods();
            let Some(method) = methods
                .iter()
                .find(|method| method.name_range == local.range)
            else {
                return SymbolAnswer::complete(Vec::new());
            };
            self.local_calls(&request, &methods, method, direction, &mut locations);
            if context.cancellation.is_cancelled() {
                return SymbolAnswer::partial(locations, vec![Incompleteness::ProviderNotReady]);
            }
            own_module = Some(document.at);
        } else if !matches!(
            resolved,
            Resolved::Unknown(_) | Resolved::ExportedMethod(..)
        ) {
            return SymbolAnswer::complete(Vec::new());
        }
        let Some(query) = self.query(&request, &resolved) else {
            return unasked(locations);
        };
        let (answer, mut reasons) = self.ask(&request, |provider| {
            provider.calls(&query, direction, context)
        });
        self.join(answer, &mut reasons, &mut locations, own_module);
        SymbolAnswer::partial(locations, reasons)
    }

    /// The calls between `method` and the module's own methods, and the
    /// exported common-module methods it calls, by the buffer.
    fn local_calls(
        &self,
        request: &Request<'_, '_>,
        methods: &[LocalMethod],
        method: &LocalMethod,
        direction: CallDirection,
        locations: &mut Vec<SymbolLocation>,
    ) {
        let mut push = |location: SymbolLocation| {
            if !locations.contains(&location) {
                locations.push(location);
            }
        };
        let calls = request.module.calls();
        match direction {
            CallDirection::Outgoing => {
                for call in calls
                    .iter()
                    .filter(|call| method.range.contains(&call.range.start))
                {
                    match call.path.as_slice() {
                        [name] => {
                            if let Some(callee) = methods
                                .iter()
                                .find(|candidate| same_name(&candidate.name, name))
                            {
                                push(request.location(callee.name_range.clone()));
                            }
                        }
                        [module, name] => {
                            if let Some(at) =
                                self.environment
                                    .metadata_address("CommonModule", module, None)
                            {
                                if let Some(location) = self.common_method(&at, name) {
                                    push(location);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            CallDirection::Incoming => {
                // One pass over the module's calls; each call belongs to the
                // method whose declaration holds it.
                for call in &calls {
                    if !matches!(call.path.as_slice(), [called] if same_name(called, &method.name))
                    {
                        continue;
                    }
                    if let Some(caller) = methods
                        .iter()
                        .find(|caller| caller.range.contains(&call.range.start))
                    {
                        push(request.location(caller.name_range.clone()));
                    }
                }
            }
        }
    }
}

fn range(index: &LineIndex<'_>, bytes: std::ops::Range<usize>) -> SymbolRange {
    let (start_line, start_column) = index.position(bytes.start);
    let (end_line, end_column) = index.position(bytes.end);
    SymbolRange {
        start: SymbolPosition {
            line: start_line,
            column: start_column,
        },
        end: SymbolPosition {
            line: end_line,
            column: end_column,
        },
    }
}

#[cfg(test)]
mod tests;
