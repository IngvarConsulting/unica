use crate::application::v13::find::{
    normalize_layout_path, FindDocument, FindFact, FindFactKind, FindIndex, FindPathAlias,
    NameRanker, RankedNames,
};
use crate::infrastructure::capacity_observation::CapacityObserver;
use crate::infrastructure::event_sources::module_address_for_relative;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use unica_address::address::{NodeKind, QualifiedAddress};
use unica_bsl::profile::PlatformProfile;
use unica_refusal::{RefusalCode, RefusalDetail};
use unica_source_contract::read::{
    FileIdentity, SourceDirectory, SourceEntry, SourceFile, SOURCE_TREE_TRAVERSAL_MAX_DEPTH,
};
use unica_source_contract::SourceSetKind;
use unica_source_designer::layout::{
    metadata_kind_by_directory, ORDINARY_INTERFACE_DIRECTORY, ORDINARY_INTERFACE_XML_TAG,
};
use unica_source_designer::module_layout::{module_relative, module_source_address};
use unica_work_control::cancellation::CancellationToken;
use unica_work_control::provider_deadline::ProviderDeadline;

// resource-limit: find.source-set-count
// class: corpus
// unit: count
// scope: workspace
// value: 64
// resource: Число наборов исходников, из которых строится каталог имён find.
// status: unproven
// origin: cec3ddf7c
// problem: неизвестно
// on-reach: Отказ provider_limit_exceeded «find source-set count exceeds the bounded workspace limit».
// issue: #1119
// review: снимается в #1119 PR2
const MAX_SOURCE_SETS: usize = 64;
// resource-limit: find.point-path-depth
// class: format
// unit: depth
// scope: request
// value: 8
// resource: Число компонентов обычного точечного маршрута. Цепочки подсистем имеют собственный предел.
// status: unproven
// origin: 4288eaccd (#1510)
// problem: неизвестно
// on-reach: тихо: обычный путь глубже 8 компонентов не сопоставляется как точный ресурс.
const MAX_POINT_PATH_DEPTH: usize = 8;
// resource-limit: find.directory-documents
// class: corpus
// unit: count
// scope: workspace
// value: 65536
// resource: Число документов каталога раскладки find (resolve по адресу, callGraph) по всему рабочему пространству. Поиск имён (search corpus=names) этот каталог больше не строит: он ранжирует документы во время обхода, и предел к нему не применяется. Он держит только limit + 1 кандидатов, ранжированных после последнего имени прошлой страницы (курсор sc3 несёт его оценку и адрес), счётчик и отпечаток всех совпадений, а при обходе — список одной коллекции; ближайшие имена ищутся вторым обходом, когда прямых совпадений нет. Каждая страница обходит раскладку заново — #2106. Предел остался у каталога раскладки, который держат разрешение адреса (resolve по адресу) и соседи callGraph.
// status: unproven
// origin: cec3ddf7c
// problem: неизвестно
// on-reach: Отказ provider_limit_exceeded «find directory exceeds the bounded workspace entry limit».
// issue: #1119
// evidence: Замер 25.10.2026 (Apple M3 Max, 14 ядер, macOS, git 2.54, релизная сборка ветки поверх main 07306a173, scripts/dev/measure-capacity.py, два прохода подряд, наблюдение ёмкости демона (--capacity-report)): наибольшее число документов каталога имён — 19 607 на выгрузке УТ 11 (48 159 файлов в индексе Git, 12 290 модулей BSL на 508 МБ, 31 009 XML на 692 МБ) (30% предела), 9 548 на синтетическом корпусе формы УТ из scripts/dev/synthetic-configuration.py (10 757 модулей BSL на 510 МБ, 14 546 XML на 69 МБ).
// review: #1119 PR2 снял предел с поиска имён; каталог раскладки остаётся до снятия своих пределов
const DEFAULT_MAX_DOCUMENTS: usize = 65_536;
// resource-limit: find.directory-fact-bytes
// class: corpus
// unit: bytes
// scope: workspace
// value: 16777216
// resource: Оценка суммарного объёма фактов каталога раскладки find (resolve по адресу, callGraph) (с псевдонимами путей модулей). Поиск имён (search corpus=names) этот каталог больше не строит: он ранжирует документы во время обхода, и предел к нему не применяется. Он держит только limit + 1 кандидатов, ранжированных после последнего имени прошлой страницы (курсор sc3 несёт его оценку и адрес), счётчик и отпечаток всех совпадений, а при обходе — список одной коллекции; ближайшие имена ищутся вторым обходом, когда прямых совпадений нет. Каждая страница обходит раскладку заново — #2106. Предел остался у каталога раскладки, который держат разрешение адреса (resolve по адресу) и соседи callGraph.
// status: unproven
// origin: cec3ddf7c
// problem: неизвестно
// on-reach: Отказ provider_limit_exceeded «find directory exceeds the bounded workspace byte budget».
// issue: #1119
// evidence: Замер 25.10.2026 (Apple M3 Max, 14 ядер, macOS, git 2.54, релизная сборка ветки поверх main 07306a173, scripts/dev/measure-capacity.py, два прохода подряд, наблюдение ёмкости демона (--capacity-report)): наибольшая оценка объёма фактов каталога имён — 8 834 518 байт на выгрузке УТ 11 (48 159 файлов в индексе Git, 12 290 модулей BSL на 508 МБ, 31 009 XML на 692 МБ) (52,7% предела), 2 258 617 байт на синтетическом корпусе формы УТ из scripts/dev/synthetic-configuration.py (10 757 модулей BSL на 510 МБ, 14 546 XML на 69 МБ); поиск имён завершился без неполноты.
// review: #1119 PR2 снял предел с поиска имён; каталог раскладки остаётся до снятия своих пределов
const DEFAULT_MAX_FACT_BYTES: usize = 16 * 1024 * 1024;
/// Enough of a descriptor head to carry `Name` and `Synonym`. The directory
/// never needs the rest of the file.
// resource-limit: find.descriptor-head-bytes
// class: corpus
// unit: bytes
// scope: file
// value: 8192
// resource: Начало файла дескриптора, читаемое каталогом find для Name и Synonym.
// status: unproven
// origin: #690
// problem: Каталогу нужны только Name и Synonym (комментарий в v13_find.rs).
// on-reach: имя за пределами первых 8 КиБ не доказано: адресный поиск отказывает invalid_source
// issue: #1119
// review: снимается в #1119 PR2
const DESCRIPTOR_HEAD_BYTES: usize = 8 * 1024;
// resource-limit: find.collection-entries
// class: corpus
// unit: count
// scope: directory
// value: 65536
// resource: Число элементов одного каталога коллекции при построении каталога раскладки find (resolve по адресу, callGraph). Поиск имён (search corpus=names) этот каталог больше не строит: он ранжирует документы во время обхода, и предел к нему не применяется. Он держит только limit + 1 кандидатов, ранжированных после последнего имени прошлой страницы (курсор sc3 несёт его оценку и адрес), счётчик и отпечаток всех совпадений, а при обходе — список одной коллекции; ближайшие имена ищутся вторым обходом, когда прямых совпадений нет. Каждая страница обходит раскладку заново — #2106. Предел остался у каталога раскладки, который держат разрешение адреса (resolve по адресу) и соседи callGraph.
// status: unproven
// origin: e2f60abd5 (#690)
// problem: неизвестно
// on-reach: Отказ provider_limit_exceeded «find source collection exceeds the bounded entry limit».
// issue: #1119
// evidence: Замер 25.10.2026 (Apple M3 Max, 14 ядер, macOS, git 2.54, релизная сборка ветки поверх main 07306a173, scripts/dev/measure-capacity.py, два прохода подряд, наблюдение ёмкости демона (--capacity-report)): наибольший каталог коллекции — 5 424 элемента на выгрузке УТ 11 (48 159 файлов в индексе Git, 12 290 модулей BSL на 508 МБ, 31 009 XML на 692 МБ) (общие модули; 8% предела), 5 422 на синтетическом корпусе формы УТ из scripts/dev/synthetic-configuration.py (10 757 модулей BSL на 510 МБ, 14 546 XML на 69 МБ).
// review: #1119 PR2 снял предел с поиска имён; каталог раскладки остаётся до снятия своих пределов
const MAX_COLLECTION_ENTRIES: usize = 65_536;
// resource-limit: find.omission-details
// class: format
// unit: count
// scope: request
// value: 20
// resource: Число образцов пропущенных документов в деталях неполноты find.
// status: unproven
// origin: eed587b99 (#1024)
// problem: неизвестно
// on-reach: тихо: сверх 20 детали не добавляются; полное число сохраняется счётчиком total.
const MAX_OMISSION_DETAILS: usize = 20;
/// Physical child families an object owns as its own files or directories.
const NESTED_FAMILIES: [(&str, NodeKind); 3] = [
    ("Forms", NodeKind::Form),
    ("Templates", NodeKind::Template),
    ("Commands", NodeKind::Command),
];

/// Звено цепочки вложенных объектов при поиске описания по пути.
struct NestedLink<'a> {
    parent: &'a SourceDirectory,
    parent_relative: PathBuf,
    kind: &'a str,
    chain: Vec<String>,
    owner_descriptor: Option<PathBuf>,
}

/// Файловые ресурсы только для точечного поиска, не индексируемые как факты имени.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AttachedPathResource {
    Form,
    FormModule,
    RoleModule,
    WsDefinition,
    JobSchedule,
}

impl AttachedPathResource {
    fn from_layout(parts: &[&str], source_kind: SourceSetKind) -> Option<Self> {
        if matches!(
            source_kind,
            SourceSetKind::ExternalProcessor | SourceSetKind::ExternalReport
        ) {
            return match parts {
                [_, "forms", _, "ext", "form.xml"] => Some(Self::Form),
                [_, "forms", _, "ext", "form", "module.bsl"] => Some(Self::FormModule),
                [_, "ext", "objectmodule.bsl"] | [_, "commands", _, "ext", "commandmodule.bsl"] => {
                    Some(Self::RoleModule)
                }
                _ => None,
            };
        }
        match parts {
            ["websocketclients", _, "ext", "module.bsl"] => Some(Self::RoleModule),
            ["wsreferences", _, "ext", "wsdefinition.xml"] => Some(Self::WsDefinition),
            ["scheduledjobs", _, "ext", "schedule.xml"] => Some(Self::JobSchedule),
            ["commonforms", _, "ext", "form.xml"] => Some(Self::Form),
            ["commonforms", _, "ext", "form", "module.bsl"] => Some(Self::FormModule),
            [_, _, "forms", _, "ext", "form.xml"] => Some(Self::Form),
            [_, _, "forms", _, "ext", "form", "module.bsl"] => Some(Self::FormModule),
            ["httpservices" | "webservices" | "integrationservices", _, "ext", "module.bsl"] => {
                Some(Self::RoleModule)
            }
            ["bots", _, "ext", "module.bsl"] => Some(Self::RoleModule),
            [.., "ext", file] if file.ends_with("module.bsl") && *file != "module.bsl" => {
                Some(Self::RoleModule)
            }
            _ => None,
        }
    }
}

/// One admitted source-set root. The directory is read through the retained
/// no-follow capability the actor owns; no path is reopened by name.
pub struct LayoutFindSource<'a> {
    name: &'a str,
    kind: SourceSetKind,
    root: &'a SourceDirectory,
}

impl<'a> LayoutFindSource<'a> {
    pub const fn new(name: &'a str, kind: SourceSetKind, root: &'a SourceDirectory) -> Self {
        Self { name, kind, root }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindBuildError {
    code: RefusalCode,
    detail: Option<RefusalDetail>,
    message: String,
}

impl FindBuildError {
    fn new(code: RefusalCode, message: impl Into<String>) -> Self {
        Self {
            code,
            detail: None,
            message: message.into(),
        }
    }

    fn with_detail(detail: RefusalDetail, message: impl Into<String>) -> Self {
        Self {
            code: detail.code(),
            detail: Some(detail),
            message: message.into(),
        }
    }

    pub const fn code(&self) -> RefusalCode {
        self.code
    }

    pub const fn detail(&self) -> Option<RefusalDetail> {
        self.detail
    }

    fn is_local_unreadable(&self) -> bool {
        self.detail == Some(RefusalDetail::SourceUnreadable)
    }
}

impl std::fmt::Display for FindBuildError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl From<io::Error> for FindBuildError {
    fn from(_error: io::Error) -> Self {
        Self::with_detail(
            RefusalDetail::SourceUnreadable,
            "resolve could not enumerate the retained source directory",
        )
    }
}

/// Builds the two-way directory between qualified logical addresses and where
/// objects live in the source layout. It reads that layout only: no typed
/// projection, no module source, no revision lease.
pub struct WorkspaceFindDirectoryBuilder {
    max_documents: usize,
    max_total_fact_bytes: usize,
    max_collection_entries: usize,
    read_head: Arc<HeadReader>,
    capacity_observer: Option<Arc<CapacityObserver>>,
}

type HeadReader =
    dyn Fn(&SourceFile, &Path) -> Result<Vec<u8>, DescriptorHeadReadError> + Send + Sync;

#[derive(Clone, Copy)]
enum DescriptorHeadReadError {
    /// The retained capability could not be cloned. This is not evidence that
    /// just one descriptor is unreadable, so the whole build refuses.
    Capability,
    /// I/O failed while reading this already retained regular file.
    Local(io::ErrorKind),
}

/// The ranked names of one search and what its layout walk could not read.
pub struct NameSearchOutcome {
    pub names: RankedNames,
    pub omissions: FindOmissions,
    /// The watched addresses, such as the search scope, that exist.
    pub present: HashSet<String>,
}

#[derive(Debug)]
pub(crate) struct FindBuildOutcome {
    pub(crate) index: FindIndex,
    pub(crate) omissions: FindOmissions,
}

#[derive(Debug, Default)]
pub struct FindOmissions {
    pub total: usize,
    pub details: Vec<FindOmission>,
}

#[derive(Debug)]
pub struct FindOmission {
    pub source_set: String,
    pub reason: &'static str,
}

impl Default for WorkspaceFindDirectoryBuilder {
    fn default() -> Self {
        Self::with_limits(DEFAULT_MAX_DOCUMENTS, DEFAULT_MAX_FACT_BYTES)
    }
}

mod live_names;
use live_names::LiveNames;

struct DirectoryBuild {
    live: Option<LiveNames>,
    documents: Vec<FindDocument>,
    fact_bytes: usize,
    attempted_entries: usize,
    attempted_fact_bytes: usize,
    omissions: FindOmissions,
    include_module_aliases: bool,
    /// A name search scores each document as it is read instead of keeping
    /// the directory, so the directory budgets do not apply to it.
    ranker: Option<NameRanker>,
    /// Addresses already pushed for the kind being walked, kept only when
    /// two collection directories of the source name that kind (they can
    /// differ in letter case alone): the first document of an address wins.
    repeated_kind: Option<HashSet<String>>,
}

impl DirectoryBuild {
    /// The prefix proves the owner's name. A translation may end past that
    /// prefix, so finish the same property on the retained file when needed.
    fn synonyms(
        &mut self,
        head: &[u8],
        file: &SourceFile,
        source: &str,
    ) -> Result<Vec<String>, FindBuildError> {
        if self.live.is_some() || self.include_module_aliases {
            // Path lookup and nameContains only need the original display title.
            return Ok(descriptor_identity(head).1.into_iter().collect());
        }
        let (mut values, mut complete) = descriptor_synonyms(head);
        if !complete && head.len() == DESCRIPTOR_HEAD_BYTES {
            let Some(xml) = read_full_descriptor(file, head)? else {
                self.record_omission(source, "descriptor_unreadable");
                return Ok(values);
            };
            (values, complete) = descriptor_synonyms(&xml);
        }
        // A closed translation is still evidence even if the next one is cut off.
        if !complete && self.ranker.is_some() {
            self.record_omission(source, "descriptor_unreadable");
        }
        Ok(values)
    }

    fn record_omission(&mut self, source_set: &str, reason: &'static str) {
        self.omissions.total = self.omissions.total.saturating_add(1);
        if self.omissions.details.len() < MAX_OMISSION_DETAILS {
            self.omissions.details.push(FindOmission {
                source_set: source_set.to_string(),
                reason,
            });
        }
    }
}

impl WorkspaceFindDirectoryBuilder {
    fn with_limits(max_documents: usize, max_total_fact_bytes: usize) -> Self {
        Self {
            max_documents,
            max_total_fact_bytes,
            max_collection_entries: MAX_COLLECTION_ENTRIES,
            read_head: Arc::new(read_descriptor_head_prefix),
            capacity_observer: None,
        }
    }

    pub fn with_capacity_observer(mut self, observer: Arc<CapacityObserver>) -> Self {
        self.capacity_observer = Some(observer);
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    fn with_head_reader(mut self, reader: Arc<HeadReader>) -> Self {
        self.read_head = reader;
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_local_read_fault_for_test(
        self,
        relative: &'static str,
        kind: io::ErrorKind,
    ) -> Self {
        self.with_head_reader(Arc::new(move |file, path| {
            if path == Path::new(relative) {
                Err(DescriptorHeadReadError::Local(kind))
            } else {
                read_descriptor_head_prefix(file, path)
            }
        }))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_document_limit(max_documents: usize) -> Self {
        Self::with_limits(max_documents, DEFAULT_MAX_FACT_BYTES)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_fact_byte_limit_for_test(max_fact_bytes: usize) -> Self {
        Self::with_limits(DEFAULT_MAX_DOCUMENTS, max_fact_bytes)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn with_collection_limit_for_test(mut self, max_collection_entries: usize) -> Self {
        self.max_collection_entries = max_collection_entries;
        self
    }

    pub fn build(
        &self,
        sources: &[LayoutFindSource<'_>],
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<FindIndex, FindBuildError> {
        self.build_exact(sources, deadline, cancellation, false)
    }

    pub(crate) fn build_for_path(
        &self,
        sources: &[LayoutFindSource<'_>],
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<FindIndex, FindBuildError> {
        self.build_exact(sources, deadline, cancellation, true)
    }

    fn build_exact(
        &self,
        sources: &[LayoutFindSource<'_>],
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
        include_module_aliases: bool,
    ) -> Result<FindIndex, FindBuildError> {
        let (outcome, _) = self.build_internal(
            sources,
            deadline,
            cancellation,
            include_module_aliases,
            None,
        )?;
        if outcome.omissions.total != 0 {
            return Err(FindBuildError::with_detail(
                RefusalDetail::SourceUnreadable,
                format!(
                    "resolve cannot prove a complete source layout: {} descriptor reads failed",
                    outcome.omissions.total
                ),
            ));
        }
        Ok(outcome.index)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn build_for_search(
        &self,
        sources: &[LayoutFindSource<'_>],
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<FindBuildOutcome, FindBuildError> {
        self.build_internal(sources, deadline, cancellation, false, None)
            .map(|(outcome, _)| outcome)
    }

    /// Search the names of `sources` by walking the layout: each document is
    /// scored while it is read and dropped, and only the page's best
    /// candidates stay (see [`NameRanker`]). Neither the directory entry
    /// count nor its facts are budgeted. Nearest names take a second walk,
    /// only when nothing matched directly. Each page walks the layout again
    /// (#2106).
    pub fn search_names(
        &self,
        sources: &[LayoutFindSource<'_>],
        ranker: NameRanker,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<NameSearchOutcome, FindBuildError> {
        let (mut outcome, ranker) =
            self.build_internal(sources, deadline, cancellation, false, Some(ranker))?;
        let mut ranker = ranker.expect("a name search keeps its ranker");
        if ranker.needs_nearest_pass() {
            let (second, nearest) = self.build_internal(
                sources,
                deadline,
                cancellation,
                false,
                Some(ranker.into_nearest_pass()),
            )?;
            outcome = second;
            ranker = nearest.expect("a name search keeps its ranker");
        }
        find_checkpoint(deadline, cancellation)?;
        Ok(NameSearchOutcome {
            present: ranker.watched_presence(),
            names: ranker.finish(),
            omissions: outcome.omissions,
        })
    }

    /// A name search lists a collection whole; the layout directory that
    /// address resolution and call-graph neighbours hold keeps its limit.
    fn collection_limit(&self, build: &DirectoryBuild) -> Option<usize> {
        (build.ranker.is_none() && build.live.is_none()).then_some(self.max_collection_entries)
    }

    fn build_internal(
        &self,
        sources: &[LayoutFindSource<'_>],
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
        include_module_aliases: bool,
        ranker: Option<NameRanker>,
    ) -> Result<(FindBuildOutcome, Option<NameRanker>), FindBuildError> {
        if sources.len() > MAX_SOURCE_SETS {
            return Err(FindBuildError::new(
                RefusalCode::ProviderLimitExceeded,
                "find source-set count exceeds the bounded workspace limit",
            ));
        }
        let mut build = DirectoryBuild {
            documents: Vec::new(),
            fact_bytes: 0,
            attempted_entries: 0,
            attempted_fact_bytes: 0,
            omissions: FindOmissions::default(),
            include_module_aliases,
            live: None,
            ranker,
            repeated_kind: None,
        };
        let result = (|| {
            for source in sources {
                find_checkpoint(deadline, cancellation)?;
                self.add_source(source, &mut build, deadline, cancellation)?;
            }
            Ok::<(), FindBuildError>(())
        })();
        if let Some(observer) = &self.capacity_observer {
            let capacity_refusal = result
                .as_ref()
                .err()
                .is_some_and(|error| error.code() == RefusalCode::ProviderLimitExceeded);
            if result.is_ok() || capacity_refusal {
                observer.record_find(
                    build.attempted_fact_bytes as u64,
                    build.attempted_entries as u64,
                    result.is_ok() && build.omissions.total == 0,
                );
            }
        }
        result?;
        Ok((
            FindBuildOutcome {
                index: FindIndex::new(build.documents),
                omissions: build.omissions,
            },
            build.ranker,
        ))
    }

    /// Resolve only paths that could be the requested object. The name-search
    /// directory still owns its aggregate fact budget; a point lookup must not
    /// read unrelated descriptors or charge their facts before answering.
    pub fn locate_path(
        &self,
        sources: &[LayoutFindSource<'_>],
        path: &str,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<Option<FindDocument>, FindBuildError> {
        let normalized = normalize_layout_path(path);
        let parts = normalized.split('/').collect::<Vec<_>>();
        let absolute_query = layout_path_is_absolute(path, &normalized);
        // Bind a path carrying a retained source-root prefix once for the
        // whole lookup. Recomputing the owner at each shorter suffix would
        // let an unrelated source supply a fallback after the target misses.
        let mut absolute_witnesses = Vec::with_capacity(sources.len());
        let mut source_matches = Vec::with_capacity(sources.len());
        if absolute_query {
            let root_matches = sources
                .iter()
                .map(|source| absolute_query_relative_path(source, path, deadline, cancellation))
                .collect::<Result<Vec<_>, _>>()?;
            let deepest = sources
                .iter()
                .zip(&root_matches)
                .filter(|(_, relative)| relative.is_some())
                .map(|(source, _)| source.root.path().components().count())
                .max();
            for (source, relative) in sources.iter().zip(root_matches) {
                let selected =
                    relative.is_some() && deepest == Some(source.root.path().components().count());
                source_matches.push(selected);
                absolute_witnesses.push(if selected {
                    retain_absolute_target(
                        source,
                        relative.as_deref().ok_or_else(unsafe_layout_entry)?,
                        deadline,
                        cancellation,
                    )?
                } else {
                    None
                });
            }
        } else {
            for source in sources {
                source_matches.push(point_path_depths(&parts).any(|depth| {
                    let tail = parts[parts.len() - depth..].join("/");
                    normalized != tail && source_path_ends_with_query(source, &normalized, &tail)
                }));
                absolute_witnesses.push(None);
            }
        }
        let source_is_bound = source_matches.iter().any(|matched| *matched);
        if absolute_query && !source_is_bound {
            find_checkpoint(deadline, cancellation)?;
            return Ok(None);
        }
        // The full index chooses the longest stored path. Probe equal-length
        // candidates in every source set before trying shorter fallbacks, so
        // a damaged, unrelated fallback cannot block an exact target.
        for depth in point_path_depths(&parts).rev() {
            let tail = parts
                .len()
                .checked_sub(depth)
                .map(|start| parts[start..].join("/"));
            let mut located = None;
            let mut ambiguous_alias = false;
            for ((source, source_matches), witness) in
                sources.iter().zip(&source_matches).zip(&absolute_witnesses)
            {
                find_checkpoint(deadline, cancellation)?;
                if source_is_bound && !source_matches {
                    continue;
                }
                let Some(tail) = tail.as_deref() else {
                    continue;
                };
                if absolute_query
                    && witness
                        .as_ref()
                        .is_none_or(|witness| witness.relative.components().count() != depth)
                {
                    continue;
                }
                // A relative path with a source prefix names this exact
                // layout entry. An absolute path already has a retained
                // physical witness; string spelling may differ by Unicode
                // normalization on the same filesystem object.
                if !absolute_query && !source_path_matches_query(source, &normalized, tail) {
                    continue;
                }
                source
                    .root
                    .validate_named_identity()
                    .map_err(|_| unsafe_layout_entry())?;
                self.locate_path_in_source(
                    source,
                    path,
                    &parts,
                    witness.as_ref().map(|witness| witness.relative.as_path()),
                    depth,
                    deadline,
                    cancellation,
                    &mut located,
                    &mut ambiguous_alias,
                )?;
                source
                    .root
                    .validate_named_identity()
                    .map_err(|_| unsafe_layout_entry())?;
            }
            // A shared relative alias names two real owners; report the
            // ambiguity instead of claiming that the module is absent.
            if ambiguous_alias {
                return Err(FindBuildError::new(
                    RefusalCode::BadValue,
                    "resolve path matches multiple equally specific objects; use their logical address",
                ));
            }
            if located.is_some() {
                // The exact physical target must still have the identity that
                // selected this source before its descriptor was inspected.
                if absolute_query {
                    for ((source, matched), witness) in
                        sources.iter().zip(&source_matches).zip(&absolute_witnesses)
                    {
                        if *matched
                            && absolute_query_witness(source, path, deadline, cancellation)?
                                != *witness
                        {
                            return Err(FindBuildError::new(
                                RefusalCode::ConcurrentChange,
                                "resolve target changed during path lookup",
                            ));
                        }
                    }
                    let found = located.as_ref().ok_or_else(unsafe_layout_entry)?;
                    let address =
                        QualifiedAddress::parse(found.at()).map_err(|_| unsafe_layout_entry())?;
                    let Some((source, witness)) = sources
                        .iter()
                        .zip(&absolute_witnesses)
                        .find(|(source, _)| source.name == address.source_set())
                    else {
                        return Err(unsafe_layout_entry());
                    };
                    let Some(witness) = witness else {
                        return Err(unsafe_layout_entry());
                    };
                    let Some(placed_path) = found.placed_path() else {
                        return Err(unsafe_layout_entry());
                    };
                    if !absolute_query_matches_placement(
                        source,
                        witness,
                        placed_path,
                        deadline,
                        cancellation,
                    )? {
                        return Ok(None);
                    }
                }
                find_checkpoint(deadline, cancellation)?;
                return located.map(form_descriptor_location).transpose();
            }
        }
        find_checkpoint(deadline, cancellation)?;
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    fn locate_path_in_source(
        &self,
        source: &LayoutFindSource<'_>,
        query: &str,
        parts: &[&str],
        absolute_relative: Option<&Path>,
        depth: usize,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
        located: &mut Option<FindDocument>,
        ambiguous_alias: &mut bool,
    ) -> Result<(), FindBuildError> {
        if let Some(tail) = parts.len().checked_sub(depth).map(|start| &parts[start..]) {
            if let Some(resource) = AttachedPathResource::from_layout(tail, source.kind) {
                return self.locate_attached_path(
                    source,
                    tail,
                    resource,
                    deadline,
                    cancellation,
                    located,
                );
            }
        }
        let physical_names = absolute_relative.map(|relative| {
            relative
                .components()
                .filter_map(|component| match component {
                    std::path::Component::Normal(name) => Some(name),
                    _ => None,
                })
                .collect::<Vec<_>>()
        });
        let physical_name = |index| {
            physical_names
                .as_ref()
                .and_then(|names| names.get(index).copied())
        };
        let tail = &parts[parts.len() - depth..];
        if nested_subsystem_path(tail)
            && matches!(
                source.kind,
                SourceSetKind::Configuration | SourceSetKind::Extension
            )
        {
            return locate_nested_subsystem_path(
                source,
                tail,
                physical_names.as_deref(),
                deadline,
                cancellation,
                located,
            );
        }
        if matches!(
            source.kind,
            SourceSetKind::ExternalProcessor | SourceSetKind::ExternalReport
        ) {
            let kind = if source.kind == SourceSetKind::ExternalProcessor {
                NodeKind::ExternalDataProcessor
            } else {
                NodeKind::ExternalReport
            };
            if depth == 1 {
                let Some(&name) = parts.last() else {
                    return Ok(());
                };
                for entry in
                    matching_names(source.root, name, physical_name(0), deadline, cancellation)?
                {
                    let Some(_stem) = entry.to_str().and_then(|name| name.strip_suffix(".xml"))
                    else {
                        continue;
                    };
                    if entry
                        .to_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case("ConfigDumpInfo.xml"))
                    {
                        continue;
                    }
                    let relative = PathBuf::from(&entry);
                    let file =
                        match retain_enumerated_child(source.root, &entry, deadline, cancellation)?
                        {
                            SourceEntry::RegularFile(file) => file,
                            _ => return Err(unsafe_layout_entry()),
                        };
                    let (logical_name, synonym) =
                        require_target_identity(self.read_target_identity(
                            &file,
                            &relative,
                            source,
                            kind.as_str(),
                            None,
                            deadline,
                            cancellation,
                        )?)?;
                    add_path_match(
                        located,
                        find_document(
                            source,
                            &format!("{}:{}.{}", source.name, kind.as_str(), logical_name),
                            kind.as_str(),
                            &logical_name,
                            synonym.as_deref(),
                            &relative,
                        )?
                        .with_owner_descriptor(path_text(&relative)),
                    )?;
                }
            }
            if depth == 3 && parts.len() >= 3 {
                self.locate_nested_path(
                    source,
                    None,
                    &parts[parts.len() - 3..],
                    physical_names.as_deref(),
                    kind.as_str(),
                    deadline,
                    cancellation,
                    located,
                )?;
            }
            return Ok(());
        }

        let configuration_spelling_matches = match physical_name(0) {
            Some(name) => source
                .root
                .child_names_equivalent(name, OsStr::new("Configuration.xml"))
                .map_err(child_read_error)?,
            None => true,
        };
        if depth == 1
            && parts.last() == Some(&"configuration.xml")
            && configuration_spelling_matches
        {
            if let Some(child) = retain_optional_child(
                source.root,
                OsStr::new("Configuration.xml"),
                deadline,
                cancellation,
            )? {
                let SourceEntry::RegularFile(file) = child else {
                    return Err(unsafe_layout_entry());
                };
                let relative = Path::new("Configuration.xml");
                let (name, synonym) = require_target_identity(self.read_target_identity(
                    &file,
                    relative,
                    source,
                    NodeKind::Configuration.as_str(),
                    None,
                    deadline,
                    cancellation,
                )?)?;
                add_path_match(
                    located,
                    find_document(
                        source,
                        &format!("{}:Configuration", source.name),
                        NodeKind::Configuration.as_str(),
                        &name,
                        synonym.as_deref(),
                        relative,
                    )?,
                )?;
            }
        }
        if depth == 2 && parts.len() >= 2 {
            let tail = &parts[parts.len() - 2..];
            for directory in matching_names(
                source.root,
                tail[0],
                physical_name(0),
                deadline,
                cancellation,
            )? {
                let Some(directory_name) = directory.to_str() else {
                    continue;
                };
                let ordinary = source.kind == SourceSetKind::Configuration
                    && directory_name.eq_ignore_ascii_case(ORDINARY_INTERFACE_DIRECTORY)
                    && source
                        .root
                        .child_names_equivalent(
                            &directory,
                            OsStr::new(ORDINARY_INTERFACE_DIRECTORY),
                        )
                        .map_err(child_read_error)?;
                let (descriptor_tag, address_kind, layout_directory) = if ordinary {
                    (
                        ORDINARY_INTERFACE_XML_TAG,
                        NodeKind::OrdinaryInterface.as_str(),
                        ORDINARY_INTERFACE_DIRECTORY,
                    )
                } else if let Some(layout) = metadata_kind_by_directory(directory_name) {
                    (layout.tag, layout.tag, directory_name)
                } else {
                    continue;
                };
                let collection =
                    match retain_enumerated_child(source.root, &directory, deadline, cancellation)?
                    {
                        SourceEntry::Directory(collection) => collection,
                        _ => return Err(unsafe_layout_entry()),
                    };
                for entry in matching_names(
                    &collection,
                    tail[1],
                    physical_name(1),
                    deadline,
                    cancellation,
                )? {
                    let Some(filename) = entry.to_str() else {
                        continue;
                    };
                    let Some((stem, extension)) = filename.rsplit_once('.') else {
                        continue;
                    };
                    let relative = if ordinary && extension.eq_ignore_ascii_case("xml") {
                        let canonical_name = format!("{stem}.xml");
                        if !collection
                            .child_names_equivalent(&entry, OsStr::new(&canonical_name))
                            .map_err(child_read_error)?
                        {
                            continue;
                        }
                        PathBuf::from(layout_directory).join(canonical_name)
                    } else if extension == "xml" {
                        PathBuf::from(layout_directory).join(&entry)
                    } else {
                        continue;
                    };
                    let file =
                        match retain_enumerated_child(&collection, &entry, deadline, cancellation)?
                        {
                            SourceEntry::RegularFile(file) => file,
                            _ => return Err(unsafe_layout_entry()),
                        };
                    let (_, synonym) = require_target_identity(self.read_target_identity(
                        &file,
                        &relative,
                        source,
                        descriptor_tag,
                        Some(stem),
                        deadline,
                        cancellation,
                    )?)?;
                    add_path_match(
                        located,
                        find_document(
                            source,
                            &format!("{}:{address_kind}.{stem}", source.name),
                            address_kind,
                            stem,
                            synonym.as_deref(),
                            &relative,
                        )?,
                    )?;
                }
            }
        }
        if depth >= 4 && depth.is_multiple_of(2) && parts.len() >= depth {
            self.locate_declared_nested_path(
                source,
                &parts[parts.len() - depth..],
                physical_names.as_deref(),
                deadline,
                cancellation,
                located,
            )?;
        }
        if depth == 4 && parts.len() >= 4 {
            let tail = &parts[parts.len() - 4..];
            self.locate_common_module_file(
                source,
                query,
                tail,
                physical_names.as_deref(),
                deadline,
                cancellation,
                located,
                ambiguous_alias,
            )?;
            for directory in matching_names(
                source.root,
                tail[0],
                physical_name(0),
                deadline,
                cancellation,
            )? {
                let Some(directory_name) = directory.to_str() else {
                    continue;
                };
                let Some(layout) = metadata_kind_by_directory(directory_name) else {
                    continue;
                };
                let collection =
                    match retain_enumerated_child(source.root, &directory, deadline, cancellation)?
                    {
                        SourceEntry::Directory(collection) => collection,
                        _ => return Err(unsafe_layout_entry()),
                    };
                self.locate_nested_path(
                    source,
                    Some((&collection, directory_name)),
                    &tail[1..],
                    physical_names.as_deref().and_then(|names| names.get(1..)),
                    layout.tag,
                    deadline,
                    cancellation,
                    located,
                )?;
            }
        }
        Ok(())
    }

    /// Повторно использует поиск дескриптора только внутри источника, выбранного
    /// исходным путём ресурса. За регистрацию по-прежнему отвечает логический читатель.
    fn locate_attached_path(
        &self,
        source: &LayoutFindSource<'_>,
        tail: &[&str],
        resource: AttachedPathResource,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
        located: &mut Option<FindDocument>,
    ) -> Result<(), FindBuildError> {
        if resource == AttachedPathResource::RoleModule {
            return self.locate_role_module_path(source, tail, deadline, cancellation, located);
        }
        let (address_suffix, file_suffix, kind) = match resource {
            AttachedPathResource::WsDefinition => {
                (".Definition", "/Ext/WSDefinition.xml", "Definition")
            }
            AttachedPathResource::JobSchedule => (".Schedule", "/Ext/Schedule.xml", "Schedule"),
            AttachedPathResource::Form => ("", "/Ext/Form.xml", "Form"),
            AttachedPathResource::FormModule => (".Module.Form", "/Ext/Form/Module.bsl", "Module"),
            AttachedPathResource::RoleModule => unreachable!("ветка обработана выше"),
        };
        let uses_descriptor_owner = matches!(
            resource,
            AttachedPathResource::WsDefinition | AttachedPathResource::JobSchedule
        );
        let descriptor_parts = match source.kind {
            SourceSetKind::ExternalProcessor | SourceSetKind::ExternalReport => 3,
            _ if tail.first() == Some(&"commonforms") || uses_descriptor_owner => 2,
            _ => 4,
        };
        let descriptor_query = format!("{}.xml", tail[..descriptor_parts].join("/"));
        let source = LayoutFindSource::new(source.name, source.kind, source.root);
        let Some(owner) = self.locate_path(
            std::slice::from_ref(&source),
            &descriptor_query,
            deadline,
            cancellation,
        )?
        else {
            return Ok(());
        };
        let descriptor_address =
            QualifiedAddress::parse(owner.at()).map_err(|_| unsafe_layout_entry())?;
        let owner_address = if uses_descriptor_owner {
            descriptor_address
        } else {
            descriptor_address
                .form_metadata_owner()
                .ok_or_else(unsafe_layout_entry)?
        };
        let at = format!("{owner_address}{address_suffix}");
        let address = QualifiedAddress::parse(&at).map_err(|_| unsafe_layout_entry())?;
        // Вопрос к маршрутам модулей, а не к событиям: от линии не зависит.
        if resource == AttachedPathResource::FormModule
            && unica_bsl::profile::PlatformProfile::for_line_or_base(None)
                .module_capability(&address)
                .is_none()
        {
            return Ok(());
        }
        let descriptor = owner.placed_path().ok_or_else(unsafe_layout_entry)?;
        let stem = descriptor
            .strip_suffix(".xml")
            .ok_or_else(unsafe_layout_entry)?;
        let relative = format!("{stem}{file_suffix}");
        find_checkpoint(deadline, cancellation)?;
        match source
            .root
            .open_relative_regular_nofollow(Path::new(&relative))
        {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(child_read_error(error)),
        }
        let descriptor_witness = owner.owner_descriptor().map(str::to_string);
        let mut document = FindDocument::new(at, kind, owner.at(), Vec::new()).with_path(relative);
        if let Some(descriptor) = descriptor_witness {
            document = document.with_owner_descriptor(descriptor);
        }
        add_path_match(located, document)
    }

    fn locate_role_module_path(
        &self,
        source: &LayoutFindSource<'_>,
        tail: &[&str],
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
        located: &mut Option<FindDocument>,
    ) -> Result<(), FindBuildError> {
        let owner_parts = &tail[..tail.len() - 2];
        let descriptor_query = if owner_parts.is_empty() {
            "Configuration.xml".to_string()
        } else {
            format!("{}.xml", owner_parts.join("/"))
        };
        let selected = LayoutFindSource::new(source.name, source.kind, source.root);
        let mut owner = self.locate_path(
            std::slice::from_ref(&selected),
            &descriptor_query,
            deadline,
            cancellation,
        )?;
        if owner.is_none() && !owner_parts.is_empty() {
            owner = self.locate_path(
                std::slice::from_ref(&selected),
                &owner_parts.join("/"),
                deadline,
                cancellation,
            )?;
        }
        let Some(owner) = owner else {
            return Ok(());
        };
        let owner_address =
            QualifiedAddress::parse(owner.at()).map_err(|_| unsafe_layout_entry())?;
        let owner_address = owner_address.form_metadata_owner().unwrap_or(owner_address);
        let binding = if matches!(
            source.kind,
            SourceSetKind::ExternalProcessor | SourceSetKind::ExternalReport
        ) {
            let root_owner = owner_address
                .segments()
                .first()
                .and_then(|part| part.name())
                .ok_or_else(unsafe_layout_entry)?;
            let descriptor = owner
                .owner_descriptor()
                .or_else(|| owner.placed_path())
                .ok_or_else(unsafe_layout_entry)?;
            Some(
                unica_source_designer::external_artifact::ExternalArtifactBinding::new(
                    source.kind,
                    root_owner,
                    Path::new(descriptor),
                )
                .map_err(|_| unsafe_layout_entry())?,
            )
        } else {
            None
        };
        let branch = if owner.kind() == "Configuration" {
            format!("{}:Module", source.name)
        } else {
            format!("{owner_address}.Module")
        };
        let branch = QualifiedAddress::parse(&branch).map_err(|_| unsafe_layout_entry())?;
        // Состав модулей ветки — маршруты модулей, от линии не зависят.
        let profile = PlatformProfile::for_line_or_base(None);
        let requested = tail.join("/");
        let Some((expected, relative)) = profile
            .module_children(&branch)
            .into_iter()
            .filter_map(|child| {
                let target = module_source_address(
                    child.at(),
                    child.capability().owner_kind(),
                    child.capability().role(),
                    child.capability().route_kind(),
                )
                .ok()?;
                let canonical = module_relative(&target, source.kind).ok()?;
                let relative = match &binding {
                    Some(binding) => binding.physical_path(&canonical).ok()?,
                    None => canonical,
                };
                (normalize_layout_path(&relative.to_string_lossy()) == requested)
                    .then_some((child, relative))
            })
            .next()
        else {
            return Ok(());
        };
        let canonical = match &binding {
            Some(binding) => binding
                .logical_path(&relative)
                .ok_or_else(unsafe_layout_entry)?,
            None => relative.clone(),
        };
        let Some(address) =
            module_address_for_relative(source.name, source.kind, profile, &canonical)
        else {
            return Err(unsafe_layout_entry());
        };
        if address != *expected.at() {
            return Err(unsafe_layout_entry());
        }
        find_checkpoint(deadline, cancellation)?;
        match source.root.open_relative_regular_nofollow(&relative) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(child_read_error(error)),
        }
        let mut document = FindDocument::new(address.to_string(), "Module", owner.at(), Vec::new())
            .with_path(path_text(&relative));
        if let Some(binding) = binding {
            document = document.with_owner_descriptor(path_text(binding.descriptor()));
        }
        add_path_match(located, document)
    }

    #[allow(clippy::too_many_arguments)]
    fn locate_common_module_file(
        &self,
        source: &LayoutFindSource<'_>,
        query: &str,
        tail: &[&str],
        physical: Option<&[&OsStr]>,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
        located: &mut Option<FindDocument>,
        ambiguous_alias: &mut bool,
    ) -> Result<(), FindBuildError> {
        let [collection_query, owner_query, "ext", "module.bsl"] = tail else {
            return Ok(());
        };
        // The alias denotes a concrete module path. Check its source prefix
        // before even enumerating a foreign CommonModules collection.
        if physical.is_none() && !common_module_query_matches(source, query, &tail.join("/")) {
            return Ok(());
        }
        for collection_name in matching_names(
            source.root,
            collection_query,
            physical.and_then(|names| names.first().copied()),
            deadline,
            cancellation,
        )? {
            let Some(collection_text) = collection_name.to_str() else {
                continue;
            };
            if metadata_kind_by_directory(collection_text).map(|layout| layout.tag)
                != Some("CommonModule")
            {
                continue;
            }
            let collection = match retain_enumerated_child(
                source.root,
                &collection_name,
                deadline,
                cancellation,
            )? {
                SourceEntry::Directory(collection) => collection,
                _ => return Err(unsafe_layout_entry()),
            };
            for owner_name in matching_names(
                &collection,
                owner_query,
                physical.and_then(|names| names.get(1).copied()),
                deadline,
                cancellation,
            )? {
                let Some(owner_text) = owner_name.to_str() else {
                    continue;
                };
                if owner_text.ends_with(".xml") {
                    continue;
                }
                let owner_relative = PathBuf::from(collection_text).join(owner_text);
                let expected_module_relative = path_text(&owner_relative.join("Ext/Module.bsl"));
                if physical.is_none()
                    && !common_module_query_matches(source, query, &expected_module_relative)
                {
                    continue;
                }
                let owner_root = match retain_enumerated_child(
                    &collection,
                    &owner_name,
                    deadline,
                    cancellation,
                )? {
                    SourceEntry::Directory(owner_root) => owner_root,
                    _ => return Err(unsafe_layout_entry()),
                };
                let Some(module_relative) = common_module_path(
                    &owner_root,
                    &owner_relative,
                    physical.and_then(|names| names.get(2).copied()),
                    physical.and_then(|names| names.get(3).copied()),
                    deadline,
                    cancellation,
                )?
                else {
                    continue;
                };
                let owner_descriptor = format!("{owner_text}.xml");
                let Some(owner_file) = retain_optional_child(
                    &collection,
                    OsStr::new(&owner_descriptor),
                    deadline,
                    cancellation,
                )?
                else {
                    continue;
                };
                let SourceEntry::RegularFile(owner_file) = owner_file else {
                    return Err(unsafe_layout_entry());
                };
                let descriptor_relative = PathBuf::from(collection_text).join(&owner_descriptor);
                let (_, synonym) = require_target_identity(self.read_target_identity(
                    &owner_file,
                    &descriptor_relative,
                    source,
                    "CommonModule",
                    Some(owner_text),
                    deadline,
                    cancellation,
                )?)?;
                owner_root
                    .validate_named_identity()
                    .map_err(|_| unsafe_layout_entry())?;
                collection
                    .validate_named_identity()
                    .map_err(|_| unsafe_layout_entry())?;
                let candidate = find_document(
                    source,
                    &format!("{}:CommonModule.{owner_text}", source.name),
                    "CommonModule",
                    owner_text,
                    synonym.as_deref(),
                    &descriptor_relative,
                )?
                .with_path(module_relative);
                if located
                    .as_ref()
                    .is_some_and(|previous| previous.at() != candidate.at())
                {
                    *ambiguous_alias = true;
                } else if !*ambiguous_alias {
                    add_path_match(located, candidate)?;
                }
            }
        }
        Ok(())
    }

    /// Описание вложенного объекта, который объявляет место во владельце:
    /// `<Каталог>/<Владелец>{/<Каталог вида>/<Имя>}.xml`, например таблица
    /// или таблица измерения куба внешнего источника. Каждое звено цепочки
    /// доказывается своим описанием.
    fn locate_declared_nested_path(
        &self,
        source: &LayoutFindSource<'_>,
        tail: &[&str],
        physical: Option<&[&OsStr]>,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
        located: &mut Option<FindDocument>,
    ) -> Result<(), FindBuildError> {
        if tail.len() < 4 || !tail.len().is_multiple_of(2) {
            return Ok(());
        }
        let physical = physical.unwrap_or(&[]);
        for directory in matching_names(
            source.root,
            tail[0],
            physical.first().copied(),
            deadline,
            cancellation,
        )? {
            let Some(directory_name) = directory.to_str() else {
                continue;
            };
            let Some(layout) = metadata_kind_by_directory(directory_name) else {
                continue;
            };
            let collection =
                match retain_enumerated_child(source.root, &directory, deadline, cancellation)? {
                    SourceEntry::Directory(collection) => collection,
                    _ => return Err(unsafe_layout_entry()),
                };
            let link = NestedLink {
                parent: &collection,
                parent_relative: PathBuf::from(directory_name),
                kind: layout.tag,
                chain: Vec::new(),
                owner_descriptor: None,
            };
            self.locate_declared_nested_link(
                source,
                link,
                &tail[1..],
                physical.get(1..).unwrap_or(&[]),
                deadline,
                cancellation,
                located,
            )?;
        }
        Ok(())
    }

    /// Одно звено цепочки: `rest[0]` — имя объекта вида `link.kind` в каталоге
    /// `link.parent`; дальше — каталог вложенного вида и остаток цепочки.
    #[allow(clippy::too_many_arguments)]
    fn locate_declared_nested_link(
        &self,
        source: &LayoutFindSource<'_>,
        link: NestedLink<'_>,
        rest: &[&str],
        physical: &[&OsStr],
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
        located: &mut Option<FindDocument>,
    ) -> Result<(), FindBuildError> {
        if let [leaf] = rest {
            // Последнее звено — само описание; описание верхнего владельца
            // находит обычный поиск коллекции.
            let Some(owner_descriptor) = &link.owner_descriptor else {
                return Ok(());
            };
            for entry in matching_names(
                link.parent,
                leaf,
                physical.first().copied(),
                deadline,
                cancellation,
            )? {
                let Some(stem) = entry.to_str().and_then(|name| name.strip_suffix(".xml")) else {
                    continue;
                };
                let relative = link.parent_relative.join(&entry);
                let file =
                    match retain_enumerated_child(link.parent, &entry, deadline, cancellation)? {
                        SourceEntry::RegularFile(file) => file,
                        _ => return Err(unsafe_layout_entry()),
                    };
                let (_, synonym) = require_target_identity(self.read_target_identity(
                    &file,
                    &relative,
                    source,
                    link.kind,
                    Some(stem),
                    deadline,
                    cancellation,
                )?)?;
                let mut segments = link.chain.clone();
                segments.extend([link.kind.to_string(), stem.to_string()]);
                add_path_match(
                    located,
                    find_document(
                        source,
                        &format!("{}:{}", source.name, segments.join(".")),
                        link.kind,
                        stem,
                        synonym.as_deref(),
                        &relative,
                    )?
                    .with_owner_descriptor(path_text(owner_descriptor)),
                )?;
            }
            return Ok(());
        }
        let [owner_query, family_query, rest @ ..] = rest else {
            return Ok(());
        };
        for owner_name in matching_names(
            link.parent,
            owner_query,
            physical.first().copied(),
            deadline,
            cancellation,
        )? {
            let Some(owner_name_text) = owner_name.to_str() else {
                continue;
            };
            let owner_root =
                match retain_enumerated_child(link.parent, &owner_name, deadline, cancellation)? {
                    SourceEntry::Directory(owner_root) => owner_root,
                    SourceEntry::RegularFile(_) => continue,
                    _ => return Err(unsafe_layout_entry()),
                };
            let mut families = Vec::new();
            for family_name in matching_names(
                &owner_root,
                family_query,
                physical.get(1).copied(),
                deadline,
                cancellation,
            )? {
                let Some(family_text) = family_name.to_str() else {
                    continue;
                };
                if let Some(child_kind) =
                    unica_address::kinds::nested_kind_by_directory(link.kind, family_text)
                {
                    families.push((family_name.clone(), family_text.to_string(), child_kind));
                }
            }
            if families.is_empty() {
                continue;
            }
            let descriptor_name = format!("{owner_name_text}.xml");
            let descriptor_relative = link.parent_relative.join(&descriptor_name);
            let Some(SourceEntry::RegularFile(owner_file)) = retain_optional_child(
                link.parent,
                OsStr::new(&descriptor_name),
                deadline,
                cancellation,
            )?
            else {
                return Err(FindBuildError::new(
                    RefusalCode::InvalidSource,
                    format!(
                        "owner descriptor `{}` of the requested object is missing",
                        path_text(&descriptor_relative)
                    ),
                ));
            };
            let (logical_owner_name, _) = require_target_identity(self.read_target_identity(
                &owner_file,
                &descriptor_relative,
                source,
                link.kind,
                Some(owner_name_text),
                deadline,
                cancellation,
            )?)?;
            let mut owner_chain = link.chain.clone();
            owner_chain.extend([link.kind.to_string(), logical_owner_name]);
            for (family_name, family_text, child_kind) in families {
                let family = match retain_enumerated_child(
                    &owner_root,
                    &family_name,
                    deadline,
                    cancellation,
                )? {
                    SourceEntry::Directory(family) => family,
                    _ => return Err(unsafe_layout_entry()),
                };
                let child = NestedLink {
                    parent: &family,
                    parent_relative: link
                        .parent_relative
                        .join(owner_name_text)
                        .join(&family_text),
                    kind: child_kind,
                    chain: owner_chain.clone(),
                    owner_descriptor: Some(descriptor_relative.clone()),
                };
                self.locate_declared_nested_link(
                    source,
                    child,
                    rest,
                    physical.get(2..).unwrap_or(&[]),
                    deadline,
                    cancellation,
                    located,
                )?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn locate_nested_path(
        &self,
        source: &LayoutFindSource<'_>,
        collection: Option<(&SourceDirectory, &str)>,
        parts: &[&str],
        physical: Option<&[&OsStr]>,
        owner_kind: &str,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
        located: &mut Option<FindDocument>,
    ) -> Result<(), FindBuildError> {
        let [owner_query, family_query, leaf_query] = parts else {
            return Ok(());
        };
        if !NESTED_FAMILIES
            .iter()
            .any(|(family, _)| family.to_lowercase() == *family_query)
        {
            return Ok(());
        }
        let parent = collection.map_or(source.root, |(root, _)| root);
        for owner_name in matching_names(
            parent,
            owner_query,
            physical.and_then(|names| names.first().copied()),
            deadline,
            cancellation,
        )? {
            let Some(owner_name_text) = owner_name.to_str() else {
                continue;
            };
            let owner_root =
                match retain_enumerated_child(parent, &owner_name, deadline, cancellation)? {
                    SourceEntry::Directory(owner_root) => owner_root,
                    SourceEntry::RegularFile(_) => continue,
                    _ => return Err(unsafe_layout_entry()),
                };
            for (family_name, family_kind) in NESTED_FAMILIES {
                if family_name.to_lowercase() != *family_query {
                    continue;
                }
                if let Some(requested_family) = physical.and_then(|names| names.get(1).copied()) {
                    if !owner_root
                        .child_names_equivalent(requested_family, OsStr::new(family_name))
                        .map_err(child_read_error)?
                    {
                        continue;
                    }
                }
                let Some(family) = retain_optional_child(
                    &owner_root,
                    OsStr::new(family_name),
                    deadline,
                    cancellation,
                )?
                else {
                    continue;
                };
                let SourceEntry::Directory(family) = family else {
                    return Err(unsafe_layout_entry());
                };
                for child_name in matching_names(
                    &family,
                    leaf_query,
                    physical.and_then(|names| names.get(2).copied()),
                    deadline,
                    cancellation,
                )? {
                    let Some(child_name_text) = child_name.to_str() else {
                        continue;
                    };
                    let descriptor_name = format!("{owner_name_text}.xml");
                    let Some(owner_descriptor) = retain_optional_child(
                        parent,
                        OsStr::new(&descriptor_name),
                        deadline,
                        cancellation,
                    )?
                    else {
                        let missing = collection.map_or_else(
                            || PathBuf::from(&descriptor_name),
                            |(_, name)| PathBuf::from(name).join(&descriptor_name),
                        );
                        return Err(FindBuildError::new(
                            RefusalCode::InvalidSource,
                            format!(
                                "owner descriptor `{}` of the requested object is missing",
                                path_text(&missing)
                            ),
                        ));
                    };
                    let SourceEntry::RegularFile(owner_file) = owner_descriptor else {
                        return Err(unsafe_layout_entry());
                    };
                    let owner_descriptor_relative = collection.map_or_else(
                        || PathBuf::from(&descriptor_name),
                        |(_, name)| PathBuf::from(name).join(&descriptor_name),
                    );
                    let (logical_owner_name, _) =
                        require_target_identity(self.read_target_identity(
                            &owner_file,
                            &owner_descriptor_relative,
                            source,
                            owner_kind,
                            collection.map(|_| owner_name_text),
                            deadline,
                            cancellation,
                        )?)?;
                    let owner_relative = collection.map_or_else(
                        || PathBuf::from(owner_name_text),
                        |(_, name)| PathBuf::from(name).join(owner_name_text),
                    );
                    let relative = owner_relative.join(family_name).join(&child_name);
                    let child =
                        retain_enumerated_child(&family, &child_name, deadline, cancellation)?;
                    let (nested_name, synonym) = if family_kind == NodeKind::Command {
                        let command = match child {
                            SourceEntry::Directory(command) => command,
                            // The platform has no Commands/<Name>.xml owner file.
                            SourceEntry::RegularFile(_) => continue,
                            _ => return Err(unsafe_layout_entry()),
                        };
                        command
                            .validate_named_identity()
                            .map_err(|_| unsafe_layout_entry())?;
                        (child_name_text, None)
                    } else {
                        let Some(stem) = child_name_text.strip_suffix(".xml") else {
                            continue;
                        };
                        let SourceEntry::RegularFile(file) = child else {
                            return Err(unsafe_layout_entry());
                        };
                        let (_, synonym) = require_target_identity(self.read_target_identity(
                            &file,
                            &relative,
                            source,
                            family_kind.as_str(),
                            Some(stem),
                            deadline,
                            cancellation,
                        )?)?;
                        (stem, synonym)
                    };
                    add_path_match(
                        located,
                        find_document(
                            source,
                            &format!(
                                "{}:{owner_kind}.{logical_owner_name}.{}.{nested_name}",
                                source.name,
                                family_kind.as_str()
                            ),
                            family_kind.as_str(),
                            nested_name,
                            synonym.as_deref(),
                            &relative,
                        )?
                        .with_owner_descriptor(path_text(&owner_descriptor_relative)),
                    )?;
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn read_target_identity(
        &self,
        file: &SourceFile,
        relative: &Path,
        source: &LayoutFindSource<'_>,
        kind: &str,
        expected_name: Option<&str>,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<Option<(String, Option<String>)>, FindBuildError> {
        let mut evidence = DirectoryBuild {
            documents: Vec::new(),
            fact_bytes: 0,
            attempted_entries: 0,
            attempted_fact_bytes: 0,
            omissions: FindOmissions::default(),
            include_module_aliases: false,
            live: None,
            ranker: None,
            repeated_kind: None,
        };
        let head = self.read_descriptor_head(
            file,
            relative,
            source,
            &mut evidence,
            deadline,
            cancellation,
        )?;
        let head = head.ok_or_else(|| {
            FindBuildError::with_detail(
                RefusalDetail::SourceUnreadable,
                "resolve cannot read the requested descriptor",
            )
        })?;
        let (name, synonym) = descriptor_identity(&head);
        let Some(name) = name else {
            return Ok(None);
        };
        if expected_name.is_some_and(|expected| expected != name) {
            return Ok(None);
        }
        if !declares_owner(&head, kind, &name) {
            return Ok(None);
        }
        Ok(Some((name, synonym)))
    }

    fn add_source(
        &self,
        source: &LayoutFindSource<'_>,
        build: &mut DirectoryBuild,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), FindBuildError> {
        if matches!(
            source.kind,
            SourceSetKind::ExternalProcessor | SourceSetKind::ExternalReport
        ) {
            return self.add_external_source(source, build, deadline, cancellation);
        }
        let configuration = Path::new("Configuration.xml");
        let visit_configuration = build.enter_live_unit(source.name, "", "");
        let configuration_file = if !visit_configuration {
            None
        } else {
            match retain_optional_child(
                source.root,
                OsStr::new("Configuration.xml"),
                deadline,
                cancellation,
            ) {
                Ok(Some(SourceEntry::RegularFile(file))) => Some(file),
                Ok(Some(_)) => return Err(unsafe_layout_entry()),
                Ok(None) => None,
                Err(error) if error.is_local_unreadable() => {
                    build.record_omission(source.name, "descriptor_unreadable");
                    None
                }
                Err(error) => return Err(error),
            }
        };
        if let Some(file) = configuration_file {
            if let Some(head) = self.read_descriptor_head(
                &file,
                configuration,
                source,
                build,
                deadline,
                cancellation,
            )? {
                let (name, _) = descriptor_identity(&head);
                let synonyms = build.synonyms(&head, &file, source.name)?;
                self.push(
                    build,
                    source,
                    &format!("{}:Configuration", source.name),
                    NodeKind::Configuration.as_str(),
                    name.as_deref().unwrap_or("Configuration"),
                    &synonyms,
                    configuration,
                )?;
            }
        }
        let collections = immediate_names(
            source.root,
            self.collection_limit(build),
            deadline,
            cancellation,
            self.capacity_observer.as_deref(),
        )?;
        let mut kind_directories = HashMap::<&str, usize>::new();
        for entry in &collections {
            if let Some(layout) = entry.to_str().and_then(metadata_kind_by_directory) {
                *kind_directories.entry(layout.tag).or_default() += 1;
            }
        }
        let mut repeated_kinds = HashMap::<&str, HashSet<String>>::new();
        for entry in collections {
            find_checkpoint(deadline, cancellation)?;
            let Some(directory) = entry.to_str() else {
                continue;
            };
            if build.live.as_ref().is_some_and(|live| live.full()) {
                return Ok(());
            }
            if build
                .live
                .as_ref()
                .is_some_and(|live| live.before_directory(source.name, directory))
            {
                continue;
            }
            let Some(layout) = metadata_kind_by_directory(directory) else {
                continue;
            };
            build.repeated_kind = (kind_directories[layout.tag] > 1)
                .then(|| repeated_kinds.remove(layout.tag).unwrap_or_default());
            let collection =
                match retain_enumerated_child(source.root, &entry, deadline, cancellation)? {
                    SourceEntry::Directory(collection) => collection,
                    _ => return Err(unsafe_layout_entry()),
                };
            let mut proved_owners = HashMap::new();
            let mut owner_directories = Vec::new();
            let mut unsafe_owner_directories = HashSet::new();
            for owner in immediate_names(
                &collection,
                self.collection_limit(build),
                deadline,
                cancellation,
                self.capacity_observer.as_deref(),
            )? {
                find_checkpoint(deadline, cancellation)?;
                let Some(owner_name) = owner.to_str() else {
                    continue;
                };
                if build.live.is_some() {
                    if build.live.as_ref().is_some_and(|live| live.full()) {
                        return Ok(());
                    }
                    if !owner_name.ends_with(".xml")
                        || !build.enter_live_unit(source.name, directory, owner_name)
                    {
                        continue;
                    }
                }
                let owner_child =
                    match retain_enumerated_child(&collection, &owner, deadline, cancellation) {
                        Ok(child) => child,
                        Err(error)
                            if error.is_local_unreadable() && owner_name.ends_with(".xml") =>
                        {
                            build.record_omission(source.name, "descriptor_unreadable");
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                match owner_child {
                    SourceEntry::RegularFile(file) => {
                        let Some(stem) = owner_name.strip_suffix(".xml") else {
                            continue;
                        };
                        let relative = PathBuf::from(directory).join(owner_name);
                        // A file whose name looks like an object is not one:
                        // only a descriptor that declares the expected owner
                        // element and name enters the directory.
                        let Some(head) = self.read_descriptor_head(
                            &file,
                            &relative,
                            source,
                            build,
                            deadline,
                            cancellation,
                        )?
                        else {
                            continue;
                        };
                        if !declares_owner(&head, layout.tag, stem) {
                            continue;
                        }
                        // Read the owner once for both the translations and its nested
                        // fields. If the rest cannot be read, keep the proven header.
                        let inspect_fields = build.ranker.is_some() || build.live.is_some();
                        let full;
                        let xml = if !inspect_fields {
                            None
                        } else if head.len() < DESCRIPTOR_HEAD_BYTES {
                            Some(head.as_slice())
                        } else {
                            full = read_full_descriptor(&file, &head)?;
                            full.as_deref()
                        };
                        let parsed = xml.and_then(|xml| {
                            unica_source_designer::owner::parse_platform_xml_document(
                                &relative, xml,
                            )
                            .ok()
                        });
                        if inspect_fields && parsed.is_none() {
                            build.record_omission(source.name, "descriptor_unreadable");
                        }
                        let owner = parsed.as_ref().and_then(|(_, doc)| {
                            use unica_source_designer::owner::MD_CLASSES_NS;
                            doc.root_element()
                                .children()
                                .find(|n| n.has_tag_name((MD_CLASSES_NS, layout.tag)))
                        });
                        let synonyms = if build.ranker.is_some() {
                            owner.map_or_else(|| descriptor_synonyms(&head).0, owner_synonyms)
                        } else {
                            build.synonyms(&head, &file, source.name)?
                        };
                        let owner_at = format!("{}:{}.{stem}", source.name, layout.tag);
                        let document_index = build.documents.len();
                        self.push(
                            build, source, &owner_at, layout.tag, stem, &synonyms, &relative,
                        )?;
                        proved_owners.insert(
                            stem.to_string(),
                            (build.documents.len() > document_index).then_some(document_index),
                        );
                        if let Some(owner) = owner {
                            self.offer_nested_fields(
                                build, source, &owner_at, owner, &relative, true,
                            )?;
                        }

                        if build.live.is_some() {
                            match retain_optional_child(
                                &collection,
                                OsStr::new(stem),
                                deadline,
                                cancellation,
                            )? {
                                Some(SourceEntry::Directory(root)) => self.add_nested_families(
                                    source,
                                    build,
                                    &root,
                                    layout.tag,
                                    stem,
                                    &PathBuf::from(directory).join(stem),
                                    deadline,
                                    cancellation,
                                )?,
                                None => {}
                                Some(_) => return Err(unsafe_layout_entry()),
                            }
                        }
                    }
                    SourceEntry::Directory(owner_root) => {
                        if owner_name.ends_with(".xml") {
                            return Err(unsafe_layout_entry());
                        }
                        owner_directories.push((owner_name.to_string(), owner_root.identity()));
                    }
                    _ if owner_name.ends_with(".xml") => return Err(unsafe_layout_entry()),
                    SourceEntry::ReparsePoint | SourceEntry::Unsupported => {
                        // The descriptor is the proof that this directory is
                        // an owner. A linked or unsupported matching directory
                        // must not silently hide its nested objects.
                        unsafe_owner_directories.insert(owner_name.to_string());
                    }
                }
            }
            if unsafe_owner_directories
                .iter()
                .any(|name| proved_owners.contains_key(name))
            {
                return Err(unsafe_layout_entry());
            }
            for (owner_name, original_identity) in owner_directories {
                find_checkpoint(deadline, cancellation)?;
                if let Some(document_index) = proved_owners.get(&owner_name) {
                    let owner_root = match retain_enumerated_child(
                        &collection,
                        OsStr::new(&owner_name),
                        deadline,
                        cancellation,
                    )? {
                        SourceEntry::Directory(owner_root)
                            if owner_root.identity() == original_identity =>
                        {
                            owner_root
                        }
                        _ => return Err(unsafe_layout_entry()),
                    };
                    if build.include_module_aliases && layout.tag == "CommonModule" {
                        if let Some(document_index) = document_index {
                            let alias = match common_module_path(
                                &owner_root,
                                &PathBuf::from(directory).join(&owner_name),
                                None,
                                None,
                                deadline,
                                cancellation,
                            ) {
                                Ok(alias) => alias,
                                Err(error) if error.is_local_unreadable() => {
                                    find_checkpoint(deadline, cancellation)?;
                                    build.record_omission(source.name, "module_unreadable");
                                    None
                                }
                                Err(error) => return Err(error),
                            };
                            let alias = alias.map(|relative| FindPathAlias {
                                absolute: source
                                    .root
                                    .path()
                                    .join(&relative)
                                    .to_string_lossy()
                                    .into_owned(),
                                relative,
                            });
                            let next_total = build.fact_bytes.saturating_add(
                                alias.as_ref().map_or(0, FindPathAlias::estimated_bytes),
                            );
                            if next_total > self.max_total_fact_bytes {
                                return Err(FindBuildError::new(
                                    RefusalCode::ProviderLimitExceeded,
                                    "find directory exceeds the bounded workspace byte budget",
                                ));
                            }
                            build.fact_bytes = next_total;
                            build.documents[*document_index].set_path_alias(alias);
                        }
                    }
                    self.add_nested_families(
                        source,
                        build,
                        &owner_root,
                        layout.tag,
                        &owner_name,
                        &PathBuf::from(directory).join(&owner_name),
                        deadline,
                        cancellation,
                    )?;
                }
            }
            if let Some(seen) = build.repeated_kind.take() {
                repeated_kinds.insert(layout.tag, seen);
            }
        }
        Ok(())
    }

    /// An external processor or report keeps owner descriptors at
    /// the root of the source set.
    fn add_external_source(
        &self,
        source: &LayoutFindSource<'_>,
        build: &mut DirectoryBuild,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), FindBuildError> {
        let kind = if source.kind == SourceSetKind::ExternalProcessor {
            NodeKind::ExternalDataProcessor
        } else {
            NodeKind::ExternalReport
        };
        let mut names = HashSet::new();
        for entry in immediate_names(
            source.root,
            self.collection_limit(build),
            deadline,
            cancellation,
            self.capacity_observer.as_deref(),
        )? {
            find_checkpoint(deadline, cancellation)?;
            let Some(entry_name) = entry.to_str() else {
                continue;
            };
            let Some(_) = entry_name.strip_suffix(".xml") else {
                continue;
            };
            let file = match retain_enumerated_child(source.root, &entry, deadline, cancellation) {
                Ok(SourceEntry::RegularFile(file)) => file,
                Err(error) if error.is_local_unreadable() => {
                    build.record_omission(source.name, "descriptor_unreadable");
                    continue;
                }
                Err(error) => return Err(error),
                Ok(_) => return Err(unsafe_layout_entry()),
            };
            let relative = PathBuf::from(entry_name);
            // A Designer dump keeps `ConfigDumpInfo.xml` next to the owner
            // descriptor; only a file that declares the expected owner element
            // is an object.
            let Some(head) =
                self.read_descriptor_head(&file, &relative, source, build, deadline, cancellation)?
            else {
                continue;
            };
            let (Some(name), _) = descriptor_identity(&head) else {
                continue;
            };
            if !declares_owner(&head, kind.as_str(), &name) {
                continue;
            }
            let binding = unica_source_designer::external_artifact::ExternalArtifactBinding::new(
                source.kind,
                &name,
                &relative,
            )
            .map_err(|message| FindBuildError::new(RefusalCode::InvalidSource, message))?;
            if !names.insert(binding.name().to_string()) {
                return Err(FindBuildError::new(
                    RefusalCode::InvalidSource,
                    "external owner name is ambiguous",
                ));
            }
            let stem = binding.payload().as_os_str();
            let synonyms = build.synonyms(&head, &file, source.name)?;
            self.push(
                build,
                source,
                &format!("{}:{}.{}", source.name, kind.as_str(), binding.name()),
                kind.as_str(),
                binding.name(),
                &synonyms,
                &relative,
            )?;
            match retain_optional_child(source.root, stem, deadline, cancellation)? {
                Some(SourceEntry::Directory(owner_root)) => {
                    self.add_nested_families(
                        source,
                        build,
                        &owner_root,
                        kind.as_str(),
                        binding.name(),
                        binding.payload(),
                        deadline,
                        cancellation,
                    )?;
                }
                Some(_) => return Err(unsafe_layout_entry()),
                None => {}
            }
        }
        Ok(())
    }

    /// Forms and templates own a descriptor file; a command owns only its
    /// directory. Both are addressed straight from the layout.
    #[allow(clippy::too_many_arguments)]
    fn add_nested_families(
        &self,
        source: &LayoutFindSource<'_>,
        build: &mut DirectoryBuild,
        owner_root: &SourceDirectory,
        owner_kind: &str,
        owner_name: &str,
        owner_relative: &Path,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), FindBuildError> {
        for (family_directory, family_kind) in NESTED_FAMILIES {
            find_checkpoint(deadline, cancellation)?;
            let family = match retain_optional_child(
                owner_root,
                OsStr::new(family_directory),
                deadline,
                cancellation,
            )? {
                Some(SourceEntry::Directory(family)) => family,
                Some(_) => return Err(unsafe_layout_entry()),
                None => continue,
            };
            // A command is named by its directory and by a stray `.xml`
            // alike: the first of them in the listing is the command.
            let mut family_names = HashSet::new();
            for entry in immediate_names(
                &family,
                self.collection_limit(build),
                deadline,
                cancellation,
                self.capacity_observer.as_deref(),
            )? {
                find_checkpoint(deadline, cancellation)?;
                let Some(entry_name) = entry.to_str() else {
                    continue;
                };
                let child = match retain_enumerated_child(&family, &entry, deadline, cancellation) {
                    Ok(child) => child,
                    Err(error) if error.is_local_unreadable() && entry_name.ends_with(".xml") => {
                        build.record_omission(source.name, "descriptor_unreadable");
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                let (child_name, relative, descriptor) = match child {
                    SourceEntry::RegularFile(file) => {
                        let Some(stem) = entry_name.strip_suffix(".xml") else {
                            continue;
                        };
                        (
                            stem.to_string(),
                            owner_relative.join(family_directory).join(entry_name),
                            Some(file),
                        )
                    }
                    // A command has no descriptor file: its directory carries
                    // only the module, and the name is the directory itself.
                    SourceEntry::Directory(_) if family_kind == NodeKind::Command => (
                        entry_name.to_string(),
                        owner_relative.join(family_directory).join(entry_name),
                        None,
                    ),
                    _ if entry_name.ends_with(".xml") => return Err(unsafe_layout_entry()),
                    SourceEntry::ReparsePoint | SourceEntry::Unsupported
                        if family_kind == NodeKind::Command =>
                    {
                        return Err(unsafe_layout_entry());
                    }
                    _ => continue,
                };
                let synonyms = if family_kind == NodeKind::Command {
                    Vec::new()
                } else {
                    let file = descriptor.as_ref().expect("non-command has descriptor");
                    let Some(head) = self.read_descriptor_head(
                        file,
                        &relative,
                        source,
                        build,
                        deadline,
                        cancellation,
                    )?
                    else {
                        continue;
                    };
                    if !declares_owner(&head, family_kind.as_str(), &child_name) {
                        continue;
                    }
                    build.synonyms(&head, file, source.name)?
                };
                if !family_names.insert(child_name.clone()) {
                    continue;
                }
                self.push(
                    build,
                    source,
                    &format!(
                        "{}:{owner_kind}.{owner_name}.{}.{child_name}",
                        source.name,
                        family_kind.as_str()
                    ),
                    family_kind.as_str(),
                    &child_name,
                    &synonyms,
                    &relative,
                )?;
            }
        }
        Ok(())
    }

    fn offer_nested_fields(
        &self,
        build: &mut DirectoryBuild,
        source: &LayoutFindSource<'_>,
        owner_at: &str,
        owner: roxmltree::Node<'_, '_>,
        relative: &Path,
        include_sections: bool,
    ) -> Result<(), FindBuildError> {
        use unica_source_designer::owner::{metadata_artifact_property, MD_CLASSES_NS};
        let children = owner
            .children()
            .filter(|n| n.has_tag_name((MD_CLASSES_NS, "ChildObjects")))
            .flat_map(|n| n.children())
            .filter(|n| n.is_element() && n.tag_name().namespace() == Some(MD_CLASSES_NS));
        for child in children {
            let kind = child.tag_name().name();
            if !matches!(kind, "Attribute" | "Dimension")
                && !(include_sections && kind == "TabularSection")
            {
                continue;
            }
            let Some(name) = metadata_artifact_property(child, "Name") else {
                continue;
            };
            let at = format!("{owner_at}.{kind}.{name}");
            self.push(build, source, &at, kind, &name, &[], relative)?;
            if kind == "TabularSection" {
                self.offer_nested_fields(build, source, &at, child, relative, false)?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn push(
        &self,
        build: &mut DirectoryBuild,
        source: &LayoutFindSource<'_>,
        at: &str,
        kind: &str,
        name: &str,
        synonyms: &[String],
        relative: &Path,
    ) -> Result<(), FindBuildError> {
        if QualifiedAddress::parse(at).is_err() {
            // A directory entry whose name is not addressable is not an
            // object; the layout simply does not describe it.
            return Ok(());
        }
        if let Some(seen) = build.repeated_kind.as_mut() {
            if !seen.insert(at.to_string()) {
                return Ok(());
            }
        }
        if let Some(live) = build.live.as_mut() {
            live.offer(at, kind, name, synonyms.first().map(String::as_str));
            return Ok(());
        }
        let _ = source;
        let path = path_text(relative);
        let mut facts = vec![
            FindFact::new(FindFactKind::Name, name),
            FindFact::new(FindFactKind::ExportPath, &path),
        ];
        for synonym in synonyms.iter().filter(|value| value.as_str() != name) {
            facts.push(FindFact::new(FindFactKind::Synonym, synonym));
        }
        let title = synonyms.first().map_or(name, String::as_str);
        let document = FindDocument::new(at, kind, title, facts).with_path(path);
        if let Some(ranker) = build.ranker.as_mut() {
            build.attempted_entries = build.attempted_entries.saturating_add(1);
            build.attempted_fact_bytes = build
                .attempted_fact_bytes
                .saturating_add(document.estimated_identity_bytes());
            ranker.offer(document);
            return Ok(());
        }
        let next_total = build
            .fact_bytes
            .saturating_add(document.estimated_identity_bytes());
        build.attempted_entries = build.documents.len().saturating_add(1);
        build.attempted_fact_bytes = next_total;
        if build.documents.len() == self.max_documents {
            return Err(FindBuildError::new(
                RefusalCode::ProviderLimitExceeded,
                "find directory exceeds the bounded workspace entry limit",
            ));
        }
        if next_total > self.max_total_fact_bytes {
            return Err(FindBuildError::new(
                RefusalCode::ProviderLimitExceeded,
                "find directory exceeds the bounded workspace byte budget",
            ));
        }
        build.fact_bytes = next_total;
        build.documents.push(document);
        Ok(())
    }

    fn read_descriptor_head(
        &self,
        file: &SourceFile,
        relative: &Path,
        source: &LayoutFindSource<'_>,
        build: &mut DirectoryBuild,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<Option<Vec<u8>>, FindBuildError> {
        find_checkpoint(deadline, cancellation)?;
        file.validate_named_identity()
            .map_err(|_| unsafe_layout_entry())?;
        let head = (self.read_head)(file, relative);
        find_checkpoint(deadline, cancellation)?;
        file.validate_named_identity()
            .map_err(|_| unsafe_layout_entry())?;
        match head {
            Ok(head) => Ok(Some(head)),
            Err(DescriptorHeadReadError::Local(io::ErrorKind::NotFound)) => {
                Err(FindBuildError::new(
                    RefusalCode::ConcurrentChange,
                    "retained descriptor disappeared during reading",
                ))
            }
            Err(DescriptorHeadReadError::Local(io::ErrorKind::OutOfMemory)) => {
                Err(FindBuildError::new(
                    RefusalCode::ProviderUnavailable,
                    "find could not allocate the descriptor read buffer",
                ))
            }
            Err(DescriptorHeadReadError::Local(_)) => {
                build.record_omission(source.name, "descriptor_unreadable");
                Ok(None)
            }
            Err(DescriptorHeadReadError::Capability) => Err(FindBuildError::new(
                RefusalCode::ProviderUnavailable,
                "find could not retain a descriptor read handle",
            )),
        }
    }
}

/// Match the physical spelling through retained handles. The logical reader
/// proves the registrations and descriptor names after path ambiguity is settled.
fn locate_nested_subsystem_path(
    source: &LayoutFindSource<'_>,
    tail: &[&str],
    physical_names: Option<&[&OsStr]>,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
    located: &mut Option<FindDocument>,
) -> Result<(), FindBuildError> {
    let mut directory = source.root.clone();
    let mut relative = PathBuf::new();
    let mut address = format!("{}:", source.name);
    let kind = NodeKind::Subsystem.as_str();
    for (index, component) in tail.iter().enumerate() {
        let physical = physical_names.and_then(|names| names.get(index)).copied();
        let Some(entry) = matching_names(&directory, component, physical, deadline, cancellation)?
            .into_iter()
            .next()
        else {
            return Ok(());
        };
        let Some(name) = entry.to_str() else {
            return Ok(());
        };
        if index % 2 == 0 {
            let collection = OsStr::new("Subsystems");
            if !directory
                .child_names_equivalent(&entry, collection)
                .map_err(child_read_error)?
            {
                return Ok(());
            }
            relative.push(collection);
            if index != 0 {
                address.push('.');
            }
            address.push_str(kind);
            address.push('.');
        } else if index + 1 < tail.len() {
            relative.push(&entry);
            address.push_str(name);
        }
        match retain_enumerated_child(&directory, &entry, deadline, cancellation)? {
            SourceEntry::Directory(next) if index + 1 < tail.len() => directory = next,
            SourceEntry::RegularFile(file) if index + 1 == tail.len() => {
                let Some((stem, _)) = name.rsplit_once('.') else {
                    return Ok(());
                };
                let descriptor = format!("{stem}.xml");
                if !directory
                    .child_names_equivalent(&entry, OsStr::new(&descriptor))
                    .map_err(child_read_error)?
                {
                    return Ok(());
                }
                relative.push(descriptor);
                address.push_str(stem);
                file.validate_named_identity().map_err(child_read_error)?;
                return add_path_match(
                    located,
                    find_document(source, &address, kind, stem, None, &relative)?,
                );
            }
            _ => return Err(unsafe_layout_entry()),
        }
    }
    Ok(())
}

fn matching_names(
    directory: &SourceDirectory,
    normalized_name: &str,
    physical_name: Option<&OsStr>,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<Vec<std::ffi::OsString>, FindBuildError> {
    let mut found = Vec::new();
    let comparator = physical_name
        .map(|_| directory.child_name_comparator().map_err(child_read_error))
        .transpose()?;
    directory.visit_immediate_names(|name| {
        find_checkpoint(deadline, cancellation)?;
        let matches = if let (Some(physical_name), Some(comparator)) = (physical_name, &comparator)
        {
            comparator
                .names_equivalent(&name, physical_name)
                .map_err(child_read_error)?
        } else {
            name.to_str()
                .is_some_and(|name| name.to_lowercase() == normalized_name)
        };
        if matches {
            if !found.is_empty() {
                return Err(FindBuildError::new(
                    RefusalCode::BadValue,
                    "resolve path has case-insensitive filesystem ambiguity",
                ));
            }
            found.push(name);
        }
        Ok(())
    })?;
    Ok(found)
}

fn require_target_identity(
    identity: Option<(String, Option<String>)>,
) -> Result<(String, Option<String>), FindBuildError> {
    identity.ok_or_else(|| {
        FindBuildError::new(
            RefusalCode::InvalidSource,
            "resolve target descriptor does not declare the expected owner and name",
        )
    })
}

/// Path lookup names the descriptor facet; the name directory still names the form root.
fn form_descriptor_location(document: FindDocument) -> Result<FindDocument, FindBuildError> {
    if !matches!(document.kind(), "Form" | "CommonForm")
        || !document
            .placed_path()
            .is_some_and(|path| path.ends_with(".xml") && !path.ends_with("/Ext/Form.xml"))
    {
        return Ok(document);
    }
    let address = QualifiedAddress::parse(&format!("{}.Metadata", document.at()))
        .map_err(|_| unsafe_layout_entry())?;
    if address.form_metadata_owner().is_none() {
        return Err(unsafe_layout_entry());
    }
    let mut result = FindDocument::new(address.to_string(), "Metadata", document.at(), Vec::new())
        .with_path(document.placed_path().ok_or_else(unsafe_layout_entry)?);
    if let Some(descriptor) = document.owner_descriptor() {
        result = result.with_owner_descriptor(descriptor);
    }
    Ok(result)
}

fn find_document(
    source: &LayoutFindSource<'_>,
    at: &str,
    kind: &str,
    name: &str,
    synonym: Option<&str>,
    relative: &Path,
) -> Result<FindDocument, FindBuildError> {
    if QualifiedAddress::parse(at)
        .ok()
        .is_none_or(|address| address.source_set() != source.name)
    {
        return Err(FindBuildError::new(
            RefusalCode::InvalidSource,
            "resolve target has no valid logical address",
        ));
    }
    let path = path_text(relative);
    let mut facts = vec![
        FindFact::new(FindFactKind::Name, name),
        FindFact::new(FindFactKind::ExportPath, &path),
    ];
    if let Some(synonym) = synonym.filter(|value| !value.is_empty() && *value != name) {
        facts.push(FindFact::new(FindFactKind::Synonym, synonym));
    }
    let title = synonym.filter(|value| !value.is_empty()).unwrap_or(name);
    Ok(FindDocument::new(at, kind, title, facts).with_path(path))
}

fn add_path_match(
    located: &mut Option<FindDocument>,
    candidate: FindDocument,
) -> Result<(), FindBuildError> {
    if let Some(previous) = located {
        let previous_len = previous.placed_path().map_or(0, str::len);
        let candidate_len = candidate.placed_path().map_or(0, str::len);
        if candidate_len > previous_len {
            *previous = candidate;
        } else if candidate_len == previous_len
            && (previous.at() != candidate.at()
                || previous.placed_path() != candidate.placed_path())
        {
            return Err(FindBuildError::new(
                RefusalCode::BadValue,
                "resolve path matches multiple equally specific objects; use their logical address",
            ));
        }
    } else {
        *located = Some(candidate);
    }
    Ok(())
}

fn common_module_path(
    owner: &SourceDirectory,
    relative: &Path,
    physical_ext: Option<&OsStr>,
    physical_module: Option<&OsStr>,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<Option<String>, FindBuildError> {
    if let Some(physical_ext) = physical_ext {
        if !owner
            .child_names_equivalent(physical_ext, OsStr::new("Ext"))
            .map_err(child_read_error)?
        {
            return Ok(None);
        }
    }
    let ext = match retain_optional_child(owner, OsStr::new("Ext"), deadline, cancellation)? {
        Some(SourceEntry::Directory(ext)) => ext,
        None => return Ok(None),
        Some(_) => return Err(unsafe_layout_entry()),
    };
    if let Some(physical_module) = physical_module {
        if !ext
            .child_names_equivalent(physical_module, OsStr::new("Module.bsl"))
            .map_err(child_read_error)?
        {
            return Ok(None);
        }
    }
    match retain_optional_child(&ext, OsStr::new("Module.bsl"), deadline, cancellation)? {
        Some(SourceEntry::RegularFile(file)) => {
            file.validate_named_identity()
                .map_err(|_| unsafe_layout_entry())?;
            ext.validate_named_identity()
                .map_err(|_| unsafe_layout_entry())?;
            owner
                .validate_named_identity()
                .map_err(|_| unsafe_layout_entry())?;
            find_checkpoint(deadline, cancellation)?;
            Ok(Some(path_text(&relative.join("Ext/Module.bsl"))))
        }
        None => Ok(None),
        Some(_) => Err(unsafe_layout_entry()),
    }
}

fn common_module_query_matches(source: &LayoutFindSource<'_>, query: &str, relative: &str) -> bool {
    let query_normalized = normalize_layout_path(query);
    let absolute = normalize_layout_path(&source.root.path().join(relative).to_string_lossy());
    if query_normalized == absolute {
        return true;
    }
    if layout_path_is_absolute(query, &query_normalized) {
        return false;
    }
    query_normalized == normalize_layout_path(relative)
        || absolute
            .strip_suffix(&query_normalized)
            .is_some_and(|prefix| prefix.ends_with('/'))
}

fn layout_path_is_absolute(query: &str, normalized: &str) -> bool {
    let bytes = normalized.as_bytes();
    Path::new(query).is_absolute()
        || normalized.starts_with("//")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'/')
}

fn source_path_ends_with_query(source: &LayoutFindSource<'_>, query: &str, relative: &str) -> bool {
    let candidate = normalize_layout_path(&source.root.path().join(relative).to_string_lossy());
    candidate == query
        || candidate
            .strip_suffix(query)
            .is_some_and(|prefix| prefix.ends_with('/'))
}

fn source_path_matches_query(source: &LayoutFindSource<'_>, query: &str, relative: &str) -> bool {
    query == relative || source_path_ends_with_query(source, query, relative)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AbsoluteTargetWitness {
    identity: FileIdentity,
    relative: PathBuf,
}

/// Compare the ancestor at the retained root's depth by its no-follow
/// identity. This accepts real case-insensitive aliases without folding two
/// distinct roots on a case-sensitive filesystem into one source.
fn absolute_query_relative_path(
    source: &LayoutFindSource<'_>,
    query: &str,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<Option<PathBuf>, FindBuildError> {
    let query_path = Path::new(query);
    let root_depth = source.root.path().components().count();
    for ancestor in query_path.ancestors() {
        find_checkpoint(deadline, cancellation)?;
        if ancestor.components().count() != root_depth {
            continue;
        }
        // At each component, the *query* parent's real filesystem policy
        // decides name equivalence. This avoids opening a foreign A/a parent
        // on a case-sensitive FS and also accepts physical Unicode aliases.
        let source_prefixes = source.root.path().ancestors().collect::<Vec<_>>();
        let query_prefixes = ancestor.ancestors().collect::<Vec<_>>();
        if source_prefixes.len() != query_prefixes.len() {
            return Ok(None);
        }
        let mut prefixes = source_prefixes
            .iter()
            .rev()
            .zip(query_prefixes.iter().rev());
        let Some((source_anchor, query_anchor)) = prefixes.next() else {
            return Ok(None);
        };
        if source_anchor
            .to_str()
            .zip(query_anchor.to_str())
            .is_none_or(|(source, query)| {
                normalize_layout_path(source) != normalize_layout_path(query)
            })
        {
            return Ok(None);
        }
        let mut current =
            unica_workspace::read::open_source_directory(query_anchor).map_err(child_read_error)?;
        for (source_prefix, query_prefix) in prefixes {
            find_checkpoint(deadline, cancellation)?;
            let (Some(source_name), Some(query_name)) =
                (source_prefix.file_name(), query_prefix.file_name())
            else {
                return Ok(None);
            };
            if !current
                .child_names_equivalent(source_name, query_name)
                .map_err(child_read_error)?
            {
                return Ok(None);
            }
            current = match retain_optional_child(&current, query_name, deadline, cancellation)? {
                Some(SourceEntry::Directory(child)) => {
                    child.validate_named_identity().map_err(child_read_error)?;
                    child
                }
                None => {
                    return Err(FindBuildError::new(
                        RefusalCode::ConcurrentChange,
                        "resolve source root changed during path lookup",
                    ));
                }
                Some(_) => return Err(unsafe_layout_entry()),
            };
        }
        if current.identity() != source.root.identity() {
            return Err(FindBuildError::new(
                RefusalCode::ConcurrentChange,
                "resolve source root changed during path lookup",
            ));
        }
        let relative = query_path
            .strip_prefix(ancestor)
            .map_err(|_| unsafe_layout_entry())?;
        return Ok(Some(relative.to_path_buf()));
    }
    Ok(None)
}

fn nested_subsystem_path(parts: &[&str]) -> bool {
    // The final component is the descriptor, not a traversed directory.
    (4..=SOURCE_TREE_TRAVERSAL_MAX_DEPTH + 1).contains(&parts.len())
        && parts.len().is_multiple_of(2)
        && parts.last().is_some_and(|name| name.ends_with(".xml"))
        && parts.iter().step_by(2).all(|part| *part == "subsystems")
}

fn point_path_depths<'a>(parts: &'a [&'a str]) -> impl DoubleEndedIterator<Item = usize> + 'a {
    (1..=parts.len().min(SOURCE_TREE_TRAVERSAL_MAX_DEPTH + 1)).filter(|&depth| {
        depth <= MAX_POINT_PATH_DEPTH || nested_subsystem_path(&parts[parts.len() - depth..])
    })
}

fn is_nested_subsystem_relative_path(relative: &Path) -> bool {
    let normalized = normalize_layout_path(&relative.to_string_lossy());
    let parts = normalized.split('/').collect::<Vec<_>>();
    nested_subsystem_path(&parts)
}

/// The selected source retains exactly the requested target through its own
/// root; unrelated source trees and their descriptors are not consulted.
fn retain_absolute_target(
    source: &LayoutFindSource<'_>,
    relative: &Path,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<Option<AbsoluteTargetWitness>, FindBuildError> {
    let depth = relative.components().count();
    if !(1..=MAX_POINT_PATH_DEPTH).contains(&depth) && !is_nested_subsystem_relative_path(relative)
    {
        return Ok(None);
    }
    let mut current = source.root.clone();
    for (index, component) in relative.components().enumerate() {
        let std::path::Component::Normal(name) = component else {
            return Ok(None);
        };
        let child = retain_optional_child(&current, name, deadline, cancellation)?;
        if index + 1 == depth {
            let identity = match child {
                Some(SourceEntry::Directory(child)) => {
                    child
                        .validate_named_identity()
                        .map_err(|_| unsafe_layout_entry())?;
                    child.identity()
                }
                Some(SourceEntry::RegularFile(child)) => {
                    child
                        .validate_named_identity()
                        .map_err(|_| unsafe_layout_entry())?;
                    child.identity()
                }
                None => return Ok(None),
                Some(_) => return Err(unsafe_layout_entry()),
            };
            return Ok(Some(AbsoluteTargetWitness {
                identity,
                relative: relative.to_path_buf(),
            }));
        }
        current = match child {
            Some(SourceEntry::Directory(child)) => child,
            None => return Ok(None),
            Some(_) => return Err(unsafe_layout_entry()),
        };
    }
    Ok(None)
}

fn absolute_query_witness(
    source: &LayoutFindSource<'_>,
    query: &str,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<Option<AbsoluteTargetWitness>, FindBuildError> {
    let Some(relative) = absolute_query_relative_path(source, query, deadline, cancellation)?
    else {
        return Ok(None);
    };
    retain_absolute_target(source, &relative, deadline, cancellation)
}

fn absolute_query_matches_placement(
    source: &LayoutFindSource<'_>,
    witness: &AbsoluteTargetWitness,
    placed_path: &str,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<bool, FindBuildError> {
    let requested = witness.relative.components().collect::<Vec<_>>();
    let placed = Path::new(placed_path).components().collect::<Vec<_>>();
    let depth = requested.len();
    if depth != placed.len() {
        return Ok(false);
    }
    let mut parent = source.root.clone();
    for (index, (requested, placed)) in requested.iter().zip(&placed).enumerate() {
        let (std::path::Component::Normal(requested), std::path::Component::Normal(placed)) =
            (requested, placed)
        else {
            return Ok(false);
        };
        if !parent
            .child_names_equivalent(requested, placed)
            .map_err(child_read_error)?
        {
            return Ok(false);
        }
        if index + 1 != depth {
            parent = match retain_optional_child(&parent, requested, deadline, cancellation)? {
                Some(SourceEntry::Directory(next)) => next,
                None => return Ok(false),
                Some(_) => return Err(unsafe_layout_entry()),
            };
        }
    }
    let placed_absolute = source.root.path().join(placed_path);
    let Some(placed_absolute) = placed_absolute.to_str() else {
        return Ok(false);
    };
    Ok(
        absolute_query_witness(source, placed_absolute, deadline, cancellation)?
            .is_some_and(|placed| placed.identity == witness.identity),
    )
}

fn read_descriptor_head_prefix(
    file: &SourceFile,
    _relative: &Path,
) -> Result<Vec<u8>, DescriptorHeadReadError> {
    use io::{Read, Seek, SeekFrom};

    let mut handle = file
        .try_clone_file()
        .map_err(|_| DescriptorHeadReadError::Capability)?;
    handle
        .seek(SeekFrom::Start(0))
        .map_err(|error| DescriptorHeadReadError::Local(error.kind()))?;
    let mut head = Vec::new();
    handle
        .take(DESCRIPTOR_HEAD_BYTES as u64)
        .read_to_end(&mut head)
        .map_err(|error| DescriptorHeadReadError::Local(error.kind()))?;
    Ok(head)
}

fn retain_optional_child(
    directory: &SourceDirectory,
    name: &OsStr,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<Option<SourceEntry>, FindBuildError> {
    find_checkpoint(deadline, cancellation)?;
    match directory.retain_immediate_child_nofollow(name) {
        Ok(child) => Ok(Some(child)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(child_read_error(error)),
    }
}

fn retain_enumerated_child(
    directory: &SourceDirectory,
    name: &OsStr,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<SourceEntry, FindBuildError> {
    find_checkpoint(deadline, cancellation)?;
    directory
        .retain_immediate_child_nofollow(name)
        .map_err(child_read_error)
}

fn child_read_error(error: io::Error) -> FindBuildError {
    if error.kind() == io::ErrorKind::PermissionDenied {
        return FindBuildError::with_detail(
            RefusalDetail::SourceUnreadable,
            "find source layout changed or could not be read safely",
        );
    }
    let code = match error.kind() {
        io::ErrorKind::NotFound => RefusalCode::ConcurrentChange,
        _ => RefusalCode::InvalidSource,
    };
    FindBuildError::new(
        code,
        "find source layout changed or could not be read safely",
    )
}

fn unsafe_layout_entry() -> FindBuildError {
    FindBuildError::new(
        RefusalCode::InvalidSource,
        "find source layout has an unexpected entry type",
    )
}

fn immediate_names(
    directory: &SourceDirectory,
    maximum_entries: Option<usize>,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
    observer: Option<&CapacityObserver>,
) -> Result<Vec<std::ffi::OsString>, FindBuildError> {
    directory
        .read_immediate_names_with_limit(maximum_entries, || {
            find_checkpoint(deadline, cancellation)
                .map_err(|error| std::io::Error::other(error.to_string()))
        })
        .inspect(|names| {
            if let Some(observer) = observer {
                observer.record_find_collection(names.len() as u64, true);
            }
        })
        .map_err(|error| {
            if cancellation.is_cancelled() {
                FindBuildError::new(RefusalCode::Cancelled, "find directory build was cancelled")
            } else if deadline.is_elapsed() {
                FindBuildError::new(
                    RefusalCode::DeadlineExceeded,
                    "find directory build deadline elapsed",
                )
            } else if error.kind() == io::ErrorKind::PermissionDenied {
                FindBuildError::with_detail(
                    RefusalDetail::SourceUnreadable,
                    "find could not read the source layout",
                )
            } else if error.kind() == io::ErrorKind::FileTooLarge {
                if let Some(observer) = observer {
                    // Only a bounded listing refuses for its size.
                    if let Some(entries) = maximum_entries {
                        observer.record_find_collection(entries as u64 + 1, false);
                    }
                }
                FindBuildError::new(
                    RefusalCode::ProviderLimitExceeded,
                    "find source collection exceeds the bounded entry limit",
                )
            } else {
                FindBuildError::new(
                    RefusalCode::ProviderUnavailable,
                    "find could not read the source layout",
                )
            }
        })
}

/// Whether a descriptor head declares the expected owner element and name.
fn declares_owner(head: &[u8], kind: &str, name: &str) -> bool {
    let text = String::from_utf8_lossy(head);
    // XML allows any whitespace between the element name and its attributes,
    // and a pretty-printed descriptor may put the uuid on the next line.
    let open = format!("<{kind}");
    let opens = text.match_indices(&open).any(|(offset, _)| {
        matches!(
            text.as_bytes().get(offset + open.len()),
            Some(b'>' | b' ' | b'\t' | b'\r' | b'\n')
        )
    });
    opens && between(&text, "<Name>", "</Name>").is_some_and(|declared| declared == name)
}

fn read_full_descriptor(file: &SourceFile, head: &[u8]) -> Result<Option<Vec<u8>>, FindBuildError> {
    let full = file.read_bounded(super::debug_sources::MAX_DESCRIPTOR_BYTES);
    file.validate_named_identity()
        .map_err(|_| unsafe_layout_entry())?;
    match full {
        Ok(xml) if xml.starts_with(head) => Ok(Some(xml)),
        Ok(_) => Err(FindBuildError::new(
            RefusalCode::ConcurrentChange,
            "descriptor changed while reading translations",
        )),
        Err(_) => Ok(None),
    }
}

fn owner_synonyms(owner: roxmltree::Node<'_, '_>) -> Vec<String> {
    use unica_metadata_designer::info_projection::{
        direct_child_with_namespace, strict_localized_text,
    };
    use unica_source_designer::owner::MD_CLASSES_NS;
    direct_child_with_namespace(owner, MD_CLASSES_NS, "Properties")
        .and_then(|p| direct_child_with_namespace(p, MD_CLASSES_NS, "Synonym"))
        .into_iter()
        .flat_map(strict_localized_text)
        .map(|translation| translation.content.trim().to_owned())
        .filter(|value| !value.is_empty())
        .collect()
}

/// Read just the owner's translations. A descriptor head may end before
/// the document does. Never borrow a label from a child or another property.
fn descriptor_synonyms(head: &[u8]) -> (Vec<String>, bool) {
    use unica_source_designer::owner::MD_CLASSES_NS;
    use unica_xml_format::localized::DATA_CORE_NS;
    use xml::reader::{ParserConfig, XmlEvent};

    let mut translations = Vec::new();
    let mut depth = 0;
    let mut content = String::new();
    let mut reader = ParserConfig::new().create_reader(head);
    while let Ok(event) = reader.next() {
        match event {
            XmlEvent::StartElement { name, .. } => {
                let md = name.namespace.as_deref() == Some(MD_CLASSES_NS);
                let core = name.namespace.as_deref() == Some(DATA_CORE_NS);
                let follows_path = match depth {
                    0 => md && name.local_name == "MetaDataObject",
                    1 => md,
                    2 => md && name.local_name == "Properties",
                    3 => md && name.local_name == "Synonym",
                    4 => core && name.local_name == "item",
                    5 => core && name.local_name == "content",
                    _ => false,
                };
                if follows_path {
                    depth += 1;
                } else if reader.skip().is_err() {
                    break;
                }
            }
            XmlEvent::Characters(text) | XmlEvent::CData(text) if depth == 6 => {
                content.push_str(&text)
            }
            XmlEvent::EndElement { .. } => {
                if depth == 6 {
                    let value = content.trim();
                    if !value.is_empty() {
                        translations.push(value.to_owned());
                    }
                    content.clear();
                }
                if depth <= 4 {
                    return (translations, true);
                }
                depth -= 1;
            }
            XmlEvent::EndDocument => return (translations, true),
            _ => {}
        }
    }
    (translations, false)
}

fn descriptor_identity(head: &[u8]) -> (Option<String>, Option<String>) {
    let text = String::from_utf8_lossy(head);
    let name = between(&text, "<Name>", "</Name>").map(str::to_string);
    let synonym = text.find("<Synonym>").and_then(|start| {
        let rest = &text[start..];
        between(rest, "<v8:content>", "</v8:content>").map(str::to_string)
    });
    (name, synonym)
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = text.find(open)? + open.len();
    let end = text[start..].find(close)? + start;
    Some(text[start..end].trim()).filter(|value| !value.is_empty())
}

fn path_text(relative: &Path) -> String {
    relative
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect::<Vec<_>>()
        .join("/")
}

fn find_checkpoint(
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<(), FindBuildError> {
    if cancellation.is_cancelled() {
        return Err(FindBuildError::new(
            RefusalCode::Cancelled,
            "find directory build was cancelled",
        ));
    }
    if deadline.is_elapsed() {
        return Err(FindBuildError::new(
            RefusalCode::DeadlineExceeded,
            "find directory build deadline elapsed",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{LayoutFindSource, WorkspaceFindDirectoryBuilder, DESCRIPTOR_HEAD_BYTES};
    use crate::application::v13::find::FindRequest;
    use crate::infrastructure::capacity_observation::CapacityObserver;
    use std::fs;
    use std::io;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;
    use unica_refusal::RefusalCode;

    use unica_source_contract::SourceSetKind;
    use unica_work_control::cancellation::CancellationToken;
    use unica_work_control::provider_deadline::ProviderDeadline;

    fn write(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn owner(name: &str, kind: &str, synonym: &str, children: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" version="2.20">
  <{kind} uuid="10000000-0000-4000-8000-000000000001">
    <Properties><Name>{name}</Name><Synonym><v8:item><v8:lang>ru</v8:lang><v8:content>{synonym}</v8:content></v8:item></Synonym></Properties>
    <ChildObjects>{children}</ChildObjects>
  </{kind}>
</MetaDataObject>"#
        )
    }

    struct Fixture {
        _root: tempfile::TempDir,
        source: std::path::PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let source = root.path().canonicalize().unwrap().join("src");
            write(
                &source.join("Configuration.xml"),
                &owner(
                    "Магазин",
                    "Configuration",
                    "Магазин",
                    "<Catalog>Валюты</Catalog>",
                ),
            );
            write(
                &source.join("Catalogs/Валюты.xml"),
                &owner(
                    "Валюты",
                    "Catalog",
                    "Валюты и курсы",
                    "<Form>ФормаЭлемента</Form>",
                ),
            );
            write(
                &source.join("Catalogs/Валюты/Forms/ФормаЭлемента.xml"),
                &owner("ФормаЭлемента", "Form", "Форма элемента", ""),
            );
            write(
                &source.join("Catalogs/Валюты/Templates/Печать.xml"),
                &owner("Печать", "Template", "Печатная форма", ""),
            );
            write(
                &source.join("Catalogs/Валюты/Commands/Обновить/Ext/CommandModule.bsl"),
                "&AtClient\nProcedure CommandProcessing()\nEndProcedure\n",
            );
            // Module bodies must not be read by the directory at all.
            write(
                &source.join("Catalogs/Валюты/Ext/ObjectModule.bsl"),
                "Procedure СекретныйМетод()\nEndProcedure\n",
            );
            Self {
                _root: root,
                source,
            }
        }

        fn directory_for_paths(&self) -> crate::application::v13::find::FindIndex {
            let root = unica_workspace::read::open_source_directory(&self.source).unwrap();
            WorkspaceFindDirectoryBuilder::default()
                .build_for_path(
                    &[LayoutFindSource::new(
                        "main",
                        SourceSetKind::Configuration,
                        &root,
                    )],
                    ProviderDeadline::from_budget(Duration::from_secs(7)),
                    &CancellationToken::new(),
                )
                .unwrap()
        }

        fn directory(&self) -> crate::application::v13::find::FindIndex {
            let root = unica_workspace::read::open_source_directory(&self.source).unwrap();
            WorkspaceFindDirectoryBuilder::default()
                .build(
                    &[LayoutFindSource::new(
                        "main",
                        SourceSetKind::Configuration,
                        &root,
                    )],
                    ProviderDeadline::from_budget(Duration::from_secs(7)),
                    &CancellationToken::new(),
                )
                .unwrap()
        }
    }

    fn single(index: &crate::application::v13::find::FindIndex, query: &str) -> (String, String) {
        let found = index.find(FindRequest::new(query).unwrap());
        let candidate = found
            .candidates()
            .first()
            .unwrap_or_else(|| panic!("{query}: {found:?}"));
        assert!(!found.is_nearest(), "{query}: {found:?}");
        (
            candidate.at().to_string(),
            candidate.path().unwrap_or_default().to_string(),
        )
    }

    /// rule: INV.SOURCE.FIND-IDENTITY-ONLY
    #[test]
    fn a_name_resolves_to_the_address_and_the_file_that_carries_it() {
        let index = Fixture::new().directory();
        for (query, at, path) in [
            ("Валюты", "main:Catalog.Валюты", "Catalogs/Валюты.xml"),
            (
                "main:Catalog.Валюты",
                "main:Catalog.Валюты",
                "Catalogs/Валюты.xml",
            ),
            (
                "ФормаЭлемента",
                "main:Catalog.Валюты.Form.ФормаЭлемента",
                "Catalogs/Валюты/Forms/ФормаЭлемента.xml",
            ),
            (
                "Печать",
                "main:Catalog.Валюты.Template.Печать",
                "Catalogs/Валюты/Templates/Печать.xml",
            ),
            (
                "Обновить",
                "main:Catalog.Валюты.Command.Обновить",
                "Catalogs/Валюты/Commands/Обновить",
            ),
            ("Магазин", "main:Configuration", "Configuration.xml"),
        ] {
            assert_eq!(single(&index, query), (at.to_string(), path.to_string()));
        }
    }

    #[test]
    fn the_bridge_locates_a_path_and_an_address_without_guessing() {
        let index = Fixture::new().directory();
        for query in [
            "Catalogs/Валюты.xml",
            "src/Catalogs/Валюты.xml",
            "/home/user/project/src/Catalogs/Валюты.xml",
        ] {
            let located = index
                .locate_path(query)
                .unwrap_or_else(|| panic!("{query} must locate its owner"));
            assert_eq!(located.owner.at(), "main:Catalog.Валюты", "{query}");
        }
        // Хвост принимается только целиком, посегментно: иначе «Валюты.xml»
        // притянул бы «НеВалюты.xml».
        assert!(index.locate_path("алюты.xml").is_none());
        assert!(index.locate_path("Catalogs/Нет.xml").is_none());

        let located = index
            .locate_address("main:Catalog.Валюты")
            .expect("an address locates its own place");
        assert_eq!(located.placed_path(), Some("Catalogs/Валюты.xml"));
        // Мост не гадает: близкого адреса для него не существует.
        assert!(index.locate_address("main:Catalog.Валют").is_none());
    }

    /// rule: INV.SOURCE.FIND-IDENTITY-ONLY
    /// rule: INV.SOURCE.RESOLVED-RESOURCE-IDENTITY
    #[test]
    fn a_common_module_file_resolves_to_its_owner_without_becoming_a_name_fact() {
        let fixture = Fixture::new();
        write(
            &fixture.source.join("CommonModules/Main.xml"),
            &owner("Main", "CommonModule", "Main", ""),
        );
        write(
            &fixture.source.join("CommonModules/Main/Ext/Module.bsl"),
            "Procedure HiddenSymbol()\nEndProcedure\n",
        );
        let index = fixture.directory_for_paths();
        let absolute = fixture.source.join("CommonModules/Main/Ext/Module.bsl");
        for path in [
            "CommonModules/Main/Ext/Module.bsl",
            "src/CommonModules/Main/Ext/Module.bsl",
            absolute.to_str().unwrap(),
        ] {
            let found = index.locate_path(path).expect("existing module file");
            assert_eq!(found.owner.at(), "main:CommonModule.Main");
            assert_eq!(found.path, "CommonModules/Main/Ext/Module.bsl");
        }
        assert_eq!(
            single(&index, "Main"),
            (
                "main:CommonModule.Main".into(),
                "CommonModules/Main.xml".into()
            )
        );
        assert_eq!(
            index
                .find(
                    FindRequest::new("Main")
                        .unwrap()
                        .with_kind("CommonModule")
                        .unwrap()
                )
                .candidates()
                .len(),
            1
        );
        for query in ["Module.bsl", "HiddenSymbol"] {
            assert!(index.find(FindRequest::new(query).unwrap()).is_nearest());
        }
        assert_eq!(
            index
                .locate_address("main:CommonModule.Main")
                .unwrap()
                .placed_path(),
            Some("CommonModules/Main.xml")
        );
    }

    #[test]
    fn a_common_module_alias_requires_both_the_descriptor_and_the_file() {
        let fixture = Fixture::new();
        write(
            &fixture.source.join("CommonModules/Main.xml"),
            &owner("Main", "CommonModule", "Main", ""),
        );
        assert!(fixture
            .directory_for_paths()
            .locate_path("CommonModules/Main/Ext/Module.bsl")
            .is_none());
        for directory in ["CommonModules/Main", "CommonModules/Main/Ext"] {
            fs::create_dir_all(fixture.source.join(directory)).unwrap();
            let index = fixture.directory_for_paths();
            assert!(index
                .locate_path("CommonModules/Main/Ext/Module.bsl")
                .is_none());
            assert!(index.locate_address("main:CommonModule.Main").is_some());
        }
        fs::remove_file(fixture.source.join("CommonModules/Main.xml")).unwrap();
        write(
            &fixture.source.join("CommonModules/Main/Ext/Module.bsl"),
            "",
        );
        let index = fixture.directory_for_paths();
        assert!(index
            .locate_path("CommonModules/Main/Ext/Module.bsl")
            .is_none());
        assert!(index.locate_address("main:CommonModule.Main").is_none());
    }

    #[test]
    fn a_common_module_alias_is_not_chosen_between_source_sets() {
        let fixture = Fixture::new();
        write(
            &fixture.source.join("CommonModules/Main.xml"),
            &owner("Main", "CommonModule", "Main", ""),
        );
        write(
            &fixture.source.join("CommonModules/Main/Ext/Module.bsl"),
            "",
        );
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let index = WorkspaceFindDirectoryBuilder::default()
            .build_for_path(
                &[
                    LayoutFindSource::new("main", SourceSetKind::Configuration, &root),
                    LayoutFindSource::new("other", SourceSetKind::Extension, &root),
                ],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap();
        assert!(index
            .locate_path("CommonModules/Main/Ext/Module.bsl")
            .is_none());
        assert!(index.locate_address("main:CommonModule.Main").is_some());
        assert!(index.locate_address("other:CommonModule.Main").is_some());
        assert_eq!(
            index
                .locate_path("CommonModules/Main.xml")
                .unwrap()
                .owner
                .at(),
            "other:CommonModule.Main"
        );
    }

    #[test]
    fn an_absolute_common_module_alias_identifies_its_source_root() {
        let main = Fixture::new();
        let extension = main.source.join("src/extension");
        for source in [&main.source, &extension] {
            write(
                &source.join("CommonModules/Main.xml"),
                &owner("Main", "CommonModule", "Main", ""),
            );
            write(&source.join("CommonModules/Main/Ext/Module.bsl"), "");
        }
        let main_root = unica_workspace::read::open_source_directory(&main.source).unwrap();
        let extension_root = unica_workspace::read::open_source_directory(&extension).unwrap();
        let index = WorkspaceFindDirectoryBuilder::default()
            .build_for_path(
                &[
                    LayoutFindSource::new("main", SourceSetKind::Configuration, &main_root),
                    LayoutFindSource::new("extension", SourceSetKind::Extension, &extension_root),
                ],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap();
        assert!(index
            .locate_path("CommonModules/Main/Ext/Module.bsl")
            .is_none());
        for (source, expected) in [
            (&main.source, "main:CommonModule.Main"),
            (&extension, "extension:CommonModule.Main"),
        ] {
            let path = source.join("CommonModules/Main/Ext/Module.bsl");
            for query in [path.clone(), fs::canonicalize(&path).unwrap()] {
                let found = index
                    .locate_path(query.to_str().unwrap())
                    .expect("absolute alias selects its source");
                assert_eq!(found.owner.at(), expected);
                assert_eq!(found.path, "CommonModules/Main/Ext/Module.bsl");
            }
        }
        let found = index
            .locate_path("src/extension/CommonModules/Main/Ext/Module.bsl")
            .expect("workspace-relative alias selects its source");
        assert_eq!(found.owner.at(), "extension:CommonModule.Main");
        assert_eq!(found.path, "CommonModules/Main/Ext/Module.bsl");
        assert!(index
            .locate_path("missing-prefix/CommonModules/Main/Ext/Module.bsl")
            .is_none());
        assert!(index.locate_path("Module.bsl").is_none());
        assert!(index.locate_path("Main/Ext/Module.bsl").is_none());
        let outside = tempfile::tempdir().unwrap();
        assert!(index
            .locate_path(
                outside
                    .path()
                    .join("CommonModules/Main/Ext/Module.bsl")
                    .to_str()
                    .unwrap()
            )
            .is_none());
    }

    #[test]
    fn a_common_module_alias_consumes_the_directory_byte_budget() {
        let root = tempfile::tempdir().unwrap();
        write(
            &root.path().join("CommonModules/Main.xml"),
            &owner("Main", "CommonModule", "Main", ""),
        );
        let capability =
            unica_workspace::read::open_source_directory(&root.path().canonicalize().unwrap())
                .unwrap();
        let sources = [LayoutFindSource::new(
            "main",
            SourceSetKind::Configuration,
            &capability,
        )];
        let deadline = ProviderDeadline::from_budget(Duration::from_secs(7));
        let cancellation = CancellationToken::new();
        let baseline = WorkspaceFindDirectoryBuilder::default()
            .build_for_path(&sources, deadline, &cancellation)
            .unwrap();
        let bytes = baseline
            .locate_address("main:CommonModule.Main")
            .unwrap()
            .estimated_identity_bytes();
        WorkspaceFindDirectoryBuilder::with_limits(1, bytes)
            .build_for_path(&sources, deadline, &cancellation)
            .unwrap();
        write(&root.path().join("CommonModules/Main/Ext/Module.bsl"), "");
        let failure = WorkspaceFindDirectoryBuilder::with_limits(1, bytes)
            .build_for_path(&sources, deadline, &cancellation)
            .unwrap_err();
        assert_eq!(failure.code(), RefusalCode::ProviderLimitExceeded);
        let index = WorkspaceFindDirectoryBuilder::with_limits(
            1,
            bytes
                + "CommonModules/Main/Ext/Module.bsl".len()
                + capability
                    .path()
                    .join("CommonModules/Main/Ext/Module.bsl")
                    .to_string_lossy()
                    .len(),
        )
        .build_for_path(&sources, deadline, &cancellation)
        .unwrap();
        assert!(index
            .locate_path("CommonModules/Main/Ext/Module.bsl")
            .is_some());
    }

    #[test]
    fn a_nonregular_common_module_alias_refuses_the_layout() {
        let fixture = Fixture::new();
        write(
            &fixture.source.join("CommonModules/Main.xml"),
            &owner("Main", "CommonModule", "Main", ""),
        );
        fs::create_dir_all(fixture.source.join("CommonModules/Main/Ext/Module.bsl")).unwrap();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let sources = [LayoutFindSource::new(
            "main",
            SourceSetKind::Configuration,
            &root,
        )];
        let deadline = ProviderDeadline::from_budget(Duration::from_secs(7));
        let cancellation = CancellationToken::new();
        let search = WorkspaceFindDirectoryBuilder::default()
            .build_for_search(&sources, deadline, &cancellation)
            .unwrap();
        assert_eq!(search.omissions.total, 0);
        assert_eq!(single(&search.index, "Main").0, "main:CommonModule.Main");
        assert!(WorkspaceFindDirectoryBuilder::default()
            .build(&sources, deadline, &cancellation)
            .unwrap()
            .locate_address("main:CommonModule.Main")
            .is_some());
        let failure = WorkspaceFindDirectoryBuilder::default()
            .build_for_path(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap_err();
        assert_eq!(failure.code(), RefusalCode::InvalidSource);
    }

    #[test]
    fn a_linked_common_module_alias_refuses_the_layout() {
        use unica_workspace::test_support::{
            create_file_link_fixture_for_test, FileLinkFixtureOutcome,
        };

        let fixture = Fixture::new();
        write(
            &fixture.source.join("CommonModules/Main.xml"),
            &owner("Main", "CommonModule", "Main", ""),
        );
        let physical = fixture.source.join("physical-module.bsl");
        write(&physical, "");
        fs::create_dir_all(fixture.source.join("CommonModules/Main/Ext")).unwrap();
        let alias = fixture.source.join("CommonModules/Main/Ext/Module.bsl");
        match create_file_link_fixture_for_test(&physical, &alias).unwrap() {
            FileLinkFixtureOutcome::Created => {}
            FileLinkFixtureOutcome::Unsupported
            | FileLinkFixtureOutcome::WindowsPrivilegeUnavailable => {
                unica_process::test_support::skip_without_host_capability(
                    unica_process::test_support::HostCapability::Symlink,
                    "creating a link fixture needs the symlink privilege",
                );
                return;
            }
        }
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let failure = WorkspaceFindDirectoryBuilder::default()
            .build_for_path(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap_err();
        assert_eq!(failure.code(), RefusalCode::InvalidSource);
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn point_lookup_preserves_full_relative_paths_and_checks_every_source_before_not_found() {
        let fixture = Fixture::new();
        let empty = tempfile::tempdir().unwrap();
        let empty_root =
            unica_workspace::read::open_source_directory(&empty.path().canonicalize().unwrap())
                .unwrap();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let sources = [
            LayoutFindSource::new("empty", SourceSetKind::Configuration, &empty_root),
            LayoutFindSource::new("main", SourceSetKind::Configuration, &root),
        ];
        let builder = WorkspaceFindDirectoryBuilder::default();
        let locate = |path: &str| {
            builder.locate_path(
                &sources,
                path,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
        };
        for (path, expected) in [
            ("Configuration.xml", "main:Configuration"),
            ("Catalogs/Валюты.xml", "main:Catalog.Валюты"),
            ("src/Catalogs/Валюты.xml", "main:Catalog.Валюты"),
            (
                "Catalogs/Валюты/Forms/ФормаЭлемента.xml",
                "main:Catalog.Валюты.Form.ФормаЭлемента.Metadata",
            ),
            (
                "Catalogs/Валюты/Templates/Печать.xml",
                "main:Catalog.Валюты.Template.Печать",
            ),
            (
                "Catalogs/Валюты/Commands/Обновить",
                "main:Catalog.Валюты.Command.Обновить",
            ),
        ] {
            let entry = locate(path).unwrap().expect("unique suffix is placed");
            assert_eq!(entry.at(), expected, "{path}");
            assert!(entry.placed_path().is_some(), "{path}");
        }
        let absolute = fixture.source.join("Catalogs/Валюты.xml");
        assert_eq!(
            locate(absolute.to_str().unwrap()).unwrap().unwrap().at(),
            "main:Catalog.Валюты"
        );
        if std::path::MAIN_SEPARATOR == '\\' {
            let physical = absolute.to_string_lossy();
            let extended = if physical.starts_with(r"\\?\") {
                physical.into_owned()
            } else {
                format!(r"\\?\{physical}")
            };
            assert_eq!(
                locate(&extended).unwrap().unwrap().at(),
                "main:Catalog.Валюты"
            );
        }
        for path in [
            "алюты.xml",
            "Валюты.xml",
            "Forms/ФормаЭлемента.xml",
            "Catalogs/Нет.xml",
            "/workspace/src/catalogs/валюты.XML",
            r"C:\workspace\src\Catalogs\Валюты.xml",
        ] {
            assert!(locate(path).unwrap().is_none(), "{path}");
        }
        if std::path::MAIN_SEPARATOR == '/' {
            let non_layout = fixture.source.join(r"Catalogs\Валюты.xml");
            write(&non_layout, "unrelated physical file");
            write(&fixture.source.join("Catalogs/Валюты.xml"), "<broken");
            assert!(locate(non_layout.to_str().unwrap()).unwrap().is_none());
        }
    }

    /// rule: INV.SOURCE.RESOLVED-RESOURCE-IDENTITY
    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn point_lookup_routes_owner_module_roles_through_the_platform_profile() {
        let fixture = Fixture::new();
        write(
            &fixture.source.join("Ext/SessionModule.bsl"),
            "Процедура Probe() Экспорт\nКонецПроцедуры\n",
        );
        write(
            &fixture
                .source
                .join("Catalogs/Валюты/Ext/RecordSetModule.bsl"),
            "Процедура Probe() Экспорт\nКонецПроцедуры\n",
        );
        write(
            &fixture.source.join("CommonCommands/Open.xml"),
            &owner("Open", "CommonCommand", "Открыть", ""),
        );
        write(
            &fixture
                .source
                .join("CommonCommands/Open/Ext/CommandModule.bsl"),
            "Процедура Probe() Экспорт\nКонецПроцедуры\n",
        );
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let builder = WorkspaceFindDirectoryBuilder::default();
        let locate = |path: &str| {
            builder.locate_path(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                path,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
        };
        for (path, expected) in [
            (
                "Catalogs/Валюты/Ext/ObjectModule.bsl",
                "main:Catalog.Валюты.Module.Object",
            ),
            (
                "Catalogs/Валюты/Commands/Обновить/Ext/CommandModule.bsl",
                "main:Catalog.Валюты.Command.Обновить.Module.Command",
            ),
            (
                "CommonCommands/Open/Ext/CommandModule.bsl",
                "main:CommonCommand.Open.Module.Command",
            ),
            ("Ext/SessionModule.bsl", "main:Module.Session"),
        ] {
            let entry = locate(path).unwrap().expect("путь модуля размещён");
            assert_eq!(entry.at(), expected, "{path}");
            assert_eq!(entry.placed_path(), Some(path), "{path}");
        }
        assert!(
            locate("Catalogs/Валюты/Ext/RecordSetModule.bsl")
                .unwrap()
                .is_none(),
            "физический файл не добавляет справочнику модуль набора записей"
        );
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn point_lookup_common_module_file_requires_target_and_owner_without_full_directory() {
        let fixture = Fixture::new();
        let descriptor = fixture.source.join("CommonModules/Main.xml");
        let module = fixture.source.join("CommonModules/Main/Ext/Module.bsl");
        write(&descriptor, &owner("Main", "CommonModule", "Main", ""));
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let lookup = |query: &str| {
            WorkspaceFindDirectoryBuilder::with_fact_byte_limit_for_test(1).locate_path(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                query,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
        };
        let relative = "CommonModules/Main/Ext/Module.bsl";
        assert!(lookup(relative).unwrap().is_none(), "missing module file");
        write(&module, "// module\n");
        let placed = lookup(relative)
            .unwrap()
            .expect("module file and owner exist");
        assert_eq!(placed.at(), "main:CommonModule.Main");
        assert_eq!(placed.placed_path(), Some(relative));
        assert_eq!(
            lookup(module.to_str().unwrap()).unwrap().unwrap().at(),
            "main:CommonModule.Main"
        );
        assert!(lookup("other/CommonModules/Main/Ext/Module.bsl")
            .unwrap()
            .is_none());
        let outside = tempfile::tempdir().unwrap();
        assert!(lookup(outside.path().join(relative).to_str().unwrap())
            .unwrap()
            .is_none());

        write(&descriptor, "<broken");
        let failure = lookup(relative).expect_err("broken required owner must refuse");
        assert_eq!(failure.code(), RefusalCode::InvalidSource);
        fs::remove_file(&descriptor).unwrap();
        assert!(
            lookup(relative).unwrap().is_none(),
            "orphan module has no owner"
        );
        write(&descriptor, &owner("Main", "CommonModule", "Main", ""));
        fs::remove_file(&module).unwrap();
        fs::create_dir(&module).unwrap();
        let failure = lookup(relative).expect_err("non-file module must refuse");
        assert_eq!(failure.code(), RefusalCode::InvalidSource);
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn absolute_common_module_path_skips_a_broken_alias_in_another_source() {
        let first = Fixture::new();
        let second = Fixture::new();
        let relative = "CommonModules/Main/Ext/Module.bsl";
        for source in [&first.source, &second.source] {
            write(
                &source.join("CommonModules/Main.xml"),
                &owner("Main", "CommonModule", "Main", ""),
            );
        }
        write(&first.source.join(relative), "// valid\n");
        fs::create_dir_all(second.source.join(relative)).unwrap();
        let first_root = unica_workspace::read::open_source_directory(&first.source).unwrap();
        let second_root = unica_workspace::read::open_source_directory(&second.source).unwrap();
        let sources = [
            LayoutFindSource::new("main", SourceSetKind::Configuration, &first_root),
            LayoutFindSource::new("other", SourceSetKind::Extension, &second_root),
        ];
        let lookup = |path: &str| {
            WorkspaceFindDirectoryBuilder::default().locate_path(
                &sources,
                path,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
        };
        let absolute = first.source.join(relative);
        let found = lookup(absolute.to_str().unwrap())
            .unwrap()
            .expect("the other source is outside this absolute path");
        assert_eq!(found.at(), "main:CommonModule.Main");
        assert_eq!(found.placed_path(), Some(relative));
        assert_eq!(
            lookup(relative)
                .expect_err("both sources can own a relative path")
                .code(),
            RefusalCode::InvalidSource
        );
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn absolute_lookup_keeps_distinct_source_roots_with_different_case() {
        use std::ffi::OsStr;

        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap();
        let upper = workspace.join("src/A");
        let lower = workspace.join("src/a");
        fs::create_dir_all(&upper).unwrap();
        write(
            &upper.join("Catalogs/X.xml"),
            &owner("X", "Catalog", "X", ""),
        );
        match fs::create_dir(&lower) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let root = unica_workspace::read::open_source_directory(&upper).unwrap();
                let found = WorkspaceFindDirectoryBuilder::default()
                    .locate_path(
                        &[LayoutFindSource::new(
                            "main",
                            SourceSetKind::Configuration,
                            &root,
                        )],
                        lower.join("Catalogs/X.xml").to_str().unwrap(),
                        ProviderDeadline::from_budget(Duration::from_secs(7)),
                        &CancellationToken::new(),
                    )
                    .unwrap()
                    .expect("case-insensitive root spelling names the retained root");
                assert_eq!(found.at(), "main:Catalog.X");
                let moved = workspace.join("src/moved-A");
                fs::rename(&upper, &moved).unwrap();
                fs::write(&upper, "replaced root").unwrap();
                let error = WorkspaceFindDirectoryBuilder::default()
                    .locate_path(
                        &[LayoutFindSource::new(
                            "main",
                            SourceSetKind::Configuration,
                            &root,
                        )],
                        lower.join("Catalogs/X.xml").to_str().unwrap(),
                        ProviderDeadline::from_budget(Duration::from_secs(7)),
                        &CancellationToken::new(),
                    )
                    .expect_err("a replaced case-variant root must not look absent");
                assert_eq!(error.code(), RefusalCode::InvalidSource);
                return;
            }
            Err(error) => panic!("could not create case-distinct source root: {error}"),
        }
        write(&lower.join("Catalogs/X.xml"), "<broken");
        let upper_root = unica_workspace::read::open_source_directory(&upper).unwrap();
        let lower_root = unica_workspace::read::open_source_directory(&lower).unwrap();
        assert_ne!(upper_root.identity(), lower_root.identity());
        let lookup = |query: &str| {
            WorkspaceFindDirectoryBuilder::default().locate_path(
                &[
                    LayoutFindSource::new("main", SourceSetKind::Configuration, &upper_root),
                    LayoutFindSource::new("other", SourceSetKind::Configuration, &lower_root),
                ],
                query,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
        };
        let found = lookup(upper.join("Catalogs/X.xml").to_str().unwrap())
            .unwrap()
            .expect("absolute path belongs only to the case-exact source");
        assert_eq!(found.at(), "main:Catalog.X");
        let collection =
            unica_workspace::read::open_source_directory(&upper.join("Catalogs")).unwrap();
        if !collection
            .child_names_equivalent(OsStr::new("X.xml"), OsStr::new("x.xml"))
            .unwrap()
        {
            assert!(lookup(upper.join("Catalogs/x.xml").to_str().unwrap())
                .unwrap()
                .is_none());
            write(&upper.join("Catalogs/x.xml"), "<broken");
            let found = lookup(upper.join("Catalogs/X.xml").to_str().unwrap())
                .unwrap()
                .expect("case-distinct sibling must not block the requested target");
            assert_eq!(found.at(), "main:Catalog.X");
            assert_eq!(
                lookup(upper.join("Catalogs/x.xml").to_str().unwrap())
                    .expect_err("broken requested sibling must refuse")
                    .code(),
                RefusalCode::InvalidSource
            );
        }
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn absolute_lookup_accepts_a_physical_unicode_alias_of_the_source_root() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap();
        let source_parent = workspace.join("src");
        let source = source_parent.join("Й");
        let alias = source_parent.join("И\u{306}");
        write(
            &source.join("Catalogs/X.xml"),
            &owner("X", "Catalog", "X", ""),
        );
        write(
            &source.join("CommonModules/Main.xml"),
            &owner("Main", "CommonModule", "Main", ""),
        );
        write(
            &source.join("CommonModules/Main/Ext/Module.bsl"),
            "// module\n",
        );
        let parent = unica_workspace::read::open_source_directory(&source_parent).unwrap();
        assert_ne!(
            super::normalize_layout_path(&source.to_string_lossy()),
            super::normalize_layout_path(&alias.to_string_lossy()),
            "the regression requires spellings that the string gate distinguishes"
        );
        if !parent
            .child_names_equivalent(std::ffi::OsStr::new("Й"), std::ffi::OsStr::new("И\u{306}"))
            .unwrap()
        {
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::NormalizationInsensitiveFilesystem,
                "Unicode aliases need a normalization-insensitive volume",
            );
            return;
        }
        assert!(alias.is_dir(), "the filesystem must resolve the alias");
        let retained = unica_workspace::read::open_source_directory(&source).unwrap();
        let sources = [LayoutFindSource::new(
            "main",
            SourceSetKind::Configuration,
            &retained,
        )];
        let lookup = |path: &Path| {
            WorkspaceFindDirectoryBuilder::default().locate_path(
                &sources,
                path.to_str().unwrap(),
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
        };
        let catalog = lookup(&alias.join("Catalogs/X.xml"))
            .unwrap()
            .expect("physical Unicode alias of catalog source root");
        assert_eq!(catalog.at(), "main:Catalog.X");
        let module = lookup(&alias.join("CommonModules/Main/Ext/Module.bsl"))
            .unwrap()
            .expect("physical Unicode alias of module source root");
        assert_eq!(module.at(), "main:CommonModule.Main");
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn windows_drive_and_unc_prefixes_keep_the_same_root_anchor_shape() {
        if std::path::MAIN_SEPARATOR != '\\' {
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::WindowsPathSyntax,
                "drive and UNC prefixes exist only on Windows",
            );
            return;
        }
        for (ordinary, extended) in [
            (r"C:\workspace\src", r"\\?\C:\workspace\src"),
            (
                r"\\server\share\workspace\src",
                r"\\?\UNC\server\share\workspace\src",
            ),
        ] {
            let ordinary = Path::new(ordinary).ancestors().collect::<Vec<_>>();
            let extended = Path::new(extended).ancestors().collect::<Vec<_>>();
            assert_eq!(ordinary.len(), extended.len());
            for (ordinary, extended) in ordinary.into_iter().zip(extended) {
                assert_eq!(
                    super::normalize_layout_path(&ordinary.to_string_lossy()),
                    super::normalize_layout_path(&extended.to_string_lossy()),
                );
            }
        }
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn absolute_lookup_refuses_a_replaced_requested_root_ancestor() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap();
        let source = workspace.join("src");
        write(
            &source.join("Catalogs/X.xml"),
            &owner("X", "Catalog", "X", ""),
        );
        let retained = unica_workspace::read::open_source_directory(&source).unwrap();
        let moved = workspace.join("moved-src");
        if let Err(error) = fs::rename(&source, &moved) {
            if error.kind() == io::ErrorKind::PermissionDenied {
                unica_process::test_support::skip_without_host_capability(
                    unica_process::test_support::HostCapability::RenameUnderOpenHandle,
                    "the platform keeps an open directory from being renamed",
                );
                return;
            }
            panic!("could not replace retained source root: {error}");
        }
        fs::write(&source, "replaced source root").unwrap();

        let error = WorkspaceFindDirectoryBuilder::default()
            .locate_path(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &retained,
                )],
                source.join("Catalogs/X.xml").to_str().unwrap(),
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect_err("a replaced requested source ancestor must not look absent");
        assert_eq!(error.code(), RefusalCode::InvalidSource);
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn absolute_lookup_skips_a_foreign_root_at_the_target_files_depth() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap();
        write(
            &workspace.join("Catalogs/X.xml"),
            &owner("X", "Catalog", "X", ""),
        );
        fs::create_dir_all(workspace.join("Other/Deep")).unwrap();
        let main = unica_workspace::read::open_source_directory(&workspace).unwrap();
        let foreign =
            unica_workspace::read::open_source_directory(&workspace.join("Other/Deep")).unwrap();
        let found = WorkspaceFindDirectoryBuilder::default()
            .locate_path(
                &[
                    LayoutFindSource::new("main", SourceSetKind::Configuration, &main),
                    LayoutFindSource::new("foreign", SourceSetKind::Extension, &foreign),
                ],
                workspace.join("Catalogs/X.xml").to_str().unwrap(),
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap()
            .expect("foreign root must not reopen the target XML as its own root");
        assert_eq!(found.at(), "main:Catalog.X");
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn absolute_lookup_distinguishes_a_file_from_a_case_folded_foreign_root() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap();
        write(
            &workspace.join("Catalogs/X.xml"),
            &owner("X", "Catalog", "X", ""),
        );
        let collection =
            unica_workspace::read::open_source_directory(&workspace.join("Catalogs")).unwrap();
        if collection
            .child_names_equivalent(std::ffi::OsStr::new("X.xml"), std::ffi::OsStr::new("x.xml"))
            .unwrap()
        {
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::CaseSensitiveFilesystem,
                "case-distinct names need a case-sensitive volume",
            );
            return;
        }
        let foreign_path = workspace.join("Catalogs/x.xml");
        write(
            &foreign_path.join("Configuration.xml"),
            &owner("Foreign", "Configuration", "Foreign", ""),
        );
        let main = unica_workspace::read::open_source_directory(&workspace).unwrap();
        let foreign = unica_workspace::read::open_source_directory(&foreign_path).unwrap();
        let found = WorkspaceFindDirectoryBuilder::default()
            .locate_path(
                &[
                    LayoutFindSource::new("main", SourceSetKind::Configuration, &main),
                    LayoutFindSource::new("foreign", SourceSetKind::Extension, &foreign),
                ],
                workspace.join("Catalogs/X.xml").to_str().unwrap(),
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap()
            .expect("foreign directory must not block the requested file");
        assert_eq!(found.at(), "main:Catalog.X");
        let moved = workspace.join("moved-foreign");
        fs::rename(&foreign_path, &moved).unwrap();
        fs::write(&foreign_path, "replaced foreign root").unwrap();
        let still_found = WorkspaceFindDirectoryBuilder::default()
            .locate_path(
                &[
                    LayoutFindSource::new("main", SourceSetKind::Configuration, &main),
                    LayoutFindSource::new("foreign", SourceSetKind::Extension, &foreign),
                ],
                workspace.join("Catalogs/X.xml").to_str().unwrap(),
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap()
            .expect("damaged case-distinct foreign root must not block X.xml");
        assert_eq!(still_found.at(), "main:Catalog.X");
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn absolute_lookup_does_not_open_a_damaged_case_distinct_foreign_parent() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap();
        let upper = workspace.join("src/A");
        let lower = workspace.join("src/a");
        write(
            &lower.join("nested/Catalogs/X.xml"),
            &owner("X", "Catalog", "X", ""),
        );
        match fs::create_dir_all(upper.join("nested")) {
            Ok(()) => {}
            Err(error) => panic!("could not create foreign parent: {error}"),
        }
        let src = unica_workspace::read::open_source_directory(&workspace.join("src")).unwrap();
        if src
            .child_names_equivalent(std::ffi::OsStr::new("A"), std::ffi::OsStr::new("a"))
            .unwrap()
        {
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::CaseSensitiveFilesystem,
                "case-distinct names need a case-sensitive volume",
            );
            return;
        }
        let main = unica_workspace::read::open_source_directory(&lower.join("nested")).unwrap();
        let foreign = unica_workspace::read::open_source_directory(&upper.join("nested")).unwrap();
        let moved = workspace.join("moved-A");
        if let Err(error) = fs::rename(&upper, &moved) {
            if error.kind() == io::ErrorKind::PermissionDenied {
                unica_process::test_support::skip_without_host_capability(
                    unica_process::test_support::HostCapability::RenameUnderOpenHandle,
                    "the platform keeps an open directory from being renamed",
                );
                return;
            }
            panic!("could not replace foreign source parent: {error}");
        }
        fs::write(&upper, "replaced foreign parent").unwrap();

        let found = WorkspaceFindDirectoryBuilder::default()
            .locate_path(
                &[
                    LayoutFindSource::new("main", SourceSetKind::Configuration, &main),
                    LayoutFindSource::new("foreign", SourceSetKind::Extension, &foreign),
                ],
                lower.join("nested/Catalogs/X.xml").to_str().unwrap(),
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap()
            .expect("a damaged foreign parent must not block the requested source");
        assert_eq!(found.at(), "main:Catalog.X");
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn relative_source_prefix_skips_linked_collections_in_another_source() {
        use unica_workspace::test_support::{
            create_directory_link_fixture_for_test, FileLinkFixtureOutcome,
        };

        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap();
        let extension = workspace.join("src/extension");
        write(
            &extension.join("Catalogs/Visible.xml"),
            &owner("Visible", "Catalog", "Visible", ""),
        );
        write(
            &extension.join("CommonModules/Main.xml"),
            &owner("Main", "CommonModule", "Main", ""),
        );
        write(
            &extension.join("CommonModules/Main/Ext/Module.bsl"),
            "// module\n",
        );
        for collection in ["Catalogs", "CommonModules"] {
            match create_directory_link_fixture_for_test(
                extension.join(collection),
                workspace.join(collection),
            )
            .unwrap()
            {
                FileLinkFixtureOutcome::Created => {}
                FileLinkFixtureOutcome::Unsupported
                | FileLinkFixtureOutcome::WindowsPrivilegeUnavailable => {
                    unica_process::test_support::skip_without_host_capability(
                        unica_process::test_support::HostCapability::Symlink,
                        "creating a link fixture needs the symlink privilege",
                    );
                    return;
                }
            }
        }
        let main_root = unica_workspace::read::open_source_directory(&workspace).unwrap();
        let extension_root = unica_workspace::read::open_source_directory(&extension).unwrap();
        let sources = [
            LayoutFindSource::new("main", SourceSetKind::Configuration, &main_root),
            LayoutFindSource::new("extension", SourceSetKind::Extension, &extension_root),
        ];
        let locate = |query: &str| {
            WorkspaceFindDirectoryBuilder::default().locate_path(
                &sources,
                query,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
        };
        assert_eq!(
            locate("src/extension/Catalogs/Visible.xml")
                .unwrap()
                .unwrap()
                .at(),
            "extension:Catalog.Visible"
        );
        assert_eq!(
            locate("src/extension/CommonModules/Main/Ext/Module.bsl")
                .unwrap()
                .unwrap()
                .at(),
            "extension:CommonModule.Main"
        );
        assert_eq!(
            locate("Catalogs/Visible.xml")
                .expect_err("without a source prefix the linked collection is a candidate")
                .code(),
            RefusalCode::InvalidSource
        );
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn point_lookup_ordinary_interface_respects_filesystem_case_rules() {
        let fixture = Fixture::new();
        let path = "interfaces/Probe.XML";
        write(
            &fixture.source.join(path),
            &owner("Probe", "Interface", "Probe", ""),
        );
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let source = LayoutFindSource::new("main", SourceSetKind::Configuration, &root);
        let absolute = fs::canonicalize(&fixture.source).unwrap().join(path);
        for query in [path, absolute.to_str().unwrap()] {
            let result = WorkspaceFindDirectoryBuilder::default()
                .locate_path(
                    std::slice::from_ref(&source),
                    query,
                    ProviderDeadline::no_deadline(),
                    &CancellationToken::new(),
                )
                .unwrap();
            if fixture.source.join("Interfaces/Probe.xml").is_file() {
                let found = result.expect("the physical file occupies the canonical path");
                assert_eq!(found.at(), "main:OrdinaryInterface.Probe");
                assert_eq!(found.placed_path(), Some("Interfaces/Probe.xml"));
            } else {
                assert!(
                    result.is_none(),
                    "the canonical path is absent on this volume"
                );
            }
        }
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn point_lookup_refuses_ambiguous_paths_across_admitted_sources() {
        let first = Fixture::new();
        let second = Fixture::new();
        let subsystem_path = "Subsystems/Sales/Subsystems/Returns.xml";
        for source in [&first.source, &second.source] {
            write(&source.join(subsystem_path), "<broken");
        }
        let first_root = unica_workspace::read::open_source_directory(&first.source).unwrap();
        let second_root = unica_workspace::read::open_source_directory(&second.source).unwrap();
        for path in ["Catalogs/Валюты.xml", subsystem_path] {
            let error = WorkspaceFindDirectoryBuilder::default()
                .locate_path(
                    &[
                        LayoutFindSource::new("main", SourceSetKind::Configuration, &first_root),
                        LayoutFindSource::new("other", SourceSetKind::Configuration, &second_root),
                    ],
                    path,
                    ProviderDeadline::from_budget(Duration::from_secs(7)),
                    &CancellationToken::new(),
                )
                .expect_err("a path shared by two candidates cannot select one");
            assert_eq!(error.code(), RefusalCode::BadValue, "{path}");
        }
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn point_lookup_uses_the_full_layout_path_even_with_a_shorter_suffix() {
        let fixture = Fixture::new();
        write(
            &fixture.source.join("Catalogs/Configuration.xml"),
            &owner("Configuration", "Catalog", "Configuration", ""),
        );
        write(&fixture.source.join("Configuration.xml"), "<broken");
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let entry = WorkspaceFindDirectoryBuilder::default()
            .locate_path(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                "src/Catalogs/Configuration.xml",
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap()
            .expect("the requested catalog descriptor exists");
        assert_eq!(entry.at(), "main:Catalog.Configuration");

        write(
            &fixture.source.join("Configuration.xml"),
            &owner("Магазин", "Configuration", "Магазин", ""),
        );
        fs::remove_file(fixture.source.join("Catalogs/Configuration.xml")).unwrap();
        let missing = WorkspaceFindDirectoryBuilder::default()
            .locate_path(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                "src/Catalogs/Configuration.xml",
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap();
        assert!(missing.is_none(), "the requested catalog file is absent");
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn point_lookup_checks_the_owner_of_a_nested_object() {
        let fixture = Fixture::new();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let path = "Catalogs/Валюты/Forms/ФормаЭлемента.xml";
        let lookup = |builder: WorkspaceFindDirectoryBuilder| {
            builder.locate_path(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                path,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
        };
        let entry = lookup(WorkspaceFindDirectoryBuilder::default())
            .unwrap()
            .expect("the form and its owner are proven");
        assert_eq!(
            entry.at(),
            "main:Catalog.Валюты.Form.ФормаЭлемента.Metadata"
        );

        let error = lookup(
            WorkspaceFindDirectoryBuilder::default()
                .with_local_read_fault_for_test("Catalogs/Валюты.xml", io::ErrorKind::Other),
        )
        .expect_err("an unreadable owner must block the nested path");
        assert_eq!(
            error.detail(),
            Some(unica_refusal::RefusalDetail::SourceUnreadable)
        );
    }

    #[test]
    fn point_lookup_does_not_publish_a_command_xml_lookalike() {
        let fixture = Fixture::new();
        write(
            &fixture.source.join("Catalogs/Валюты/Commands/Ложная.xml"),
            &owner("Ложная", "Command", "Ложная", ""),
        );
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let builder = WorkspaceFindDirectoryBuilder::default();
        let source = [LayoutFindSource::new(
            "main",
            SourceSetKind::Configuration,
            &root,
        )];
        assert!(builder
            .locate_path(
                &source,
                "Catalogs/Валюты/Commands/Ложная.xml",
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap()
            .is_none());
        assert_eq!(
            builder
                .locate_path(
                    &source,
                    "Catalogs/Валюты/Commands/Обновить",
                    ProviderDeadline::from_budget(Duration::from_secs(7)),
                    &CancellationToken::new(),
                )
                .unwrap()
                .unwrap()
                .at(),
            "main:Catalog.Валюты.Command.Обновить"
        );
    }

    #[test]
    fn point_lookup_refuses_a_linked_target_descriptor() {
        use unica_workspace::test_support::{
            create_file_link_fixture_for_test, FileLinkFixtureOutcome,
        };

        let fixture = Fixture::new();
        let descriptor = fixture.source.join("Catalogs/Валюты.xml");
        let physical = fixture.source.join("physical-owner.xml");
        fs::rename(&descriptor, &physical).unwrap();
        match create_file_link_fixture_for_test(&physical, &descriptor).unwrap() {
            FileLinkFixtureOutcome::Created => {}
            FileLinkFixtureOutcome::Unsupported
            | FileLinkFixtureOutcome::WindowsPrivilegeUnavailable => {
                unica_process::test_support::skip_without_host_capability(
                    unica_process::test_support::HostCapability::Symlink,
                    "creating a link fixture needs the symlink privilege",
                );
                return;
            }
        }
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let error = WorkspaceFindDirectoryBuilder::default()
            .locate_path(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                "Catalogs/Валюты.xml",
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect_err("a linked target cannot stand for the admitted source file");
        assert_eq!(error.code(), RefusalCode::InvalidSource);
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn point_lookup_refuses_an_existing_broken_target_descriptor() {
        let fixture = Fixture::new();
        write(
            &fixture.source.join("Catalogs/Валюты.xml"),
            "<MetaDataObject><Catalog><Properties></Properties></Catalog></MetaDataObject>",
        );
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let error = WorkspaceFindDirectoryBuilder::default()
            .locate_path(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                "Catalogs/Валюты.xml",
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect_err("a broken requested descriptor must not look absent");
        assert_eq!(error.code(), RefusalCode::InvalidSource);
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn point_lookup_refuses_an_existing_broken_external_target_descriptor() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().canonicalize().unwrap();
        write(
            &path.join("Импорт.xml"),
            "<MetaDataObject><ExternalReport><Properties><Name>Импорт</Name></Properties></ExternalReport></MetaDataObject>",
        );
        let root = unica_workspace::read::open_source_directory(&path).unwrap();
        let error = WorkspaceFindDirectoryBuilder::default()
            .locate_path(
                &[LayoutFindSource::new(
                    "processor",
                    SourceSetKind::ExternalProcessor,
                    &root,
                )],
                "Импорт.xml",
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect_err("the existing external target must declare its actual kind");
        assert_eq!(error.code(), RefusalCode::InvalidSource);
    }

    #[test]
    fn nested_subsystem_point_paths_count_directories_excluding_the_descriptor() {
        use super::{nested_subsystem_path, point_path_depths, SOURCE_TREE_TRAVERSAL_MAX_DEPTH};

        // The layout adds two directories per level. Its nearest valid
        // descriptor paths lie one directory below and above the even limit.
        let mut path = Vec::new();
        for _ in 1..SOURCE_TREE_TRAVERSAL_MAX_DEPTH.div_ceil(2) {
            path.extend(["subsystems", "parent"]);
        }
        path.extend(["subsystems", "level.xml"]);
        assert_eq!(path.len() - 1, SOURCE_TREE_TRAVERSAL_MAX_DEPTH - 1);
        assert!(nested_subsystem_path(&path));
        assert_eq!(point_path_depths(&path).next_back(), Some(path.len()));
        path.splice(0..0, ["subsystems", "parent"]);
        assert_eq!(path.len() - 1, SOURCE_TREE_TRAVERSAL_MAX_DEPTH + 1);
        assert!(!nested_subsystem_path(&path));
        assert_ne!(point_path_depths(&path).next_back(), Some(path.len()));
    }

    /// Описания и модули вложенных объектов внешнего источника находятся по
    /// пути выгрузки платформы на полной глубине.
    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn point_lookup_resolves_external_data_source_objects_at_full_depth() {
        let export = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/formats/platform_xml/2.20/all_kinds/src")
            .canonicalize()
            .unwrap();
        let root = unica_workspace::read::open_source_directory(&export).unwrap();
        let source = [LayoutFindSource::new(
            "main",
            SourceSetKind::Configuration,
            &root,
        )];
        let builder = WorkspaceFindDirectoryBuilder::default();
        let at = "main:ExternalDataSource.AllKindsExternalSource";
        for (path, expected) in [
            (
                "ExternalDataSources/AllKindsExternalSource/Tables/Items.xml",
                format!("{at}.Table.Items"),
            ),
            (
                "ExternalDataSources/AllKindsExternalSource/Tables/Items/Ext/RecordSetModule.bsl",
                format!("{at}.Table.Items.Module.RecordSet"),
            ),
            (
                "ExternalDataSources/AllKindsExternalSource/Cubes/Sales/Ext/ManagerModule.bsl",
                format!("{at}.Cube.Sales.Module.Manager"),
            ),
            (
                "ExternalDataSources/AllKindsExternalSource/Cubes/Sales/DimensionTables/Products.xml",
                format!("{at}.Cube.Sales.DimensionTable.Products"),
            ),
            (
                "ExternalDataSources/AllKindsExternalSource/Cubes/Sales/DimensionTables/Products/Ext/ObjectModule.bsl",
                format!("{at}.Cube.Sales.DimensionTable.Products.Module.Object"),
            ),
            (
                "ExternalDataSources/AllKindsExternalSource/Cubes/Sales/DimensionTables/Products/Ext/ManagerModule.bsl",
                format!("{at}.Cube.Sales.DimensionTable.Products.Module.Manager"),
            ),
        ] {
            let document = builder
                .locate_path(
                    &source,
                    path,
                    ProviderDeadline::from_budget(Duration::from_secs(7)),
                    &CancellationToken::new(),
                )
                .unwrap_or_else(|error| panic!("{path}: {error:?}"))
                .unwrap_or_else(|| panic!("{path} is not found"));
            assert_eq!(document.at(), expected, "{path}");
        }
        // У куба нет модуля объекта: путь не ведёт ни к какому адресу.
        assert!(builder
            .locate_path(
                &source,
                "ExternalDataSources/AllKindsExternalSource/Cubes/Sales/Ext/ObjectModule.bsl",
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap()
            .is_none());
    }

    #[test]
    fn point_lookup_observes_cancellation_and_deadline() {
        let fixture = Fixture::new();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let source = [LayoutFindSource::new(
            "main",
            SourceSetKind::Configuration,
            &root,
        )];
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let builder = WorkspaceFindDirectoryBuilder::default();
        for path in [
            "Catalogs/Валюты.xml",
            "Catalogs/Валюты/Forms/ФормаЭлемента.xml",
            "Catalogs/Валюты/Forms/ФормаЭлемента/Ext/Form.xml",
            "Catalogs/Валюты/Forms/ФормаЭлемента/Ext/Form/Module.bsl",
            "CommonForms/Main.xml",
            "CommonForms/Main/Ext/Form.xml",
            "CommonForms/Main/Ext/Form/Module.bsl",
        ] {
            let error = builder
                .locate_path(
                    &source,
                    path,
                    ProviderDeadline::from_budget(Duration::from_secs(7)),
                    &cancelled,
                )
                .unwrap_err();
            assert_eq!(error.code(), RefusalCode::Cancelled);
            let error = builder
                .locate_path(
                    &source,
                    path,
                    ProviderDeadline::from_budget(Duration::ZERO),
                    &CancellationToken::new(),
                )
                .unwrap_err();
            assert_eq!(error.code(), RefusalCode::DeadlineExceeded);
        }
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn point_lookup_refuses_when_target_name_is_outside_the_descriptor_sample() {
        let fixture = Fixture::new();
        for path in ["Catalogs/Валюты.xml", "Configuration.xml"] {
            let descriptor = fixture.source.join(path);
            let original = fs::read_to_string(&descriptor).unwrap();
            let late = original.replace(
                "<Properties><Name>",
                &format!(
                    "<Properties><!-- {} --><Name>",
                    " ".repeat(DESCRIPTOR_HEAD_BYTES)
                ),
            );
            write(&descriptor, &late);
        }
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        for path in ["Catalogs/Валюты.xml", "Configuration.xml"] {
            let error = WorkspaceFindDirectoryBuilder::default()
                .locate_path(
                    &[LayoutFindSource::new(
                        "main",
                        SourceSetKind::Configuration,
                        &root,
                    )],
                    path,
                    ProviderDeadline::from_budget(Duration::from_secs(7)),
                    &CancellationToken::new(),
                )
                .expect_err("an unproven existing target cannot look absent");
            assert_eq!(error.code(), RefusalCode::InvalidSource, "{path}");
        }
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn point_lookup_ignores_the_search_collection_entry_limit() {
        let fixture = Fixture::new();
        fs::write(fixture.source.join("Catalogs/unrelated.xml"), []).unwrap();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let source = [LayoutFindSource::new(
            "main",
            SourceSetKind::Configuration,
            &root,
        )];
        let builder = WorkspaceFindDirectoryBuilder::default().with_collection_limit_for_test(2);
        let error = builder
            .build(
                &source,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect_err("the complete search directory has a separate collection limit");
        assert_eq!(error.code(), RefusalCode::ProviderLimitExceeded);
        let entry = builder
            .locate_path(
                &source,
                "Catalogs/Валюты.xml",
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap()
            .expect("the target does not inherit the search collection limit");
        assert_eq!(entry.at(), "main:Catalog.Валюты");
    }

    /// rule: INV.SOURCE.FIND-IDENTITY-ONLY
    #[test]
    fn large_configuration_descriptor_still_has_a_layout_address() {
        let fixture = Fixture::new();
        let descriptor = fixture.source.join("Configuration.xml");
        let mut contents = std::fs::read(&descriptor).unwrap();
        contents.extend(vec![b' '; DESCRIPTOR_HEAD_BYTES + 1]);
        std::fs::write(&descriptor, contents).unwrap();

        let index = fixture.directory();
        let entry = index
            .locate_address("main:Configuration")
            .expect("the beginning of a large descriptor still places the root");
        assert_eq!(entry.placed_path(), Some("Configuration.xml"));
    }

    #[test]
    fn linked_configuration_descriptor_refuses_the_layout_build() {
        use unica_workspace::test_support::{
            create_file_link_fixture_for_test, FileLinkFixtureOutcome,
        };

        let fixture = Fixture::new();
        let descriptor = fixture.source.join("Configuration.xml");
        let physical = fixture.source.join("physical-configuration.xml");
        std::fs::rename(&descriptor, &physical).unwrap();
        match create_file_link_fixture_for_test(&physical, &descriptor).unwrap() {
            FileLinkFixtureOutcome::Created => {}
            FileLinkFixtureOutcome::Unsupported
            | FileLinkFixtureOutcome::WindowsPrivilegeUnavailable => {
                unica_process::test_support::skip_without_host_capability(
                    unica_process::test_support::HostCapability::Symlink,
                    "creating a link fixture needs the symlink privilege",
                );
                return;
            }
        }

        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let refusal = WorkspaceFindDirectoryBuilder::default()
            .build_for_search(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect_err("a linked root descriptor must not look absent");
        assert_eq!(refusal.code(), RefusalCode::InvalidSource);
    }

    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn point_lookup_nested_path_ignores_an_unrelated_linked_owner_directory() {
        use unica_workspace::test_support::{
            create_directory_link_fixture_for_test, FileLinkFixtureOutcome,
        };

        let fixture = Fixture::new();
        write(
            &fixture.source.join("Catalogs/Скрытый.xml"),
            &owner("Скрытый", "Catalog", "Скрытый", ""),
        );
        let physical = fixture.source.join("physical-hidden");
        fs::create_dir_all(&physical).unwrap();
        match create_directory_link_fixture_for_test(
            &physical,
            fixture.source.join("Catalogs/Скрытый"),
        )
        .unwrap()
        {
            FileLinkFixtureOutcome::Created => {}
            FileLinkFixtureOutcome::Unsupported
            | FileLinkFixtureOutcome::WindowsPrivilegeUnavailable => {
                unica_process::test_support::skip_without_host_capability(
                    unica_process::test_support::HostCapability::Symlink,
                    "creating a link fixture needs the symlink privilege",
                );
                return;
            }
        }

        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let found = WorkspaceFindDirectoryBuilder::default()
            .locate_path(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                "Catalogs/Валюты/Forms/ФормаЭлемента.xml",
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap()
            .expect("the unrelated owner is outside the nested path");
        assert_eq!(
            found.at(),
            "main:Catalog.Валюты.Form.ФормаЭлемента.Metadata"
        );
    }

    /// rule: INV.SEARCH.NAMES-PARTIAL-RESULTS
    #[test]
    fn linked_nested_descriptor_refuses_instead_of_looking_complete() {
        use unica_workspace::test_support::{
            create_file_link_fixture_for_test, FileLinkFixtureOutcome,
        };

        let fixture = Fixture::new();
        let descriptor = fixture
            .source
            .join("Catalogs/Валюты/Forms/ФормаЭлемента.xml");
        let physical = fixture.source.join("physical-form.xml");
        fs::rename(&descriptor, &physical).unwrap();
        match create_file_link_fixture_for_test(&physical, &descriptor).unwrap() {
            FileLinkFixtureOutcome::Created => {}
            FileLinkFixtureOutcome::Unsupported
            | FileLinkFixtureOutcome::WindowsPrivilegeUnavailable => {
                unica_process::test_support::skip_without_host_capability(
                    unica_process::test_support::HostCapability::Symlink,
                    "creating a link fixture needs the symlink privilege",
                );
                return;
            }
        }
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let refusal = WorkspaceFindDirectoryBuilder::default()
            .build_for_search(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect_err("linked nested descriptor must not become a local omission");
        assert_eq!(refusal.code(), RefusalCode::InvalidSource);
    }

    /// rule: INV.SEARCH.NAMES-PARTIAL-RESULTS
    /// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
    #[test]
    fn linked_proven_owner_directory_refuses_instead_of_hiding_nested_names() {
        use unica_workspace::test_support::{
            create_directory_link_fixture_for_test, FileLinkFixtureOutcome,
        };

        let fixture = Fixture::new();
        let owner_root = fixture.source.join("Catalogs/Валюты");
        let physical = fixture.source.join("physical-owner");
        fs::rename(&owner_root, &physical).unwrap();
        match create_directory_link_fixture_for_test(&physical, &owner_root).unwrap() {
            FileLinkFixtureOutcome::Created => {}
            FileLinkFixtureOutcome::Unsupported
            | FileLinkFixtureOutcome::WindowsPrivilegeUnavailable => {
                unica_process::test_support::skip_without_host_capability(
                    unica_process::test_support::HostCapability::Symlink,
                    "creating a link fixture needs the symlink privilege",
                );
                return;
            }
        }

        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let refusal = WorkspaceFindDirectoryBuilder::default()
            .build_for_search(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect_err("a linked proven owner must not hide its nested names");
        assert_eq!(refusal.code(), RefusalCode::InvalidSource);
        let refusal = WorkspaceFindDirectoryBuilder::default()
            .locate_path(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                "Catalogs/Валюты/Forms/ФормаЭлемента.xml",
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect_err("a linked required owner cannot place the form");
        assert_eq!(refusal.code(), RefusalCode::InvalidSource);
    }

    /// rule: INV.SEARCH.NAMES-PARTIAL-RESULTS
    #[test]
    fn linked_command_directory_refuses_instead_of_looking_complete() {
        use unica_workspace::test_support::{
            create_directory_link_fixture_for_test, FileLinkFixtureOutcome,
        };

        let fixture = Fixture::new();
        let command = fixture.source.join("Catalogs/Валюты/Commands/Обновить");
        let physical = fixture.source.join("physical-command");
        fs::rename(&command, &physical).unwrap();
        match create_directory_link_fixture_for_test(&physical, &command).unwrap() {
            FileLinkFixtureOutcome::Created => {}
            FileLinkFixtureOutcome::Unsupported
            | FileLinkFixtureOutcome::WindowsPrivilegeUnavailable => {
                unica_process::test_support::skip_without_host_capability(
                    unica_process::test_support::HostCapability::Symlink,
                    "creating a link fixture needs the symlink privilege",
                );
                return;
            }
        }

        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let refusal = WorkspaceFindDirectoryBuilder::default()
            .build_for_search(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect_err("a linked command must not look absent");
        assert_eq!(refusal.code(), RefusalCode::InvalidSource);
    }

    /// rule: INV.SOURCE.FIND-IDENTITY-ONLY
    #[test]
    fn a_file_path_resolves_back_to_its_object_address() {
        let index = Fixture::new().directory();
        for (query, at) in [
            ("Catalogs/Валюты.xml", "main:Catalog.Валюты"),
            (
                "Catalogs/Валюты/Forms/ФормаЭлемента.xml",
                "main:Catalog.Валюты.Form.ФормаЭлемента",
            ),
            // The caller pastes what the shell gave them: the stored path is
            // the tail of an absolute or workspace-relative path.
            (
                "/home/user/project/src/Catalogs/Валюты.xml",
                "main:Catalog.Валюты",
            ),
            ("src/Catalogs/Валюты.xml", "main:Catalog.Валюты"),
        ] {
            assert_eq!(single(&index, query).0, at, "{query}");
        }
    }

    /// rule: INV.SOURCE.FIND-IDENTITY-ONLY
    #[test]
    fn a_synonym_resolves_to_its_object() {
        let index = Fixture::new().directory();
        assert_eq!(single(&index, "Валюты и курсы").0, "main:Catalog.Валюты");
    }

    /// rule: INV.WIRE.SEARCH-CORPUS
    /// rule: INV.SOURCE.FIND-IDENTITY-ONLY
    #[test]
    fn search_matches_every_translation_of_the_owners_synonym_once() {
        let fixture = Fixture::new();
        let other =
            "<v8:item><v8:lang>en</v8:lang><v8:content>Calendar &amp; days</v8:content></v8:item>";
        let xml = owner("Calendars", "Catalog", "Календари", "")
            .replace("</Synonym>", &format!(
                "{other}{}</Synonym><ListPresentation><v8:item><v8:lang>ru</v8:lang><v8:content>UnrelatedLabel</v8:content></v8:item></ListPresentation>",
                other.replace(">en<", ">it<")
            ));
        let xml = xml.replace(
            "</v8:item>",
            &format!("</v8:item>{}", " ".repeat(DESCRIPTOR_HEAD_BYTES)),
        );
        write(&fixture.source.join("Catalogs/Calendars.xml"), &xml);
        let index = fixture.directory();
        for query in ["Календари", "Calendar & days"] {
            let found = index.find(FindRequest::new(query).unwrap());
            assert!(!found.is_nearest(), "{found:?}");
            assert_eq!(found.candidates().len(), 1);
            let hit = &found.candidates()[0];
            assert_eq!(hit.at(), "main:Catalog.Calendars");
            assert_eq!(hit.reason(), "synonym");
        }
        let missed = index.find(FindRequest::new("UnrelatedLabel").unwrap());
        assert!(missed.is_nearest() || missed.candidates().is_empty());
    }

    /// rule: INV.SEARCH.NAMES-PARTIAL-RESULTS
    #[test]
    fn truncated_form_synonym_keeps_the_first_translation_and_reports_one_omission() {
        use crate::application::v13::find::NameRanker;
        for padding in [0, DESCRIPTOR_HEAD_BYTES] {
            let fixture = Fixture::new();
            let xml = owner("ФормаЭлемента", "Form", "Valid translation", "");
            let (prefix, _) = xml.split_once("</Synonym>").unwrap();
            let gap = " ".repeat(padding);
            write(
                &fixture
                    .source
                    .join("Catalogs/Валюты/Forms/ФормаЭлемента.xml"),
                &format!("{prefix}{gap}<v8:item><v8:lang>en</v8:lang><v8:content>Broken"),
            );
            let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
            let request = FindRequest::new("Valid translation")
                .unwrap()
                .with_kind("Form")
                .unwrap();
            let page = WorkspaceFindDirectoryBuilder::default()
                .search_names(
                    &[LayoutFindSource::new(
                        "main",
                        SourceSetKind::Configuration,
                        &root,
                    )],
                    NameRanker::new(request, [], 10, None),
                    ProviderDeadline::from_budget(Duration::from_secs(7)),
                    &CancellationToken::new(),
                )
                .unwrap();
            assert_eq!(
                page.names.candidates[0].1.at(),
                "main:Catalog.Валюты.Form.ФормаЭлемента"
            );
            assert!(!page.names.nearest);
            assert_eq!(page.omissions.total, 1, "padding = {padding}");
        }
    }

    /// rule: INV.SEARCH.NAMES-PARTIAL-RESULTS
    #[test]
    fn one_oversized_descriptor_counts_as_one_omission_and_retains_proven_translations() {
        use crate::application::v13::find::NameRanker;
        let fixture = Fixture::new();
        let path = fixture.source.join("Catalogs/Large.xml");
        let xml = owner("Large", "Catalog", "First translation", "").replace(
            "</Synonym>",
            &format!("{}</Synonym>", " ".repeat(DESCRIPTOR_HEAD_BYTES)),
        );
        write(&path, &xml);
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(crate::infrastructure::debug_sources::MAX_DESCRIPTOR_BYTES as u64 + 1)
            .unwrap();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let page = WorkspaceFindDirectoryBuilder::default()
            .search_names(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                NameRanker::new(FindRequest::new("First translation").unwrap(), [], 10, None),
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(page.omissions.total, 1);
        assert_eq!(page.names.candidates[0].1.at(), "main:Catalog.Large");
        assert!(!page.names.nearest);
    }

    /// rule: INV.SEARCH.NAMES-PARTIAL-RESULTS
    #[test]
    fn unreadable_descriptor_makes_name_search_partial_but_resolve_refuses() {
        let fixture = Fixture::new();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let reader = Arc::new(
            |file: &unica_source_contract::read::SourceFile, relative: &Path| {
                if relative == Path::new("Catalogs/Валюты.xml") {
                    Err(super::DescriptorHeadReadError::Local(
                        io::ErrorKind::PermissionDenied,
                    ))
                } else {
                    super::read_descriptor_head_prefix(file, relative)
                }
            },
        );
        let builder = WorkspaceFindDirectoryBuilder::default().with_head_reader(reader);
        let sources = [LayoutFindSource::new(
            "main",
            SourceSetKind::Configuration,
            &root,
        )];
        let result = builder
            .build_for_search(
                &sources,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect("a local read refusal keeps proven documents");
        assert_eq!(result.omissions.total, 1);
        assert_eq!(result.omissions.details[0].source_set, "main");
        assert_eq!(result.omissions.details[0].reason, "descriptor_unreadable");
        assert_eq!(single(&result.index, "Магазин").0, "main:Configuration");
        assert!(result.index.locate_address("main:Catalog.Валюты").is_none());
        assert!(result
            .index
            .locate_address("main:Catalog.Валюты.Form.ФормаЭлемента")
            .is_none());
        assert!(result
            .index
            .locate_address("main:Catalog.Валюты.Command.Обновить")
            .is_none());
        assert!(result
            .index
            .find(FindRequest::new("Валюты").unwrap())
            .candidates()
            .iter()
            .all(|candidate| candidate.at() != "main:Catalog.Валюты"));

        let refusal = builder
            .build(
                &sources,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect_err("resolve must not use an incomplete directory");
        assert_eq!(refusal.code(), RefusalCode::ProviderUnavailable);
    }

    /// rule: INV.SEARCH.NAMES-PARTIAL-RESULTS
    #[test]
    fn a_local_io_error_is_partial_but_handle_failure_is_a_refusal() {
        let fixture = Fixture::new();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let sources = [LayoutFindSource::new(
            "main",
            SourceSetKind::Configuration,
            &root,
        )];
        let build_with = |fault| {
            let reader = Arc::new(
                move |file: &unica_source_contract::read::SourceFile, relative: &Path| {
                    if relative == Path::new("Catalogs/Валюты.xml") {
                        Err(fault)
                    } else {
                        super::read_descriptor_head_prefix(file, relative)
                    }
                },
            );
            WorkspaceFindDirectoryBuilder::default()
                .with_head_reader(reader)
                .build_for_search(
                    &sources,
                    ProviderDeadline::from_budget(Duration::from_secs(7)),
                    &CancellationToken::new(),
                )
        };
        let partial = build_with(super::DescriptorHeadReadError::Local(io::ErrorKind::Other))
            .expect("an I/O error on one retained descriptor is local");
        assert_eq!(partial.omissions.total, 1);
        assert_eq!(single(&partial.index, "Магазин").0, "main:Configuration");

        let refusal = build_with(super::DescriptorHeadReadError::Capability)
            .expect_err("failure to retain the read handle is not local proof");
        assert_eq!(refusal.code(), RefusalCode::ProviderUnavailable);
    }

    /// rule: INV.SEARCH.NAMES-PARTIAL-RESULTS
    #[test]
    fn cancellation_during_a_failed_descriptor_read_refuses_instead_of_returning_partial() {
        let fixture = Fixture::new();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let cancellation = CancellationToken::new();
        let cancel_during_read = cancellation.clone();
        let reader = Arc::new(
            move |file: &unica_source_contract::read::SourceFile, relative: &Path| {
                if relative == Path::new("Catalogs/Валюты.xml") {
                    cancel_during_read.cancel();
                    Err(super::DescriptorHeadReadError::Local(
                        io::ErrorKind::PermissionDenied,
                    ))
                } else {
                    super::read_descriptor_head_prefix(file, relative)
                }
            },
        );
        let refusal = WorkspaceFindDirectoryBuilder::default()
            .with_head_reader(reader)
            .build_for_search(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &cancellation,
            )
            .expect_err("cancellation must take precedence over a local read omission");
        assert_eq!(refusal.code(), RefusalCode::Cancelled);
    }

    #[test]
    fn omission_diagnostics_are_bounded_without_losing_the_total() {
        let mut build = super::DirectoryBuild {
            documents: Vec::new(),
            fact_bytes: 0,
            attempted_entries: 0,
            attempted_fact_bytes: 0,
            omissions: super::FindOmissions::default(),
            include_module_aliases: false,
            live: None,
            ranker: None,
            repeated_kind: None,
        };
        for _ in 0..=super::MAX_OMISSION_DETAILS {
            build.record_omission("main", "descriptor_unreadable");
        }
        assert_eq!(build.omissions.total, super::MAX_OMISSION_DETAILS + 1);
        assert_eq!(build.omissions.details.len(), super::MAX_OMISSION_DETAILS);
    }

    #[test]
    fn find_observation_reports_attempted_entry_as_censored_on_capacity_refusal() {
        let fixture = Fixture::new();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let sources = [LayoutFindSource::new(
            "main",
            SourceSetKind::Configuration,
            &root,
        )];
        let observer = Arc::new(CapacityObserver::default());
        let capped = WorkspaceFindDirectoryBuilder::with_document_limit(0)
            .with_capacity_observer(Arc::clone(&observer));
        let refusal = capped
            .build_for_search(
                &sources,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap_err();
        assert_eq!(refusal.code(), RefusalCode::ProviderLimitExceeded);
        let complete =
            WorkspaceFindDirectoryBuilder::default().with_capacity_observer(Arc::clone(&observer));
        complete
            .build_for_search(
                &sources,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap();
        let snapshot = observer.snapshot();
        assert_eq!(snapshot.find_entries.max_lower_bound, 1);
        assert_eq!(snapshot.find_entries.lower_bound_count, 1);
        assert_eq!(snapshot.find_entries.exact_count, 1);
        assert!(snapshot.find_identity_estimate_bytes.max_lower_bound > 0);
        assert!(snapshot.find_collection_entries.exact_count > 0);
    }

    /// rule: INV.SEARCH.NAMES-PARTIAL-RESULTS
    #[test]
    fn many_owner_directories_do_not_exhaust_open_file_handles() {
        let fixture = Fixture::new();
        for index in 0..400 {
            let name = format!("Item{index:03}");
            write(
                &fixture.source.join(format!("Catalogs/{name}.xml")),
                &owner(&name, "Catalog", &name, ""),
            );
            fs::create_dir_all(fixture.source.join(format!("Catalogs/{name}/Forms"))).unwrap();
        }
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let built = WorkspaceFindDirectoryBuilder::default()
            .build_for_search(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                ProviderDeadline::from_budget(Duration::from_secs(20)),
                &CancellationToken::new(),
            )
            .expect("each owner directory should close before the next opens");
        assert_eq!(built.omissions.total, 0);
        assert_eq!(single(&built.index, "Item399").0, "main:Catalog.Item399");
    }

    /// rule: INV.SEARCH.NAMES-PARTIAL-RESULTS
    #[test]
    fn descriptor_identity_drift_remains_a_refusal() {
        let fixture = Fixture::new();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let descriptor = fixture.source.join("Catalogs/Валюты.xml");
        let reader = Arc::new(
            move |file: &unica_source_contract::read::SourceFile, relative: &Path| {
                if relative == Path::new("Catalogs/Валюты.xml") {
                    fs::rename(&descriptor, descriptor.with_extension("old")).unwrap();
                    fs::write(&descriptor, "replacement").unwrap();
                }
                super::read_descriptor_head_prefix(file, relative)
            },
        );
        let refusal = WorkspaceFindDirectoryBuilder::default()
            .with_head_reader(reader)
            .build_for_search(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect_err("replacement after retention must refuse the build");
        assert_eq!(refusal.code(), RefusalCode::InvalidSource);
    }

    /// rule: INV.SOURCE.FIND-IDENTITY-ONLY
    #[test]
    fn the_directory_holds_objects_and_never_code_symbols_or_inner_nodes() {
        let index = Fixture::new().directory();
        for query in [
            "СекретныйМетод",
            "main:Catalog.Валюты.Module.Object",
            "main:Catalog.Валюты.Attribute.Код",
        ] {
            let found = index.find(FindRequest::new(query).unwrap());
            assert!(
                found.is_nearest() || found.candidates().is_empty(),
                "the directory answered a non-object query {query}: {found:?}"
            );
        }
    }

    /// rule: INV.SOURCE.FIND-IDENTITY-ONLY
    #[test]
    fn the_directory_refuses_to_exceed_resource_bounds() {
        let fixture = Fixture::new();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let build = |builder: &WorkspaceFindDirectoryBuilder, count: usize| {
            let names = (0..count)
                .map(|index| format!("source{index}"))
                .collect::<Vec<_>>();
            let sources = names
                .iter()
                .map(|name| LayoutFindSource::new(name, SourceSetKind::Configuration, &root))
                .collect::<Vec<_>>();
            builder.build(
                &sources,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
        };
        let index = build(
            &WorkspaceFindDirectoryBuilder::default(),
            super::MAX_SOURCE_SETS,
        )
        .expect("the source-set limit itself must remain usable");
        let found = index.find(FindRequest::new("source0:Catalog.Валюты").unwrap());
        assert!(!found.is_nearest());
        assert!(found
            .candidates()
            .iter()
            .any(|candidate| candidate.at() == "source0:Catalog.Валюты"));

        for (label, builder, count) in [
            (
                "source sets",
                WorkspaceFindDirectoryBuilder::default(),
                super::MAX_SOURCE_SETS + 1,
            ),
            (
                "entries",
                WorkspaceFindDirectoryBuilder::with_document_limit(1),
                1,
            ),
            (
                "fact bytes",
                WorkspaceFindDirectoryBuilder::with_limits(super::DEFAULT_MAX_DOCUMENTS, 1),
                1,
            ),
        ] {
            let error = build(&builder, count).expect_err(label);
            assert_eq!(error.code().as_str(), "provider_limit_exceeded", "{label}");
        }
    }

    /// The one-pass name search answers exactly what ranking the whole
    /// directory answers: direct and nearest matches, kind and scope.
    #[test]
    fn name_search_ranks_like_the_full_directory() {
        use crate::application::v13::find::NameRanker;
        use unica_address::address::QualifiedAddress;

        let fixture = Fixture::new();
        write(
            &fixture.source.join("Catalogs/Валютные.xml"),
            &owner("Валютные", "Catalog", "Валютные счета", "").replace(
                "</Synonym>",
                "<v8:item><v8:lang>en</v8:lang><v8:content>Bank accounts</v8:content></v8:item></Synonym>",
            ),
        );
        // A stray descriptor next to a command directory names the same
        // command: the layout offers that address once.
        write(
            &fixture.source.join("Catalogs/Валюты/Commands/Обновить.xml"),
            &owner("Обновить", "Command", "Обновить", ""),
        );
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let sources = [LayoutFindSource::new(
            "main",
            SourceSetKind::Configuration,
            &root,
        )];
        let deadline = || ProviderDeadline::from_budget(Duration::from_secs(7));
        let directory = WorkspaceFindDirectoryBuilder::default()
            .build_for_search(&sources, deadline(), &CancellationToken::new())
            .unwrap()
            .index;
        let scope = QualifiedAddress::parse("main:Catalog.Валюты").unwrap();
        let requests = [
            FindRequest::new("Валют").unwrap(),
            FindRequest::new("валюты и курсы").unwrap(),
            FindRequest::new("Bank accounts").unwrap(),
            FindRequest::new("Форма").unwrap(),
            FindRequest::new("Печать").unwrap(),
            FindRequest::new("Вылюты").unwrap(),
            FindRequest::new("нет такого").unwrap(),
            FindRequest::new("Валют")
                .unwrap()
                .with_kind("Catalog")
                .unwrap(),
            FindRequest::new("Форма").unwrap().with_scope(scope.clone()),
            FindRequest::new("Catalogs/Валюты.xml").unwrap(),
            FindRequest::new("Обновить").unwrap(),
        ];
        for request in requests {
            let expected = directory
                .find_all_checked(request.clone(), deadline(), &CancellationToken::new())
                .unwrap();
            let search = |keep, after: Option<(usize, String)>| {
                WorkspaceFindDirectoryBuilder::default()
                    .search_names(
                        &sources,
                        NameRanker::new(request.clone(), [scope.to_string()], keep, after),
                        deadline(),
                        &CancellationToken::new(),
                    )
                    .unwrap()
            };
            let candidates = |names: &crate::application::v13::find::RankedNames| {
                names
                    .candidates
                    .iter()
                    .map(|(_, candidate)| candidate.clone())
                    .collect::<Vec<_>>()
            };
            let searched = search(usize::MAX, None);
            assert_eq!(
                candidates(&searched.names),
                expected.candidates(),
                "{request:?}"
            );
            assert_eq!(searched.names.nearest, expected.is_nearest(), "{request:?}");
            assert_eq!(searched.names.matched, expected.candidates().len());
            // Pages of one candidate, each resuming after the last one shown,
            // walk the whole answer in order; every page counts and
            // fingerprints all matches as the whole answer does.
            let mut paged = Vec::new();
            let mut after = None;
            loop {
                let page = search(1, after.clone());
                assert_eq!(page.names.matched, searched.names.matched);
                assert_eq!(page.names.fingerprint, searched.names.fingerprint);
                assert_eq!(
                    page.names.largest_item_bytes,
                    searched.names.largest_item_bytes
                );
                assert!(page.names.candidates.len() <= 1);
                let Some((score, candidate)) = page.names.candidates.first() else {
                    break;
                };
                after = Some((*score, candidate.at().to_owned()));
                paged.push(candidate.clone());
            }
            assert_eq!(paged, expected.candidates(), "{request:?}");
            if request == FindRequest::new("Вылюты").unwrap() {
                assert!(expected.is_nearest() && !expected.candidates().is_empty());
            }
            if request == FindRequest::new("Валют").unwrap() {
                assert!(expected.candidates().len() >= 2);
            }
            assert!(searched.present.contains("main:Catalog.Валюты"));
            assert!(!searched.present.contains("main:Catalog.Нет"));
        }
    }

    #[test]
    fn name_search_lists_a_collection_whole() {
        use crate::application::v13::find::NameRanker;

        let fixture = Fixture::new();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let sources = [LayoutFindSource::new(
            "main",
            SourceSetKind::Configuration,
            &root,
        )];
        let builder = WorkspaceFindDirectoryBuilder::default().with_collection_limit_for_test(1);
        let searched = builder
            .search_names(
                &sources,
                NameRanker::new(FindRequest::new("Валюты").unwrap(), [], 1, None),
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .expect("a name search is not bounded by the layout collection limit");
        assert_eq!(searched.names.candidates[0].1.at(), "main:Catalog.Валюты");
    }

    /// rule: INV.SOURCE.FIND-IDENTITY-ONLY
    #[test]
    fn the_directory_observes_cancellation() {
        let fixture = Fixture::new();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let error = WorkspaceFindDirectoryBuilder::default()
            .build(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &cancellation,
            )
            .unwrap_err();
        assert_eq!(error.code().as_str(), "cancelled");
    }

    /// rule: INV.SOURCE.FIND-IDENTITY-ONLY
    /// rule: INV.SOURCE.RESOLVED-RESOURCE-IDENTITY
    #[test]
    fn an_external_root_publishes_its_owner_and_never_the_dump_sidecar() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().canonicalize().unwrap().join("processor");
        write(
            &source.join("Импорт.xml"),
            &owner(
                "Импорт",
                "ExternalDataProcessor",
                "Импорт данных",
                "<Form>Основная</Form>",
            ),
        );
        write(
            &source.join("Импорт/Forms/Основная.xml"),
            &owner("Основная", "Form", "Основная форма", ""),
        );
        // A Designer dump keeps this sidecar beside the owner descriptor.
        write(
            &source.join("ConfigDumpInfo.xml"),
            r#"<?xml version="1.0" encoding="UTF-8"?><ConfigDumpInfo xmlns="http://v8.1c.ru/8.3/xcf/dumpinfo" format="Hierarchical" version="2.20"/>"#,
        );
        let retained = unica_workspace::read::open_source_directory(&source).unwrap();
        let index = WorkspaceFindDirectoryBuilder::default()
            .build(
                &[LayoutFindSource::new(
                    "processor",
                    SourceSetKind::ExternalProcessor,
                    &retained,
                )],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(
            single(&index, "Импорт"),
            (
                "processor:ExternalDataProcessor.Импорт".to_string(),
                "Импорт.xml".to_string()
            )
        );
        assert_eq!(
            single(&index, "Основная").0,
            "processor:ExternalDataProcessor.Импорт.Form.Основная"
        );
        for query in ["ConfigDumpInfo", "ConfigDumpInfo.xml"] {
            let found = index.find(FindRequest::new(query).unwrap());
            assert!(
                found.is_nearest() || found.candidates().is_empty(),
                "the dump sidecar became an object: {found:?}"
            );
        }
        // An external source set has no configuration root, so nothing may
        // answer its export path.
        let fabricated = index.find(FindRequest::new("Configuration.xml").unwrap());
        assert!(
            fabricated
                .candidates()
                .iter()
                .all(|candidate| candidate.reason() != "exportPath"),
            "an external source set advertised a configuration export path: {fabricated:?}"
        );
        let builder = WorkspaceFindDirectoryBuilder::default();
        let source = [LayoutFindSource::new(
            "processor",
            SourceSetKind::ExternalProcessor,
            &retained,
        )];
        for (path, expected) in [
            ("Импорт.xml", "processor:ExternalDataProcessor.Импорт"),
            (
                "Импорт/Forms/Основная.xml",
                "processor:ExternalDataProcessor.Импорт.Form.Основная.Metadata",
            ),
        ] {
            let entry = builder
                .locate_path(
                    &source,
                    path,
                    ProviderDeadline::from_budget(Duration::from_secs(7)),
                    &CancellationToken::new(),
                )
                .unwrap()
                .expect("the external owner or form is placed");
            assert_eq!(entry.at(), expected);
        }
        assert!(builder
            .locate_path(
                &source,
                "ConfigDumpInfo.xml",
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap()
            .is_none());
    }

    #[test]
    fn external_alias_name_search_keeps_proven_neighbours_after_a_local_read_failure() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().canonicalize().unwrap();
        write(
            &path.join("source.xml"),
            &owner("Actual", "ExternalDataProcessor", "Actual title", ""),
        );
        write(
            &path.join("unreadable.xml"),
            &owner("Hidden", "ExternalDataProcessor", "Hidden", ""),
        );
        let root = unica_workspace::read::open_source_directory(&path).unwrap();
        let reader = Arc::new(
            |file: &unica_source_contract::read::SourceFile, relative: &Path| {
                if relative == Path::new("unreadable.xml") {
                    Err(super::DescriptorHeadReadError::Local(
                        io::ErrorKind::PermissionDenied,
                    ))
                } else {
                    super::read_descriptor_head_prefix(file, relative)
                }
            },
        );
        let builder = WorkspaceFindDirectoryBuilder::default().with_head_reader(reader);
        let sources = [LayoutFindSource::new(
            "external",
            SourceSetKind::ExternalProcessor,
            &root,
        )];
        let result = builder
            .build_for_search(
                &sources,
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(result.omissions.total, 1);
        assert_eq!(result.omissions.details[0].reason, "descriptor_unreadable");
        assert_eq!(
            single(&result.index, "Actual").0,
            "external:ExternalDataProcessor.Actual"
        );
        assert!(result
            .index
            .locate_address("external:ExternalDataProcessor.Hidden")
            .is_none());
    }

    #[test]
    fn external_alias_name_search_does_not_require_a_strict_native_inventory() {
        use unica_process::test_support::{skip_without_host_capability, HostCapability};
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().canonicalize().unwrap();
        write(
            &path.join("source.xml"),
            &owner("Actual", "ExternalDataProcessor", "Title", ""),
        );
        let unreadable = path.join("unreadable.xml");
        write(
            &unreadable,
            &owner("Hidden", "ExternalDataProcessor", "Hidden", ""),
        );
        let root = unica_workspace::read::open_source_directory(&path).unwrap();
        let permissions = fs::metadata(&unreadable).unwrap().permissions();
        if !unica_workspace::test_support::set_unix_mode_for_test(&unreadable, 0).unwrap() {
            skip_without_host_capability(
                HostCapability::UnixPermissionBits,
                "native denied-read control needs Unix permission bits",
            );
            return;
        }
        if fs::read(&unreadable).is_ok() {
            fs::set_permissions(&unreadable, permissions).unwrap();
            skip_without_host_capability(
                HostCapability::EnforcedPermissionBits,
                "privileged host bypasses denied permission bits",
            );
            return;
        }
        let result = WorkspaceFindDirectoryBuilder::default().build_for_search(
            &[LayoutFindSource::new(
                "external",
                SourceSetKind::ExternalProcessor,
                &root,
            )],
            ProviderDeadline::from_budget(Duration::from_secs(7)),
            &CancellationToken::new(),
        );
        fs::set_permissions(&unreadable, permissions).unwrap();
        let result = result.expect("a local file refusal must keep proven names");
        assert_eq!(result.omissions.total, 1);
        assert_eq!(
            single(&result.index, "Actual").0,
            "external:ExternalDataProcessor.Actual"
        );
    }

    #[test]
    fn external_alias_point_lookup_is_local_and_preserves_every_resource_path() {
        for (source_kind, kind) in [
            (SourceSetKind::ExternalProcessor, "ExternalDataProcessor"),
            (SourceSetKind::ExternalReport, "ExternalReport"),
        ] {
            let fixture = tempfile::tempdir().unwrap();
            let path = fixture.path().canonicalize().unwrap();
            write(
                &path.join("source.xml"),
                &owner(
                    "Actual",
                    kind,
                    "Title",
                    "<Form>Main</Form><Command>Run</Command>",
                ),
            );
            write(
                &path.join("source/Forms/Main.xml"),
                &owner("Main", "Form", "Main", ""),
            );
            write(&path.join("source/Forms/Main/Ext/Form.xml"), "<Form/>");
            write(
                &path.join("source/Forms/Main/Ext/Form/Module.bsl"),
                "// form",
            );
            write(&path.join("source/Ext/ObjectModule.bsl"), "// object");
            write(
                &path.join("source/Commands/Run/Ext/CommandModule.bsl"),
                "// command",
            );
            // A point lookup must never enumerate or parse this unrelated descriptor.
            write(&path.join("broken.xml"), "<broken");
            let retained = unica_workspace::read::open_source_directory(&path).unwrap();
            let sources = [LayoutFindSource::new("external", source_kind, &retained)];
            let builder = WorkspaceFindDirectoryBuilder::default();
            for (physical, suffix) in [
                ("source.xml", ""),
                ("source/Ext/ObjectModule.bsl", ".Module.Object"),
                ("source/Forms/Main.xml", ".Form.Main.Metadata"),
                ("source/Forms/Main/Ext/Form.xml", ".Form.Main"),
                (
                    "source/Forms/Main/Ext/Form/Module.bsl",
                    ".Form.Main.Module.Form",
                ),
                (
                    "source/Commands/Run/Ext/CommandModule.bsl",
                    ".Command.Run.Module.Command",
                ),
            ] {
                let found = builder
                    .locate_path(
                        &sources,
                        physical,
                        ProviderDeadline::from_budget(Duration::from_secs(7)),
                        &CancellationToken::new(),
                    )
                    .unwrap()
                    .unwrap();
                assert_eq!(found.at(), format!("external:{kind}.Actual{suffix}"));
                assert_eq!(found.placed_path(), Some(physical));
                assert_eq!(found.owner_descriptor(), Some("source.xml"));
            }
            // Name search preserves proven neighbours; logical inventory remains strict.
            let index = builder
                .build(
                    &sources,
                    ProviderDeadline::from_budget(Duration::from_secs(7)),
                    &CancellationToken::new(),
                )
                .unwrap();
            assert_eq!(single(&index, "Actual").1, "source.xml");
            fs::remove_file(path.join("broken.xml")).unwrap();
            let index = builder
                .build(
                    &sources,
                    ProviderDeadline::from_budget(Duration::from_secs(7)),
                    &CancellationToken::new(),
                )
                .unwrap();
            assert_eq!(single(&index, "Actual").1, "source.xml");
            assert_eq!(single(&index, "Title").0, format!("external:{kind}.Actual"));
        }
    }

    /// rule: INV.SOURCE.FIND-IDENTITY-ONLY
    #[test]
    fn the_directory_observes_its_operation_deadline() {
        let fixture = Fixture::new();
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let error = WorkspaceFindDirectoryBuilder::default()
            .build(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                ProviderDeadline::from_budget(Duration::ZERO),
                &CancellationToken::new(),
            )
            .unwrap_err();
        assert_eq!(error.code().as_str(), "deadline_exceeded");
    }

    /// rule: INV.SOURCE.FIND-IDENTITY-ONLY
    #[test]
    fn a_file_that_is_not_an_owner_descriptor_never_becomes_an_object() {
        let fixture = Fixture::new();
        // A stray file whose name looks like an object, a descriptor of the
        // wrong kind, and one whose declared name disagrees with the file.
        write(
            &fixture.source.join("Catalogs/Резервная копия.xml"),
            "<!-- not a descriptor -->",
        );
        write(
            &fixture.source.join("Catalogs/Подделка.xml"),
            &owner("Подделка", "Document", "Подделка", ""),
        );
        write(
            &fixture.source.join("Catalogs/Валюты/Forms/Чужая.xml"),
            &owner("Другая", "Form", "Другая форма", ""),
        );
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let index = WorkspaceFindDirectoryBuilder::default()
            .build(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap();
        for query in [
            "Резервная копия",
            "main:Catalog.Подделка",
            "main:Catalog.Валюты.Form.Чужая",
        ] {
            let found = index.find(FindRequest::new(query).unwrap());
            assert!(
                found.is_nearest() || found.candidates().is_empty(),
                "a file that declares no matching owner became an object: {query}: {found:?}"
            );
        }
        // The real objects beside them are still there.
        assert_eq!(single(&index, "Валюты").0, "main:Catalog.Валюты");
        assert_eq!(
            single(&index, "ФормаЭлемента").0,
            "main:Catalog.Валюты.Form.ФормаЭлемента"
        );
    }

    /// rule: INV.SOURCE.FIND-IDENTITY-ONLY
    #[test]
    fn a_descriptor_whose_attributes_start_on_a_new_line_is_still_an_object() {
        let fixture = Fixture::new();
        write(
            &fixture.source.join("Catalogs/Склады.xml"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<MetaDataObject xmlns=\"http://v8.1c.ru/8.3/MDClasses\" xmlns:v8=\"http://v8.1c.ru/8.1/data/core\" version=\"2.20\">\n  <Catalog\n    uuid=\"10000000-0000-4000-8000-000000000002\">\n    <Properties><Name>Склады</Name></Properties>\n    <ChildObjects/>\n  </Catalog>\n</MetaDataObject>",
        );
        let root = unica_workspace::read::open_source_directory(&fixture.source).unwrap();
        let index = WorkspaceFindDirectoryBuilder::default()
            .build(
                &[LayoutFindSource::new(
                    "main",
                    SourceSetKind::Configuration,
                    &root,
                )],
                ProviderDeadline::from_budget(Duration::from_secs(7)),
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(
            single(&index, "Склады"),
            (
                "main:Catalog.Склады".to_string(),
                "Catalogs/Склады.xml".to_string()
            )
        );
    }
}
