use serde_json::{json, Map, Value};
use std::path::Path;
use std::time::Duration;
use unica_analysis_services::{WorkspaceServiceBslCall, WorkspaceServiceManager};
use unica_code_intelligence::current_outline::render_current_source_outline;
use unica_code_intelligence::model::*;
use unica_code_intelligence::provider_sections::*;
use unica_code_intelligence::source_locations::{SearchLocationProjector, SearchSourceBindings};
use unica_process::mcp_session::McpToolOutput;
use unica_work_control::cancellation::{cancelled_error, CancellationToken, CANCELLED_PREFIX};
use unica_work_control::provider_deadline::ProviderDeadline;
/// ADR-0020: the outline is built from the current BSL file by the pinned
/// `bsl-parser`, so it belongs to this provider and not to the index.
const BSL_ANALYZER_CAPABILITIES: &[ProviderCapability] = &[
    ProviderCapability::Search,
    ProviderCapability::Outline,
    ProviderCapability::CallGraph,
    ProviderCapability::GraphOverview,
];

/// Канал к MCP анализатора.
///
/// Имя инструмента — параметр, а не часть имени метода: профиль `workspace`
/// публикует девять инструментов, и поиск с графом идут одним маршрутом.
/// Метод на каждый инструмент отличался бы от соседа одним литералом, а шов
/// для подмены в проверках нужен один — иначе запрос графа не перехватить, не
/// поднимая движок.
/// Бюджет вывода `search_code`. Страницы ответа нарезает сама Unica, поэтому
/// анализатор не должен резать окно раньше своего предела в 50 попаданий.
// resource-limit: bsl-analyzer.search-output-budget-tokens
// class: step
// unit: count
// scope: request
// value: 50000
// resource: Бюджет вывода одного запроса search_code к анализатору
// status: unproven
// origin: умолчание анализатора 6000 токенов срезало окно до 9–10 попаданий на настоящей конфигурации
// problem: без явного бюджета анализатор обрезал результат раньше своего предела в 50 попаданий
// on-reach: секция сообщает limitReached и нижнюю оценку, причина остаётся в диагностике
// review: 50 попаданий на Бухгалтерии для Казахстана заняли 25 КБ текста; предел проверен на одной конфигурации
const BSL_ANALYZER_SEARCH_OUTPUT_BUDGET: u64 = 50_000;
/// Предел длины причины из stderr анализатора в символах.
// resource-limit: bsl-analyzer.stderr-reason-chars
// class: step
// unit: chars
// scope: request
// value: 300
// resource: Длина причины из stderr анализатора в ответе поиска
// status: unproven
// origin: журнал сборки индекса занимал страницу ответа и вытеснял попадания
// problem: журнал процесса растёт вместе с процессом, а в ответ нужна короткая причина
// on-reach: строка обрезается; журнал в ответ не попадает
// review: предел одной строки причины; журнал отсекается независимо от него
const BSL_ANALYZER_STDERR_REASON_MAX_CHARS: usize = 300;

pub trait BslToolClient: Send + Sync {
    fn call(
        &self,
        tool: &'static str,
        context: &CodeIntelligenceContext,
        arguments: Value,
        timeout: Duration,
        cancellation: &CancellationToken,
    ) -> Result<McpToolOutput, String>;

    /// A call that gives way to the agent's: while it holds the analyzer, an
    /// arriving MCP call cancels it there, and it fails with a `cancelled:`
    /// error. The editor's door calls this way (`mcp-priority`).
    fn call_yielding(
        &self,
        tool: &'static str,
        context: &CodeIntelligenceContext,
        arguments: Value,
        timeout: Duration,
        cancellation: &CancellationToken,
    ) -> Result<McpToolOutput, String> {
        self.call(tool, context, arguments, timeout, cancellation)
    }
    /// A caller-owned cutoff, including absence, over the prepared service route.
    fn call_before(
        &self,
        tool: &'static str,
        context: &CodeIntelligenceContext,
        arguments: Value,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
        yields: bool,
    ) -> Result<McpToolOutput, String>;
}

pub struct WorkspaceBslToolClient {
    pub environment:
        fn() -> std::sync::Arc<dyn unica_analysis_services::backend::ServiceEnvironment>,
}

impl BslToolClient for WorkspaceBslToolClient {
    fn call(
        &self,
        tool: &'static str,
        context: &CodeIntelligenceContext,
        arguments: Value,
        timeout: Duration,
        cancellation: &CancellationToken,
    ) -> Result<McpToolOutput, String> {
        WorkspaceServiceManager::new((self.environment)()).call_bsl_mcp_cancellable_with_budget(
            &context.workspace,
            &context.source_root.path,
            WorkspaceServiceBslCall::new(tool, arguments, timeout, timeout),
            cancellation,
        )
    }

    fn call_yielding(
        &self,
        tool: &'static str,
        context: &CodeIntelligenceContext,
        arguments: Value,
        timeout: Duration,
        cancellation: &CancellationToken,
    ) -> Result<McpToolOutput, String> {
        WorkspaceServiceManager::new((self.environment)()).call_bsl_mcp_cancellable_with_budget(
            &context.workspace,
            &context.source_root.path,
            WorkspaceServiceBslCall::new(tool, arguments, timeout, timeout).yielding(),
            cancellation,
        )
    }
    fn call_before(
        &self,
        tool: &'static str,
        context: &CodeIntelligenceContext,
        arguments: Value,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
        yields: bool,
    ) -> Result<McpToolOutput, String> {
        WorkspaceServiceManager::new((self.environment)()).call_bsl_mcp_before(
            &context.workspace,
            &context.source_root.path,
            unica_analysis_services::protocol::PreparedBslCall {
                tool_name: tool.to_owned(),
                tool_args: arguments,
                yields,
            },
            cancellation,
            deadline,
        )
    }
}

pub struct BslAnalyzerProvider<'a> {
    bindings: SearchSourceBindings,
    client: &'a (dyn BslToolClient + Send + Sync),
}

impl<'a> BslAnalyzerProvider<'a> {
    pub fn new(
        client: &'a (dyn BslToolClient + Send + Sync),
        bindings: SearchSourceBindings,
    ) -> Self {
        Self { client, bindings }
    }

    /// Спросить у анализатора рёбра вызовов одного направления.
    ///
    /// Канал тот же, которым идёт поиск: инструмент `graph` живёт в том же
    /// профиле MCP, и второго маршрута под граф не заводится.
    fn read_call_graph(
        &self,
        direction: CallGraphDirection,
        id: &str,
        limit: usize,
        context: &CodeIntelligenceContext,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<ProviderReadOutcome, String> {
        let arguments = json!({
            "action": direction.analyzer_action(),
            "id": id,
            "max_nodes": limit,
            "edge_kinds": ["call"],
        });
        let mut outcome = ProviderReadOutcome {
            provider: ProviderId::BslAnalyzer.identity(),
            ok: true,
            summary: String::new(),
            warnings: Vec::new(),
            errors: Vec::new(),
            artifacts: Vec::new(),
            stdout: None,
            stderr: None,
            data: None,
        };
        let output = match if cancellation.is_cancelled() {
            Err(cancelled_error("bsl-analyzer graph stopped before request"))
        } else {
            deadline
                .finite_remaining()
                .map_err(|error| error.to_string())
                .and_then(|timeout| {
                    self.client
                        .call("graph", context, arguments, timeout, cancellation)
                })
        } {
            Ok(output) => output,
            // Движок не поставлен или не ответил. Это названное состояние, а не
            // нулевой счёт: читателю важно знать, что графа нет, а не что
            // вызовов нет.
            Err(error) => {
                outcome.ok = false;
                outcome.summary = format!(
                    "{} could not reach the call graph",
                    ProviderId::BslAnalyzer.as_str()
                );
                outcome.errors = vec![error];
                outcome.data = Some(CodeIntelligenceReadData::CallGraph(CallGraphResult {
                    state: CallGraphState::Unavailable,
                    total: None,
                    edges: Vec::new(),
                    revision: None,
                    stale: None,
                    complete: false,
                }));
                return Ok(outcome);
            }
        };
        let value: Value = serde_json::from_str(output.result_text.trim())
            .map_err(|error| format!("invalid call graph answer from the analyzer: {error}"))?;
        if value.get("status").and_then(Value::as_str) != Some("loading")
            && value["result"]["error"].is_null()
            && value["result"]["root"]["id"].as_str() != Some(id)
        {
            return Err("call graph provider answered for another method".to_string());
        }
        match parse_call_graph_answer(&value, direction) {
            Ok(result) => {
                outcome.summary = match result.total {
                    Some(total) => format!(
                        "{} answered {total} {} edge(s)",
                        ProviderId::BslAnalyzer.as_str(),
                        direction.analyzer_action()
                    ),
                    None => format!(
                        "{} is still indexing the call graph",
                        ProviderId::BslAnalyzer.as_str()
                    ),
                };
                outcome.data = Some(CodeIntelligenceReadData::CallGraph(result));
            }
            // Неизвестный узел и прочие названные отказы анализатора остаются
            // отказами: подставить за них пустую страницу значило бы сказать
            // «вызовов нет» там, где метода нет вовсе.
            Err(error) => {
                outcome.ok = false;
                outcome.summary = format!(
                    "{} refused the call graph request",
                    ProviderId::BslAnalyzer.as_str()
                );
                outcome.errors = vec![error];
            }
        }
        Ok(outcome)
    }
}

impl CodeIntelligenceProvider for BslAnalyzerProvider<'_> {
    fn identity(&self) -> unica_code_intelligence::model::ProviderIdentity {
        ProviderId::BslAnalyzer.identity()
    }

    fn capabilities(&self) -> &[ProviderCapability] {
        BSL_ANALYZER_CAPABILITIES
    }

    fn read(
        &self,
        request: &CodeIntelligenceReadRequest,
        context: &CodeIntelligenceContext,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<ProviderReadOutcome, String> {
        if matches!(request, CodeIntelligenceReadRequest::GraphOverview) {
            let output = self.client.call(
                "graph",
                context,
                json!({"action":"overview","top":0}),
                deadline.finite_remaining().map_err(|e| e.to_string())?,
                cancellation,
            )?;
            return Ok(overview_outcome(&output.result_text));
        }
        if let CodeIntelligenceReadRequest::CallGraph {
            id,
            direction,
            limit,
        } = request
        {
            return self.read_call_graph(*direction, id, *limit, context, deadline, cancellation);
        }
        let CodeIntelligenceReadRequest::Outline {
            path,
            include_methods,
        } = request
        else {
            return Err(format!(
                "provider {} does not implement {:?}",
                ProviderId::BslAnalyzer.as_str(),
                request.capability()
            ));
        };
        let tool_name = request.operation_name();
        let mut outcome = ProviderReadOutcome {
            provider: ProviderId::BslAnalyzer.identity(),
            ok: true,
            summary: format!("{tool_name} completed from the current BSL source"),
            warnings: Vec::new(),
            errors: Vec::new(),
            artifacts: Vec::new(),
            stdout: None,
            stderr: None,
            data: None,
        };
        match render_current_source_outline(path, *include_methods, context, deadline, cancellation)
        {
            Ok((result, module)) => {
                // The successful renderer returns the identity of the same file
                // it read. Resolving the argument independently here could
                // claim a missing path or race a symlink change.
                outcome.artifacts = vec![module.display().to_string()];
                outcome.data = Some(CodeIntelligenceReadData::Outline(result));
            }
            Err(error) if error.starts_with(CANCELLED_PREFIX) => {
                // Same shape as `AdapterOutcome::cancelled`: the prefixed error
                // is the summary, and a stopped call claims no artifacts.
                outcome.ok = false;
                outcome.summary = error.clone();
                outcome.errors = vec![error];
                outcome.artifacts = Vec::new();
            }
            Err(error) => {
                outcome.ok = false;
                outcome.summary = format!("{tool_name} could not outline the current module");
                outcome.errors = vec![error];
            }
        }
        Ok(outcome)
    }

    fn search(
        &self,
        request: &SearchRequest,
        context: &CodeIntelligenceContext,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> ProviderSearchSection {
        if cancellation.is_cancelled() {
            return failed_section(
                ProviderId::BslAnalyzer,
                cancelled_error("bsl-analyzer search stopped before request"),
            );
        }
        if has_targeted_search_scope(context) {
            return unavailable_targeted_scope_section(ProviderId::BslAnalyzer);
        }
        let timeout = match deadline.finite_remaining() {
            Ok(timeout) => timeout,
            Err(error) => return unavailable_section(ProviderId::BslAnalyzer, error.to_string()),
        };
        if timeout.is_zero() {
            return failed_section(
                ProviderId::BslAnalyzer,
                "bsl-analyzer provider deadline exceeded".to_string(),
            );
        }
        let arguments = json!({
            "action": "search_code",
            "query": request.query,
            "limit": request.limit,
            "max_output_tokens": BSL_ANALYZER_SEARCH_OUTPUT_BUDGET,
        });
        match self
            .client
            .call("search", context, arguments, timeout, cancellation)
        {
            Ok(output) => {
                let mut section = parse_bsl_analyzer_search(
                    &output.result_text,
                    context,
                    request.limit,
                    cancellation,
                    self.bindings,
                );
                if matches!(
                    section.status,
                    ProviderSectionStatus::Ok
                        | ProviderSectionStatus::Empty
                        | ProviderSectionStatus::LimitReached
                        | ProviderSectionStatus::Partial
                ) {
                    section.index_freshness = Some("unknown".to_string());
                }
                // Журнал процесса в ответ не попадает: он растёт вместе с процессом и
                // занимал бы страницу. Причину даёт только сам отказ поставщика или
                // ожидание индекса; истечение срока и неполный результат её не несут.
                let names_a_cause = match section.status {
                    ProviderSectionStatus::Ok
                    | ProviderSectionStatus::Empty
                    | ProviderSectionStatus::LimitReached
                    | ProviderSectionStatus::Partial => false,
                    ProviderSectionStatus::TimedOut => section
                        .termination
                        .as_ref()
                        .is_some_and(|termination| {
                            termination.code
                                == unica_code_intelligence::model::SearchTerminationCode::DependencyPending
                        }),
                    ProviderSectionStatus::Unavailable | ProviderSectionStatus::Failed => true,
                };
                if names_a_cause {
                    if let Some(reason) = stderr_reason(&output.stderr) {
                        section
                            .diagnostics
                            .push(format!("bsl-analyzer stderr: {reason}"));
                    }
                }
                section
            }
            Err(error) if (self.bindings.engine_absent)(&context.workspace.cwd, "bsl-analyzer") => {
                unavailable_section(ProviderId::BslAnalyzer, error)
            }
            Err(error) => failed_section(ProviderId::BslAnalyzer, error),
        }
    }
}

/// Служебные строки обычного текстового ответа: легенда меток и готовый индекс.
fn is_search_listing_frame(line: &str) -> bool {
    line.starts_with("Modality tag per hit:")
        || matches!(
            line,
            "Indexing lexical: ready" | "Indexing semantic: ready" | "Indexing semantic: disabled"
        )
}

/// Последняя строка stderr, которая не является строкой журнала процесса.
fn stderr_reason(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty() && !is_process_log_line(line))
        .map(|line| {
            line.chars()
                .take(BSL_ANALYZER_STDERR_REASON_MAX_CHARS)
                .collect()
        })
}

/// Журнал анализатора пишется как `<время> <уровень> <сообщение>`; ошибка остаётся причиной.
fn is_process_log_line(line: &str) -> bool {
    let mut words = line.split_whitespace();
    let stamped = words.next().is_some_and(|stamp| {
        stamp.len() >= 19 && stamp.as_bytes()[4] == b'-' && stamp.as_bytes()[10] == b'T'
    });
    stamped && matches!(words.next(), Some("TRACE" | "DEBUG" | "INFO" | "WARN"))
}

/// The pending reason of a no-hits answer whose footer names exactly the
/// lexical and the semantic index, at least one of them still queued or
/// running, or the lexical one held by its own update so that its state could
/// not be read (`unknown`; the analyzer reports it only for a busy lock, and
/// then the semantic state is often unreadable too).
/// Any other state, a repeated index, a tail after a state other than
/// `running` or any other line keeps the answer failed.
fn pending_index_footer(lines: &[&str]) -> Option<&'static str> {
    let ["No results found.", first, second] = lines else {
        return None;
    };
    fn state<'a>(line: &'a str, kind: &str, allowed: &[&'a str]) -> Option<&'a str> {
        let rest = line
            .strip_prefix("Indexing ")?
            .strip_prefix(kind)?
            .strip_prefix(": ")?;
        // Only a running pass carries a phase ` (parsing)` and progress
        // `: 1/2 chunks`; every other state is the whole line.
        let state = match rest.strip_prefix("running") {
            Some(tail) if tail.is_empty() || tail.starts_with(" (") || tail.starts_with(": ") => {
                "running"
            }
            _ => rest,
        };
        allowed.iter().copied().find(|allowed| *allowed == state)
    }
    const LEXICAL: &[&str] = &["ready", "waiting", "running", "unknown"];
    const SEMANTIC: &[&str] = &["ready", "disabled", "waiting", "running", "unknown"];
    let (lexical, semantic) = match (
        state(first, "lexical", LEXICAL),
        state(second, "semantic", SEMANTIC),
    ) {
        (Some(lexical), Some(semantic)) => (lexical, semantic),
        _ => (
            state(second, "lexical", LEXICAL)?,
            state(first, "semantic", SEMANTIC)?,
        ),
    };
    // A semantic `unknown` can also be lasting (unverified identity or
    // coverage); it counts as pending only beside a lexical index in flux.
    match (lexical, semantic) {
        ("running" | "unknown", _) => Some("updatingIndex"),
        (_, "unknown") => None,
        (_, "running") => Some("buildingIndex"),
        ("waiting", _) | (_, "waiting") => Some("indexQueued"),
        _ => None,
    }
}

/// The pending reason of the analyzer's other no-hits wordings: the overlay
/// warm-up sentence over a known footer, or the plain sentence followed only
/// by `Indexing pending: …` lines before any index pass reports a state.
fn pending_index_sentence(lines: &[&str]) -> Option<&'static str> {
    let index_state = |line: &&str| {
        ["Indexing lexical: ", "Indexing semantic: "]
            .iter()
            .filter_map(|prefix| line.strip_prefix(prefix))
            .any(|state| matches!(state, "ready" | "disabled") || state.starts_with("running"))
    };
    match lines.split_first()? {
        (&"No results found (overlay is warming up, only baseline search available).", tail)
            if tail.iter().all(index_state) =>
        {
            Some("updatingIndex")
        }
        (&"No results found.", tail)
            if !tail.is_empty()
                && tail
                    .iter()
                    .all(|line| line.starts_with("Indexing pending: ")) =>
        {
            Some("buildingIndex")
        }
        _ => None,
    }
}

pub fn parse_bsl_analyzer_search(
    text: &str,
    context: &CodeIntelligenceContext,
    requested_limit: usize,
    cancellation: &CancellationToken,
    bindings: SearchSourceBindings,
) -> ProviderSearchSection {
    // The pinned bsl-analyzer clamps search_code's requested limit to 50.
    // resource-limit: bsl-analyzer.search-limit
    // class: step
    // unit: count
    // scope: request
    // value: 50
    // resource: Число результатов search_code, которое отдаёт закреплённая версия bsl-analyzer за запрос.
    // status: external
    // origin: #1041; закреплённый bsl-analyzer сам ограничивает limit search_code значением 50
    // problem: скрытый предел апстрима должен быть виден, а не выдан за полный ответ
    // on-reach: запрошенный limit урезается до 50, превышение сообщается как предел поставщика
    const BSL_ANALYZER_SEARCH_MAX_LIMIT: usize = 50;
    let effective_limit = requested_limit.min(BSL_ANALYZER_SEARCH_MAX_LIMIT);
    let trimmed = text.trim();
    // The bundled analyzer keeps the no-hits sentence but appends a separate
    // indexing text block. Only a ready footer is evidence of an empty result;
    // pending, failed or unknown output must not become proven absence.
    let empty_lines: Vec<_> = trimmed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let empty_with_ready_footer = matches!(
        empty_lines.as_slice(),
        ["No results found."]
            | [
                "No results found.",
                "Indexing lexical: ready",
                "Indexing semantic: ready" | "Indexing semantic: disabled"
            ]
            | [
                "No results found.",
                "Indexing semantic: ready" | "Indexing semantic: disabled",
                "Indexing lexical: ready"
            ]
    );
    if trimmed.is_empty() || empty_with_ready_footer {
        return empty_section(ProviderId::BslAnalyzer, SearchRanking::Provider);
    }
    // A busy analyzer answers in a whole plain sentence: a later answer is
    // promised, but there is no index wait to name, only spent capacity.
    if matches!(
        empty_lines.as_slice(),
        ["Search index is busy (a long operation is holding it); please try again in a moment."]
            | ["Semantic search is busy (a long operation is holding the index). Lexical search is available in the meantime."]
    ) {
        return ProviderSearchSection::capacity_exhausted(
            ProviderId::BslAnalyzer.identity(),
            "bsl-analyzer search index is busy".to_string(),
        );
    }
    if let Some(detail_code) =
        pending_index_footer(&empty_lines).or_else(|| pending_index_sentence(&empty_lines))
    {
        // No hits while the index is still queued or being rewritten — after a
        // published edit the analyzer serves before its update lands. That is
        // not proven absence and not a provider failure: the next attempt is
        // promised to differ, as with the `not_ready` envelope below.
        return ProviderSearchSection::dependency_pending(
            ProviderId::BslAnalyzer.identity(),
            SearchRanking::Provider,
            SearchOrdering::Provider,
            Vec::new(),
            empty_lines[1..]
                .iter()
                .map(|line| line.to_string())
                .collect(),
            detail_code,
        )
        .expect("dependency-pending bsl-analyzer section is valid");
    }
    if let Ok(envelope) = serde_json::from_str::<Value>(trimmed) {
        if envelope.get("status").and_then(Value::as_str) == Some("not_ready") {
            // The analyzer models this as pending and even ships
            // `retry_after_ms` next to it: the next attempt is promised to
            // differ. That is the retryable dependency the search contract
            // spells `dependencyPending` — a permanent `unavailable` here
            // told waiting consumers to give up on an index that was about
            // to finish.
            let detail = envelope
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or("bsl-analyzer search index is not ready");
            return ProviderSearchSection::dependency_pending(
                ProviderId::BslAnalyzer.identity(),
                SearchRanking::Provider,
                SearchOrdering::Provider,
                Vec::new(),
                vec![detail.to_string()],
                "buildingIndex",
            )
            .expect("dependency-pending bsl-analyzer section is valid");
        }
        if let Some(raw_hits) = envelope.get("hits").and_then(Value::as_array) {
            let mut locations =
                SearchLocationProjector::with_resolver(context, cancellation, bindings.resolver);
            return parse_bsl_analyzer_search_envelope(&envelope, raw_hits, &mut locations);
        }
        return failed_section(
            ProviderId::BslAnalyzer,
            format!("unexpected bsl-analyzer search envelope: {trimmed}"),
        );
    }

    let mut hits = Vec::new();
    let mut diagnostics = Vec::new();
    let mut current: Option<ProviderSearchHit> = None;
    let mut returned_headers = 0;
    let mut discarded_result = false;
    let mut output_budget_truncated = false;
    let mut locations =
        SearchLocationProjector::with_resolver(context, cancellation, bindings.resolver);
    for raw_line in text.lines() {
        let structural = raw_line.trim_start();
        let line = structural.trim_end();
        if line.starts_with('#') {
            returned_headers += 1;
            if let Some(hit) = current.take() {
                hits.push(hit);
            }
            match parse_bsl_analyzer_header(line, &mut locations) {
                Ok(hit) => current = Some(hit),
                Err(error) if error.starts_with(CANCELLED_PREFIX) => {
                    return failed_section(ProviderId::BslAnalyzer, error);
                }
                Err(error) => {
                    discarded_result = true;
                    diagnostics.push(format!(
                        "ignored malformed bsl-analyzer search header: {error}"
                    ));
                }
            }
        } else if let Some(graph_id) = line.strip_prefix("graph_id:") {
            if let Some(hit) = current.as_mut() {
                hit.attributes
                    .insert("graphId".to_string(), json!(graph_id.trim()));
            } else {
                diagnostics.push(format!("orphan bsl-analyzer graph id: {}", graph_id.trim()));
            }
        } else if let Some(snippet_line) = structural.strip_prefix('│') {
            if let Some(hit) = current.as_mut() {
                if !hit.snippet.is_empty() {
                    hit.snippet.push('\n');
                }
                hit.snippet
                    .push_str(snippet_line.strip_prefix(' ').unwrap_or(snippet_line));
            }
        } else if line.starts_with("--") && line.ends_with("--") {
            let diagnostic = line.trim_matches('-').trim();
            if !diagnostic.is_empty() {
                output_budget_truncated |=
                    diagnostic.contains("truncated to fit max_output_tokens");
                diagnostics.push(diagnostic.to_string());
            }
        } else if line.is_empty() {
            if let Some(hit) = current.take() {
                hits.push(hit);
            }
        } else if !is_search_listing_frame(line) {
            diagnostics.push(format!("unparsed bsl-analyzer search output: {line}"));
        }
    }
    if let Some(hit) = current {
        hits.push(hit);
    }
    for (index, hit) in hits.iter_mut().enumerate() {
        hit.rank = Some(index + 1);
    }

    if hits.is_empty() {
        diagnostics.insert(
            0,
            "bsl-analyzer returned non-empty output without any valid search hits".to_string(),
        );
        return ProviderSearchSection::failed(
            ProviderId::BslAnalyzer.identity(),
            diagnostics.join("; "),
        );
    }
    let provider_limit_reached = returned_headers >= effective_limit;
    if discarded_result && (provider_limit_reached || output_budget_truncated) {
        diagnostics.push("bsl-analyzer result limit was also reached".to_string());
    }
    let section = if discarded_result {
        ProviderSearchSection::partial(
            ProviderId::BslAnalyzer.identity(),
            SearchRanking::Provider,
            SearchOrdering::Provider,
            hits,
            diagnostics,
        )
    } else if provider_limit_reached || output_budget_truncated {
        ProviderSearchSection::limit_reached(
            ProviderId::BslAnalyzer.identity(),
            SearchRanking::Provider,
            SearchOrdering::Provider,
            hits,
            diagnostics,
        )
    } else {
        ProviderSearchSection::complete(
            ProviderId::BslAnalyzer.identity(),
            SearchRanking::Provider,
            SearchOrdering::Provider,
            hits,
            diagnostics,
        )
    };
    section.unwrap_or_else(|error| {
        ProviderSearchSection::failed(ProviderId::BslAnalyzer.identity(), error)
    })
}

/// Ответ анализатора, упёршийся в свой бюджет вывода: вместо текста приходит
/// JSON с теми же попаданиями, а лишние отбрасываются (`shown` меньше `total`).
/// Это достигнутый предел поставщика, а не сбой и не потерянное попадание.
fn parse_bsl_analyzer_search_envelope(
    envelope: &Value,
    raw_hits: &[Value],
    locations: &mut SearchLocationProjector<'_>,
) -> ProviderSearchSection {
    let mut diagnostics: Vec<String> = envelope
        .pointer("/freshness/completeness/reasons")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|reason| reason.get("detail").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    let mut hits = Vec::new();
    let mut discarded_result = false;
    for raw in raw_hits {
        match parse_bsl_analyzer_envelope_hit(raw, locations) {
            Ok(hit) => hits.push(hit),
            Err(error) if error.starts_with(CANCELLED_PREFIX) => {
                return failed_section(ProviderId::BslAnalyzer, error);
            }
            Err(error) => {
                discarded_result = true;
                diagnostics.push(format!(
                    "ignored malformed bsl-analyzer search hit: {error}"
                ));
            }
        }
    }
    if hits.is_empty() {
        diagnostics.insert(
            0,
            "bsl-analyzer returned an envelope without any valid search hits".to_string(),
        );
        return ProviderSearchSection::failed(
            ProviderId::BslAnalyzer.identity(),
            diagnostics.join("; "),
        );
    }
    for (index, hit) in hits.iter_mut().enumerate() {
        hit.rank = Some(index + 1);
    }
    let budget_exhausted = envelope.get("budget_exhausted").and_then(Value::as_bool) == Some(true);
    let section = if discarded_result {
        ProviderSearchSection::partial(
            ProviderId::BslAnalyzer.identity(),
            SearchRanking::Provider,
            SearchOrdering::Provider,
            hits,
            diagnostics,
        )
    } else if budget_exhausted {
        ProviderSearchSection::limit_reached(
            ProviderId::BslAnalyzer.identity(),
            SearchRanking::Provider,
            SearchOrdering::Provider,
            hits,
            diagnostics,
        )
    } else {
        ProviderSearchSection::complete(
            ProviderId::BslAnalyzer.identity(),
            SearchRanking::Provider,
            SearchOrdering::Provider,
            hits,
            diagnostics,
        )
    };
    section.unwrap_or_else(|error| {
        ProviderSearchSection::failed(ProviderId::BslAnalyzer.identity(), error)
    })
}

fn parse_bsl_analyzer_envelope_hit(
    raw: &Value,
    locations: &mut SearchLocationProjector<'_>,
) -> Result<ProviderSearchHit, String> {
    let text = |field: &str| raw.get(field).and_then(Value::as_str);
    let path = raw
        .pointer("/location/path")
        .and_then(Value::as_str)
        .or_else(|| text("path"))
        .ok_or_else(|| "path is missing".to_string())?;
    let line = raw
        .get("line_start")
        .and_then(Value::as_u64)
        .ok_or_else(|| "line start is missing".to_string())? as usize;
    let mut attributes = Map::new();
    if let Some(modality) = text("modality") {
        attributes.insert("modality".to_string(), json!(modality));
    }
    if let Some(graph_id) = text("graph_id") {
        attributes.insert("graphId".to_string(), json!(graph_id));
    }
    Ok(ProviderSearchHit {
        rank: None,
        provider_score: None,
        location: locations.project(Path::new(path))?,
        line,
        end_line: raw
            .get("line_end")
            .and_then(Value::as_u64)
            .map(|line| line as usize),
        symbol: text("symbol").map(str::to_string),
        kind: text("kind").map(str::to_string),
        snippet: text("snippet").unwrap_or_default().to_string(),
        attributes,
    })
}

pub fn parse_bsl_analyzer_header(
    line: &str,
    locations: &mut SearchLocationProjector<'_>,
) -> Result<ProviderSearchHit, String> {
    let after_hash = line
        .strip_prefix('#')
        .ok_or_else(|| "rank marker is missing".to_string())?;
    let (rank, after_rank) = after_hash
        .split_once(' ')
        .ok_or_else(|| "rank separator is missing".to_string())?;
    let rank = rank
        .parse::<usize>()
        .map_err(|_| "rank is not a positive integer".to_string())?;
    let after_open = after_rank
        .strip_prefix('[')
        .ok_or_else(|| "modality marker is missing".to_string())?;
    let (modality, after_modality) = after_open
        .split_once("] ")
        .ok_or_else(|| "modality terminator is missing".to_string())?;
    let (location, symbol_and_kind) = after_modality
        .split_once(" :: ")
        .ok_or_else(|| "symbol separator is missing".to_string())?;
    let line_separator = location
        .rfind(':')
        .ok_or_else(|| "line separator is missing".to_string())?;
    let path = location[..line_separator].trim();
    let line_range = &location[line_separator + 1..];
    let (line_start, end_line) = match line_range.split_once('-') {
        Some((start, end)) => (
            start
                .parse::<usize>()
                .map_err(|_| "line start is not a positive integer".to_string())?,
            Some(
                end.parse::<usize>()
                    .map_err(|_| "line end is not a positive integer".to_string())?,
            ),
        ),
        None => (
            line_range
                .parse::<usize>()
                .map_err(|_| "line is not a positive integer".to_string())?,
            None,
        ),
    };
    let symbol_and_kind = symbol_and_kind
        .strip_suffix(')')
        .ok_or_else(|| "symbol kind terminator is missing".to_string())?;
    let (symbol, kind) = symbol_and_kind
        .rsplit_once(" (")
        .ok_or_else(|| "symbol kind is missing".to_string())?;
    let mut attributes = Map::new();
    attributes.insert("modality".to_string(), json!(modality));
    Ok(ProviderSearchHit {
        rank: Some(rank),
        provider_score: None,
        location: locations.project(Path::new(path))?,
        line: line_start,
        end_line,
        symbol: Some(symbol.to_string()),
        kind: Some(kind.to_string()),
        snippet: String::new(),
        attributes,
    })
}

/// Разбор ответа анализатора о графе вызовов.
///
/// Форма снята с живого `bsl-analyzer 0.4.8` (профиль MCP `workspace`,
/// инструмент `graph`) и закреплена фикстурой
/// `tests/fixtures/bsl_analyzer/graph-0.4.8.json`. Замер изменил три решения
/// проекта, и разбор их держит:
///
/// * счёт берётся из `inTotal`/`outTotal` анализатора, а не из длины страницы,
///   поэтому он верен и при урезанной странице;
/// * незавершённый индекс — названное состояние `loading`, а не ошибка и не
///   отсутствие счёта: иначе «не посчитано» не отличить от «вызовов нет»;
/// * происхождение ребра сохраняется: выведенное ребро не выдаётся за
///   разрешённое.
pub fn parse_call_graph_answer(
    value: &Value,
    direction: CallGraphDirection,
) -> Result<CallGraphResult, String> {
    // Индекс ещё строится. Анализатор говорит это явно и при `isError: false`,
    // поэтому состояние переносится, а не превращается в отказ.
    if value.get("status").and_then(Value::as_str) == Some("loading") {
        return Ok(CallGraphResult {
            state: CallGraphState::Indexing,
            total: None,
            edges: Vec::new(),
            revision: None,
            stale: None,
            complete: false,
        });
    }
    let revision = value
        .get("revision")
        .and_then(Value::as_u64)
        .ok_or_else(|| "call graph answer has no revision".to_string())?;
    let stale = value.get("stale").and_then(Value::as_bool);
    let result = value
        .get("result")
        .ok_or_else(|| "call graph answer has no result".to_string())?;
    // Неизвестный узел анализатор называет в теле ответа, а не протоколом.
    if let Some(error) = result.get("error").and_then(Value::as_str) {
        return Err(error.to_string());
    }
    let total = result
        .get(direction.total_field())
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("call graph answer has no {} count", direction.total_field()))?;
    if result.get("total").and_then(Value::as_u64) != Some(total) {
        return Err("call graph direction and neighbour counts disagree".to_string());
    }
    let returned = result
        .get("returned")
        .and_then(Value::as_u64)
        .ok_or_else(|| "call graph answer has no returned count".to_string())?;
    let dropped = result
        .get("dropped_count")
        .and_then(Value::as_u64)
        .ok_or_else(|| "call graph answer has no dropped count".to_string())?;
    if returned.checked_add(dropped) != Some(total) {
        return Err("call graph counts disagree".to_string());
    }
    let connectors_dropped = result
        .get("connectors_dropped")
        .and_then(Value::as_bool)
        .ok_or_else(|| "call graph answer has no connector completeness".to_string())?;
    let root = result
        .get("root")
        .and_then(|root| root.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| "call graph answer has no root id".to_string())?;
    let mut edges = Vec::new();
    let mut self_call = false;
    let provider_edges = result
        .get("edges")
        .and_then(Value::as_array)
        .ok_or_else(|| "call graph answer has no edge array".to_string())?;
    for edge in provider_edges {
        // Направление решает, какой конец ребра называет соседа: у входящего
        // это `from`, у исходящего `to`.
        if edge.get("kind").and_then(Value::as_str) != Some("call") {
            return Err("call graph provider returned a non-call edge".to_string());
        }
        let peer = match direction {
            CallGraphDirection::Callers => edge.get("from"),
            CallGraphDirection::Callees => edge.get("to"),
        }
        .and_then(Value::as_str);
        let peer = match peer {
            Some(peer) => peer,
            None if edge.get("from").is_none() && edge.get("to").is_none() => {
                self_call = true;
                root
            }
            None => return Err("call graph edge names no peer".to_string()),
        };
        let provenance = match edge.get("provenance").and_then(Value::as_str) {
            Some("resolved") => CallEdgeProvenance::Resolved,
            Some("inferred") => CallEdgeProvenance::Inferred,
            // Неизвестное происхождение не приравнивается к разрешённому:
            // словарь закрыт, и незнакомое значение — повод отказать.
            other => {
                return Err(format!(
                    "call graph edge has an unknown provenance: {}",
                    other.unwrap_or("none")
                ))
            }
        };
        edges.push(CallGraphEdge {
            id: peer.to_string(),
            provenance,
        });
    }
    let total = total
        .checked_add(u64::from(self_call))
        .ok_or_else(|| "call graph count overflow".to_string())?;
    let complete = dropped == 0 && !connectors_dropped;
    if complete && u64::try_from(edges.len()).ok() != Some(total) {
        return Err("call graph edge count disagrees with the complete result".to_string());
    }
    Ok(CallGraphResult {
        state: CallGraphState::Ready,
        total: Some(total),
        edges,
        revision: Some(revision),
        stale,
        complete,
    })
}

// Ошибка транспорта остаётся Err. Полученный, но повреждённый ответ
// должен дойти до сервиса как невалидный результат поставщика.
fn overview_outcome(text: &str) -> ProviderReadOutcome {
    let result = serde_json::from_str::<Value>(text)
        .map_err(|_| "invalid graph overview JSON".to_owned())
        .and_then(|value| parse_overview(&value));
    let (data, errors) = match result {
        Ok(graph) => (
            Some(CodeIntelligenceReadData::GraphOverview(graph)),
            Vec::new(),
        ),
        Err(error) => (None, vec![error]),
    };
    ProviderReadOutcome {
        provider: ProviderId::BslAnalyzer.identity(),
        ok: data.is_some(),
        summary: String::new(),
        warnings: Vec::new(),
        errors,
        artifacts: Vec::new(),
        stdout: None,
        stderr: None,
        data,
    }
}

fn parse_overview(value: &Value) -> Result<GraphOverview, String> {
    if value["status"] == "loading" {
        return Ok(GraphOverview::Indexing);
    }
    if value["status"] == "failed"
        || value["status"] == "disabled"
        || matches!(
            value["reason"].as_str(),
            Some("graph_busy" | "graph_unavailable" | "owner_changed")
        )
    {
        return Ok(GraphOverview::Unavailable);
    }
    let freshness = &value["freshness"];
    let revision = freshness["revision"]
        .as_u64()
        .ok_or("missing graph revision")?;
    let stale = freshness["stale"]
        .as_bool()
        .ok_or("missing graph freshness")?;
    if freshness["source"] != "graph"
        || !value["result"]["error"].is_null()
        || !value["result"].is_object()
    {
        return Err("invalid graph overview response".into());
    }
    let result = &value["result"];
    let count = |k: &str| {
        result[k]
            .as_u64()
            .ok_or_else(|| format!("invalid graph count {k}"))
    };
    let facts = GraphOverviewFacts {
        modules: count("modules")?,
        methods: count("methods")?,
        nodes: count("nodes")?,
        edges: count("edges")?,
        client_to_server_edges: count("client_to_server_edges")?,
    };
    if facts.methods > facts.nodes || facts.client_to_server_edges > facts.edges {
        return Err("inconsistent graph counts".into());
    }
    let complete = match freshness["completeness"]["status"].as_str() {
        Some("complete") => true,
        Some("partial" | "incomplete") => false,
        _ => return Err("invalid graph completeness".into()),
    };
    let reload = match value.get("reload").map(Value::as_str) {
        None => None,
        Some(Some("none")) => Some(GraphReload::None),
        Some(Some("running")) => Some(GraphReload::Running),
        Some(Some("failed")) => Some(GraphReload::Failed),
        _ => return Err("invalid graph reload state".into()),
    };
    let incomplete = match result.get("incomplete") {
        None => false,
        Some(value) => value.as_bool().ok_or("invalid graph incomplete flag")?,
    };
    if !stale && (!complete || incomplete) {
        return Ok(GraphOverview::Unavailable);
    }
    Ok(GraphOverview::Ready {
        revision,
        stale,
        reload,
        facts: (!stale).then_some(facts),
    })
}

#[test]
fn overview_requires_proven_counts_and_freshness() {
    for raw in ["{", "{}"] {
        let outcome = overview_outcome(raw);
        assert!(!outcome.ok && outcome.data.is_none() && !outcome.errors.is_empty());
    }
    let answer = json!({"freshness":{"source":"graph","revision":4,"stale":false,"completeness":{"status":"complete"}},"result":{"modules":2,"methods":3,"nodes":4,"edges":0,"client_to_server_edges":0}});
    assert!(matches!(
        parse_overview(&answer),
        Ok(GraphOverview::Ready {
            facts: Some(GraphOverviewFacts {
                methods: 3,
                edges: 0,
                ..
            }),
            ..
        })
    ));
    assert_eq!(
        parse_overview(&json!({"status":"loading"})),
        Ok(GraphOverview::Indexing)
    );
    for invalid in [json!(null), json!(-1), json!("0"), json!(5)] {
        let mut bad = answer.clone();
        bad["result"]["methods"] = invalid;
        assert!(parse_overview(&bad).is_err());
    }
    let mut stale = answer.clone();
    stale["freshness"]["stale"] = json!(true);
    assert!(matches!(
        parse_overview(&stale),
        Ok(GraphOverview::Ready { facts: None, .. })
    ));
    assert!(serde_json::to_value(parse_overview(&stale).unwrap())
        .unwrap()
        .get("reload")
        .is_none());
    for state in ["none", "running", "failed"] {
        stale["reload"] = json!(state);
        let wire = serde_json::to_value(parse_overview(&stale).unwrap()).unwrap();
        assert_eq!(wire["reload"], state);
        assert!(wire.get("methods").is_none());
    }
    for invalid in [json!(null), json!(false), json!("unknown")] {
        stale["reload"] = invalid;
        assert!(parse_overview(&stale).is_err());
    }
    let mut malformed = answer.clone();
    malformed["result"]["incomplete"] = json!("true");
    assert!(parse_overview(&malformed).is_err());
    let mut partial = answer;
    partial["freshness"]["completeness"]["status"] = json!("partial");
    assert_eq!(parse_overview(&partial), Ok(GraphOverview::Unavailable));
    partial["reload"] = json!(null);
    assert!(parse_overview(&partial).is_err());
}
