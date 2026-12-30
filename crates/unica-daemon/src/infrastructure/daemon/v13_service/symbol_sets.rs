//! Одна выдача для нескольких независимых символьных индексов.
use super::*;
use unica_code_intelligence::coordinator::CodeIntelligenceDeadlines;
use unica_code_intelligence::model::{
    ProviderIdentity, ProviderSearchHit, ProviderSearchSection, ProviderSectionStatus as Status,
    SearchOrdering, SearchRanking, SearchTermination, SearchTerminationCode,
};

pub(super) fn search(
    names: &[String],
    registry: &CodeIntelligenceRegistry,
    request: &SearchRequest,
    cancellation: &CancellationToken,
    deadlines: CodeIntelligenceDeadlines,
    resolve: impl Fn(&str) -> Option<CodeIntelligenceContext> + Sync,
) -> Result<SearchWindow, Box<DomainResult>> {
    let role = ProviderRole::Symbol;
    let identity = registry
        .search_providers()
        .find(|p| p.identity().role == role)
        .map(|p| p.identity())
        .ok_or_else(|| {
            Box::new(error_result_detailed(
                None,
                RefusalDetail::ProviderAbsent,
                no_search_provider_message(role),
            ))
        })?;
    let deadline = ProviderDeadline::from_budget(deadlines.search_total_timeout());
    let run = |name: &str| {
        let timeout = || {
            ProviderSearchSection::timed_out(
                identity.clone(),
                SearchRanking::Provider,
                SearchOrdering::Provider,
                Vec::new(),
                Vec::new(),
            )
            .expect("empty timed out search")
        };
        if deadline.is_elapsed() || cancellation.is_cancelled() {
            return timeout();
        }
        let Some(context) = resolve(name) else {
            return ProviderSearchSection::unavailable(
                identity.clone(),
                "source set unavailable".into(),
            );
        };
        let remaining = deadline
            .finite_remaining()
            .expect("finite symbol search deadline");
        if remaining.is_zero() || cancellation.is_cancelled() {
            return timeout();
        }
        let execution = search_selected_role(
            registry,
            role,
            request,
            &context,
            cancellation,
            deadlines.within_search_budget(remaining),
        );
        if let Ok(mut execution) = execution {
            if execution.result.sections.len() == 1 {
                let section = execution.result.sections.remove(0);
                if section.identity == identity {
                    return section;
                }
            }
        }
        ProviderSearchSection::failed(identity.clone(), "invalid symbol search result".into())
    };
    let mut window = SymbolWindow::new();
    // Не создаём по потоку на каждый набор проекта. Внутри порции
    // независимые индексы используют остаток одного и того же срока.
    let width = std::thread::available_parallelism().map_or(1, usize::from);
    for chunk in names.chunks(width) {
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        if deadline.is_elapsed() {
            for name in chunk {
                window.push(name, run(name));
            }
            continue;
        }
        std::thread::scope(|scope| {
            let workers = chunk
                .iter()
                .map(|name| std::thread::Builder::new().spawn_scoped(scope, || run(name)))
                .collect::<Vec<_>>();
            for (name, worker) in chunk.iter().zip(workers) {
                let section = match worker {
                    Ok(handle) => handle.join().unwrap_or_else(|_| {
                        ProviderSearchSection::failed(
                            identity.clone(),
                            "symbol search worker failed".into(),
                        )
                    }),
                    Err(_) => ProviderSearchSection::capacity_exhausted(
                        identity.clone(),
                        "symbol search worker unavailable".into(),
                    ),
                };
                window.push(name, section);
            }
        });
    }
    if cancellation.is_cancelled() {
        return Err(cancelled());
    }
    window.finish()
}

pub(super) fn failure_page(
    cursors: &SearchCursorStore,
    binding: &SearchCursorBinding,
    cursor: Option<&str>,
    failure: DomainResult,
) -> DomainResult {
    // У отказа без находок нет отпечатка прежнего окна. Владелец
    // курсора различает другой вопрос и изменившийся ответ.
    if let Some(token) = cursor {
        if let Err(error) = cursors.read(token, binding) {
            return error.into_result(None);
        }
    }
    failure
}

fn cancelled() -> Box<DomainResult> {
    Box::new(error_result(
        None,
        RefusalCode::Cancelled,
        "symbol search cancelled",
    ))
}

/// Порядок в общем окне задают позиция внутри набора и порядок допуска.
/// Ранги и оценки разных индексов не сравнимы. При добавлении очередного
/// набора уже вытесненное попадание не может вернуться в первые 200.
#[derive(Default)]
pub(super) struct SymbolWindow {
    fingerprint: Sha256,
    hits: BTreeMap<(usize, usize), ProviderSearchHit>,
    searched: Vec<String>,
    omitted: Vec<Value>,
    limited: Vec<Value>,
    indexes: BTreeMap<String, Value>,
    total: usize,
    truncated: bool,
    identity: Option<ProviderIdentity>,
    failure: Option<ProviderSearchSection>,
}

impl SymbolWindow {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn push(&mut self, name: &str, mut section: ProviderSearchSection) {
        // Даже вытесненные за общее окно попадания входят в ответ индекса.
        // В курсор попадает только отпечаток, без служебных сообщений.
        self.fingerprint.update(
            serde_json::to_vec(&(name, &section)).expect("provider section is serializable"),
        );
        let order = self.searched.len() + self.omitted.len();
        self.identity
            .get_or_insert_with(|| section.identity.clone());
        let count = section.hits.len();
        self.total = self
            .total
            .saturating_add(section.matches.total.unwrap_or(count));
        for (position, hit) in std::mem::take(&mut section.hits).into_iter().enumerate() {
            self.hits.insert((position, order), hit);
            if self.hits.len() > PROVIDER_SEARCH_FETCH_LIMIT {
                self.hits.pop_last();
                self.truncated = true;
            }
        }
        if section.index_build_id.is_some()
            || section.index_maintenance.is_some()
            || section.index_freshness.is_some()
        {
            let mut index = Map::new();
            if let Some(id) = &section.index_build_id {
                index.insert("indexBuildId".into(), json!(id));
            }
            if let Some(status) = &section.index_maintenance {
                index.insert("indexMaintenance".into(), json!(status));
            }
            if let Some(freshness) = &section.index_freshness {
                index.insert("indexFreshness".into(), json!(freshness));
            }
            self.indexes.insert(name.into(), Value::Object(index));
        }
        if section.search_complete {
            self.searched.push(name.into());
            return;
        }
        let reason = public_termination(section.termination.clone())
            .unwrap_or_else(SearchTermination::provider_failed);
        let mut detail = json!({
            "sourceSet": name,
            "reason": reason.code,
            "retryable": reason.retryable,
        });
        if let Some(code) = &reason.detail_code {
            detail["detailCode"] = json!(code);
        }
        if section.additional_limit_reached {
            detail["limitReached"] = json!(true);
        }
        if count == 0 {
            self.omitted.push(detail);
        } else {
            self.searched.push(name.into());
            self.limited.push(detail);
        }
        // При смешанном исходе потеря источника важнее ограничения окна.
        if self.failure.as_ref().is_none_or(|old| {
            old.status == Status::LimitReached && section.status != Status::LimitReached
        }) {
            section.termination = Some(reason);
            self.failure = Some(section);
        }
    }

    pub(super) fn finish(self) -> Result<SearchWindow, Box<DomainResult>> {
        let complete = self.failure.is_none() && !self.truncated;
        let mut coverage = json!({
            "complete": complete,
            "searched": self.searched,
            "omitted": self.omitted,
            "limited": self.limited,
        });
        if !self.indexes.is_empty() {
            coverage["indexes"] = json!(self.indexes);
        }
        let mut termination = self.failure.as_ref().and_then(|s| s.termination.clone());
        let status = if self.hits.is_empty() {
            if let Some(mut failure) = self.failure {
                // Версия относится только к своему набору в sourceCoverage.
                failure.index_build_id = None;
                failure.index_maintenance = None;
                let mut result = provider_search_failure(failure);
                if let Some(data) = &mut result.data {
                    data["matches"][0]["sourceCoverage"] = coverage;
                }
                return Err(Box::new(result));
            }
            Status::Empty
        } else if complete {
            Status::Ok
        } else if termination
            .as_ref()
            .is_some_and(|reason| reason.code != SearchTerminationCode::LimitReached)
        {
            Status::Partial
        } else {
            termination = Some(SearchTermination::limit_reached());
            Status::LimitReached
        };
        let identity = self.identity.expect("search over multiple admitted sets");
        let diagnostics = if complete {
            Vec::new()
        } else {
            vec!["Symbol search is incomplete; see sourceCoverage"]
        };
        let section = json!({
            "role": identity.role,
            "provider": identity.provider,
            "status": status,
            "termination": termination,
            "searchComplete": complete,
            "ranking": "provider",
            "ordering": "roundRobin",
            "sourceCoverage": coverage,
            "matches": {
                "returned": self.hits.len(),
                "total": self.total,
                "relation": if complete { "exact" } else { "lowerBound" },
            },
            "diagnostics": diagnostics,
            "indexFreshness": "unknown",
        });
        Ok(SearchWindow {
            source_fingerprint: Some(self.fingerprint.finalize().into()),
            section,
            hits: self.hits.into_values().collect(),
            warnings: Vec::new(),
            complete,
        })
    }
}
