//! Поставщик `v8std` за общим контрактом документации.
//!
//! Движок один на поставщика и фасады: тот же endpoint, тот же JSON-RPC
//! вызов `v8std_search` через `HttpClient`, что и у `unica.standards.*`.
//! Секция несёт смысл источника «стандарт разработки» и авторитетность
//! «сообщество» — это единственная секция реестра, не являющаяся справкой
//! платформы, и именно поэтому она обязана быть помечена (проектная записка,
//! «Поставщики и корпуса»).

use std::sync::Arc;

use serde_json::{json, Value};

use crate::documentation_policy::{network_failure, DocumentationPolicy, NetworkAccess};
use crate::standards_transport::{HttpClient, StandardsAdapter};
use unica_documentation::model::*;

/// Встроенное умолчание endpoint сервера стандартов — то же, что всегда
/// использовали фасады `unica.standards.*`.
pub const BUILTIN_STANDARDS_ENDPOINT: &str = "https://ai.v8std.ru/mcp";

/// Попадание стандарта не имеет версии платформы: стандарт говорит, как
/// принято писать, и не свидетельствует о поведении платформы. Wire-маркер
/// вместо пустой строки честно показывает отсутствие привязки к версии.
pub const UNVERSIONED: &str = "unversioned";

/// Цепочка endpoint: `unica.local.toml`,
/// затем `unica.toml` (оба уже сведены внутри политики), затем переменная
/// окружения `UNICA_STANDARDS_MCP_URL`, затем встроенное умолчание.
pub fn resolve_standards_endpoint(policy: &DocumentationPolicy) -> String {
    resolve_standards_endpoint_with(policy, std::env::var("UNICA_STANDARDS_MCP_URL").ok())
}

/// Чистая половина цепочки: окружение приходит аргументом, чтобы порядок
/// слоёв проверялся без гонок за глобальное состояние процесса.
pub fn resolve_standards_endpoint_with(
    policy: &DocumentationPolicy,
    environment: Option<String>,
) -> String {
    policy
        .endpoint("v8std")
        .or(environment)
        .unwrap_or_else(|| BUILTIN_STANDARDS_ENDPOINT.to_string())
}

pub struct V8StdDocumentationProvider {
    pub endpoint: String,
    pub network: NetworkAccess,
    pub http: Arc<dyn HttpClient + Send + Sync>,
    /// Токен вызова MCP: сетевой поставщик проверяет его перед обращением,
    /// отмена не публикует результатов.
    pub cancellation: unica_work_control::cancellation::CancellationToken,
    /// Срок жизни кеша поиска стандартов в памяти процесса.
    pub search_cache_ttl: std::time::Duration,
    /// Продолжение канонического курсора перепроверяет ранжированный ответ.
    /// Новый первый запрос по тому же тексту по-прежнему пользуется кешем.
    pub revalidate_search: bool,
}

/// Продовый срок жизни кеша поиска стандартов — как у kb-кешей: часы держат
/// цену повторных запросов сессии около нуля, а протухание не переживает
/// процесс. На диск не пишется ничего.
// resource-limit: docs.v8std-search-cache-ttl
// class: retention
// unit: ms
// scope: cache
// value: 21600000
// resource: Срок жизни записи кеша поиска по стандартам v8std в памяти процесса.
// status: unproven
// origin: #416
// problem: повторные запросы сессии не идут в сеть, а протухание не переживает процесс
// on-reach: запись истекает и вычищается, следующий запрос идёт в сеть
pub const V8STD_SEARCH_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

/// Предел числа записей кеша поиска: поток уникальных запросов долгоживущего
/// процесса не раздувает память — при переполнении вытесняется запись с
/// ближайшим сроком, истёкшие вычищаются при каждой записи.
// resource-limit: docs.v8std-search-cache-entries
// class: retention
// unit: count
// scope: cache
// value: 128
// resource: Число записей кеша поиска по стандартам v8std в памяти процесса.
// status: unproven
// origin: #416
// problem: поток уникальных запросов долгоживущего процесса не раздувает память
// on-reach: вытесняется запись с ближайшим сроком
pub(crate) const V8STD_SEARCH_CACHE_CAP: usize = 128;

/// Ключ кеша поиска: endpoint, нормализованный запрос, лимит.
type SearchCacheKey = (String, String, usize);
/// Запись кеша: срок годности и вся проверенная секция поиска. Срок
/// вычисляется при записи из TTL записавшего провайдера — чтение и чистка
/// не зависят от того, чей TTL действовал.
type SearchCacheEntry = (std::time::Instant, DocumentationSection);

/// Кеш успешных ответов `v8std_search`. Политика и отмена проверяются ДО
/// кеша, неуспех не кешируется.
static V8STD_SEARCH_CACHE: std::sync::Mutex<
    std::collections::BTreeMap<SearchCacheKey, SearchCacheEntry>,
> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Нормализация запроса по пробелам: сервер видит один канонический текст,
/// кеш не плодит записи на каждую расстановку пробелов.
pub(crate) fn normalized_query(query: &str) -> String {
    query.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
pub(crate) fn v8std_search_cache_len() -> usize {
    V8STD_SEARCH_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .len()
}

#[cfg(test)]
pub(crate) fn v8std_search_cache_len_for(endpoint: &str) -> usize {
    V8STD_SEARCH_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .keys()
        .filter(|(cached_endpoint, _, _)| cached_endpoint == endpoint)
        .count()
}

const CORPUS: &str = "public-standards";

impl V8StdDocumentationProvider {
    fn section(
        &self,
        language: &str,
        status: DocumentationSectionStatus,
        hits: Vec<DocumentationHit>,
    ) -> DocumentationSection {
        DocumentationSection {
            has_exact_name: None,
            provider: self.id(),
            corpus: CORPUS.to_string(),
            source_kind: SourceKind::DevelopmentStandard,
            authority: Authority::Community,
            language: language.to_string(),
            status,
            warnings: Vec::new(),
            hits,
        }
    }
}

impl DocumentationProvider for V8StdDocumentationProvider {
    fn id(&self) -> DocumentationProviderId {
        DocumentationProviderId::new("v8std")
    }

    fn search_window_limit(&self) -> usize {
        // The upstream cursor can traverse beyond one 50-result response.
        // An older endpoint without a cursor is marked incomplete below.
        usize::MAX
    }

    fn corpora(&self) -> Vec<DocumentationCorpus> {
        vec![DocumentationCorpus {
            id: CORPUS.to_string(),
            source_kind: SourceKind::DevelopmentStandard,
            authority: Authority::Community,
        }]
    }

    fn needs_network(&self) -> bool {
        true
    }

    /// Стандарт целиком по адресу `https://v8std.ru/...` — тем же движком,
    /// что и фасад `unica.standards.explain` (`v8std_get_page`): текст —
    /// `body_markdown`, стандарт без версии платформы несёт `unversioned`.
    fn get(
        &self,
        document_id: &str,
        _language: &str,
        _context: &DocumentationContext,
    ) -> Option<Result<DocumentationDocument, String>> {
        if !document_id.starts_with("https://v8std.ru/") {
            return None;
        }
        if self.network == NetworkAccess::Deny {
            return Some(Err(
                "сетевой выход v8std запрещён политикой unica.toml".to_string()
            ));
        }
        if self.cancellation.is_cancelled() {
            return Some(Err(
                "вызов отменён до обращения к серверу стандартов".to_string()
            ));
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "v8std_get_page",
                "arguments": { "id_or_alias_or_url": document_id },
            }
        });
        let body = match self.http.post_json(&self.endpoint, &payload) {
            Ok(body) => body,
            Err(error) => {
                return Some(Err(network_failure(
                    "v8std",
                    format!("сервер стандартов недоступен: {error}"),
                )));
            }
        };
        let outcome = StandardsAdapter::outcome_from_http_body(
            "get",
            &self.endpoint,
            "v8std_get_page",
            &body,
        );
        if !outcome.ok {
            return Some(Err(outcome.errors.join("; ")));
        }
        let inner = outcome
            .data
            .as_ref()
            .and_then(|data| data.get("content"))
            .and_then(Value::as_array)
            .and_then(|content| content.first())
            .and_then(|entry| entry.get("text"))
            .and_then(Value::as_str)
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        let Some(inner) = inner else {
            return Some(Err("ответ v8std_get_page не разбирается".to_string()));
        };
        if !inner.get("found").and_then(Value::as_bool).unwrap_or(false) {
            return Some(Err(format!("стандарт {document_id:?} не найден")));
        }
        let Some(page) = inner.get("page") else {
            return Some(Err("ответ v8std_get_page не несёт page".to_string()));
        };
        let text = page
            .get("body_markdown")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        // Успешный «документ» без текста не подтверждает ответ:
        // для этого нужен текст открытой страницы.
        if text.trim().is_empty() {
            return Some(Err(format!(
                "страница стандарта {document_id:?} не несёт текста"
            )));
        }
        Some(Ok(DocumentationDocument {
            provider: self.id(),
            corpus: CORPUS.to_string(),
            source_kind: SourceKind::DevelopmentStandard,
            authority: Authority::Community,
            language: "ru".to_string(),
            // Канонический адрес из ответа принимается только как локатор
            // v8std: чужой адрес маршрутизировался бы другому поставщику.
            document_id: page
                .get("url")
                .and_then(Value::as_str)
                .filter(|url| url.starts_with("https://v8std.ru/"))
                .unwrap_or(document_id)
                .to_string(),
            title: page
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(document_id)
                .to_string(),
            signature: None,
            applicable_version: UNVERSIONED.to_string(),
            text,
            // Поставщик статью полями не разбирает.
            article: None,
        }))
    }

    fn search(
        &self,
        request: &DocumentationSearchRequest,
        _context: &DocumentationContext,
    ) -> Vec<DocumentationSection> {
        // Запрет политики — отказ ДО транспорта: пользователь запретил
        // обращение сам, и ответ называет это, а не выдаёт за сбой.
        if self.network == NetworkAccess::Deny {
            return vec![self.section(
                &request.language,
                DocumentationSectionStatus::Unavailable {
                    reason: UnavailableReason::PolicyDenied,
                    detail: "сетевой выход v8std запрещён политикой unica.toml".to_string(),
                },
                Vec::new(),
            )];
        }
        if self.cancellation.is_cancelled() {
            return vec![self.section(
                &request.language,
                DocumentationSectionStatus::Unavailable {
                    reason: UnavailableReason::Timeout,
                    detail: "вызов отменён до обращения к серверу стандартов".to_string(),
                },
                Vec::new(),
            )];
        }
        let query = normalized_query(&request.query);
        let cache_key = (self.endpoint.clone(), query.clone(), request.limit);
        // Запрет поставщика действует и на кеш (INV.APP.DOCUMENTATION-DENIED-CACHE).
        // Отмена также проверена до чтения кеша.
        // A new first-page search reuses the complete process-cached answer.
        // Only a public cursor continuation bypasses it to compare a fresh
        // ranked stream with the fingerprint of the issued answer.
        let cached_section = (!self.revalidate_search)
            .then(|| {
                let cache = V8STD_SEARCH_CACHE
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                cache.get(&cache_key).and_then(|(deadline, section)| {
                    (std::time::Instant::now() < *deadline).then(|| section.clone())
                })
            })
            .flatten();
        if let Some(section) = cached_section {
            return vec![section];
        }
        let mut cursor: Option<String> = None;
        let mut seen_cursors = std::collections::BTreeSet::new();
        let mut seen_urls = std::collections::BTreeSet::new();
        let mut expected_total: Option<u64> = None;
        let mut results = Vec::new();
        let mut fetched_count = 0usize;
        let mut warnings = Vec::new();
        loop {
            if self.cancellation.is_cancelled() {
                return vec![self.section(
                    "ru",
                    DocumentationSectionStatus::Unavailable {
                        reason: UnavailableReason::Timeout,
                        detail: "вызов отменён посреди чтения страниц стандартов".to_string(),
                    },
                    Vec::new(),
                )];
            }
            let remaining = request.limit.saturating_sub(results.len());
            if remaining == 0 {
                warnings.push("достигнут предел запрошенных результатов v8std".to_string());
                break;
            }
            // The upstream cursor is bound to limit, so every page of one
            // traversal must use the same size even when the caller asks for
            // a non-multiple of fifty.
            let page_limit = request.limit.min(50);
            let mut arguments = json!({"query": query, "limit": page_limit});
            if let Some(token) = &cursor {
                arguments["cursor"] = json!(token);
            }
            let payload = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "v8std_search", "arguments": arguments}
            });
            let body = match self.http.post_json(&self.endpoint, &payload) {
                Ok(body) => body,
                Err(error) => {
                    return vec![self.section(
                        "ru",
                        DocumentationSectionStatus::Failed {
                            diagnostic: network_failure(
                                "v8std",
                                format!("сервер стандартов недоступен: {error}"),
                            ),
                        },
                        Vec::new(),
                    )];
                }
            };
            // The same adapter parses the MCP envelope for legacy and
            // canonical calls. A failed later page discards the whole search.
            let outcome = StandardsAdapter::outcome_from_http_body(
                "search",
                &self.endpoint,
                "v8std_search",
                &body,
            );
            if !outcome.ok {
                return vec![self.section(
                    "ru",
                    DocumentationSectionStatus::Failed {
                        diagnostic: outcome.errors.join("; "),
                    },
                    Vec::new(),
                )];
            }
            let inner = outcome
                .data
                .as_ref()
                .and_then(|data| data.get("content"))
                .and_then(Value::as_array)
                .and_then(|content| content.first())
                .and_then(|entry| entry.get("text"))
                .and_then(Value::as_str)
                .and_then(|text| serde_json::from_str::<Value>(text).ok());
            let Some(inner) = inner else {
                return vec![self.section(
                    "ru",
                    DocumentationSectionStatus::Failed {
                        diagnostic: "ответ v8std_search не разбирается".to_string(),
                    },
                    Vec::new(),
                )];
            };
            let Some(page_results) = inner.get("results").and_then(Value::as_array) else {
                return vec![self.section(
                    "ru",
                    DocumentationSectionStatus::Failed {
                        diagnostic: "ответ v8std_search не несёт results".to_string(),
                    },
                    Vec::new(),
                )];
            };
            if page_results.len() > page_limit {
                return vec![self.section(
                    "ru",
                    DocumentationSectionStatus::Failed {
                        diagnostic: "v8std_search превысил запрошенный размер страницы".to_string(),
                    },
                    Vec::new(),
                )];
            }
            for result in page_results {
                if let Some(url) = result.get("url").and_then(Value::as_str) {
                    if !seen_urls.insert(url.to_string()) {
                        return vec![self.section(
                            "ru",
                            DocumentationSectionStatus::Failed {
                                diagnostic: "v8std_search повторил результат на соседней странице"
                                    .to_string(),
                            },
                            Vec::new(),
                        )];
                    }
                }
            }
            fetched_count += page_results.len();
            results.extend(page_results.iter().take(remaining).cloned());
            let next = match inner.get("next_cursor") {
                Some(Value::String(token)) if !token.is_empty() => Some(token.clone()),
                Some(Value::Null) => None,
                None => {
                    if page_results.len() == page_limit {
                        warnings.push(
                            "v8std_search не сообщил продолжение после полного окна; остальная выдача неизвестна".to_string(),
                        );
                    }
                    None
                }
                _ => {
                    return vec![self.section(
                        "ru",
                        DocumentationSectionStatus::Failed {
                            diagnostic: "v8std_search вернул неверный next_cursor".to_string(),
                        },
                        Vec::new(),
                    )]
                }
            };
            if (cursor.is_some() || next.is_some() || expected_total.is_some())
                && inner.get("total").is_none()
            {
                return vec![self.section(
                    "ru",
                    DocumentationSectionStatus::Failed {
                        diagnostic: "v8std_search потерял total при продолжении".to_string(),
                    },
                    Vec::new(),
                )];
            }
            if let Some(raw_total) = inner.get("total") {
                let Some(total) = raw_total.as_u64() else {
                    return vec![self.section(
                        "ru",
                        DocumentationSectionStatus::Failed {
                            diagnostic: "v8std_search вернул неверный total".to_string(),
                        },
                        Vec::new(),
                    )];
                };
                if expected_total.is_some_and(|previous| previous != total) {
                    return vec![self.section(
                        "ru",
                        DocumentationSectionStatus::Failed {
                            diagnostic: "v8std_search изменил total между страницами".to_string(),
                        },
                        Vec::new(),
                    )];
                }
                expected_total = Some(total);
                if total < fetched_count as u64
                    || (next.is_none() && total != fetched_count as u64)
                    || (next.is_some() && total == fetched_count as u64)
                {
                    return vec![self.section(
                        "ru",
                        DocumentationSectionStatus::Failed {
                            diagnostic: "v8std_search вернул противоречивый total".to_string(),
                        },
                        Vec::new(),
                    )];
                }
            }
            if next.is_some() && page_results.is_empty() {
                return vec![self.section(
                    "ru",
                    DocumentationSectionStatus::Failed {
                        diagnostic: "v8std_search зациклил курсор".to_string(),
                    },
                    Vec::new(),
                )];
            }
            if fetched_count > request.limit {
                warnings.push("достигнут предел запрошенных результатов v8std".to_string());
                break;
            }
            match next {
                Some(token) if results.len() < request.limit => {
                    if !seen_cursors.insert(token.clone()) {
                        return vec![self.section(
                            "ru",
                            DocumentationSectionStatus::Failed {
                                diagnostic: "v8std_search зациклил курсор".to_string(),
                            },
                            Vec::new(),
                        )];
                    }
                    cursor = Some(token);
                }
                Some(_) => {
                    warnings.push("достигнут предел запрошенных результатов v8std".to_string());
                    break;
                }
                None => break,
            }
        }
        if self.cancellation.is_cancelled() {
            return vec![self.section(
                "ru",
                DocumentationSectionStatus::Unavailable {
                    reason: UnavailableReason::Timeout,
                    detail: "вызов отменён после чтения страниц стандартов".to_string(),
                },
                Vec::new(),
            )];
        }
        // Локатор попадания — контракт владельца: чужой адрес из сетевого
        // ответа маршрутизировался бы другому поставщику при получении.
        // Такое попадание пропускается и называется предупреждением секции.
        let mut hits: Vec<DocumentationHit> = Vec::new();
        for result in results.iter() {
            let url = result
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !url.starts_with("https://v8std.ru/") {
                warnings.push(format!("попадание с чужим адресом пропущено: {url:?}"));
                continue;
            }
            hits.push(DocumentationHit {
                name_match: None,
                rank: hits.len() as u32 + 1,
                provider_score: result
                    .get("score")
                    .and_then(Value::as_f64)
                    .unwrap_or_default() as f32,
                document_id: url.to_string(),
                title: result
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                signature: None,
                snippet: result
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                // У стандарта нет версии платформы: маркер, а не пустота и не
                // выдуманная версия: поле должно честно называть применимость.
                applicable_version: UNVERSIONED.to_string(),
                // Статья стандарта разработки вида и владельца не имеет.
                kind: None,
                owner: None,
            });
        }
        let status = if hits.is_empty() {
            DocumentationSectionStatus::Empty
        } else {
            DocumentationSectionStatus::Ok
        };
        // Локаль секции — `ru`: вендор стандартов поставляет их по-русски,
        // и ответившая локаль называется, как того требует контракт секций.
        let mut section = self.section("ru", status, hits);
        section.warnings = warnings;
        // Failed or malformed later pages above never publish/cache the first
        // window. A fresh cursor replay also replaces the cached answer: after
        // stale_cursor, a new first-page search must be able to start from the
        // newly observed ranking rather than repeating the stale snapshot.
        let mut cache = V8STD_SEARCH_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = std::time::Instant::now();
        cache.retain(|_, (deadline, _)| now < *deadline);
        while cache.len() >= V8STD_SEARCH_CACHE_CAP && !cache.contains_key(&cache_key) {
            let Some(nearest_deadline) = cache
                .iter()
                .min_by_key(|(_, (deadline, _))| *deadline)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            cache.remove(&nearest_deadline);
        }
        cache.insert(cache_key, (now + self.search_cache_ttl, section.clone()));
        vec![section]
    }
}

#[cfg(test)]
#[path = "standards_documentation_error_tests.rs"]
mod medium_error_redaction_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// Канон ответа живого сервера (зонд 2026-08-09): JSON-RPC конверт, в
    /// `result.content[0].text` — JSON-строка с массивом `results`.
    const LIVE_BODY: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"{\n  \"query\": \"навигационная ссылка\",\n  \"results\": [\n    {\n      \"id\": \"std702\",\n      \"type\": \"standard\",\n      \"title\": \"Реквизит Ссылка #std702\",\n      \"description\": \"Через команду Еще пользователь может добавить реквизиты.\",\n      \"url\": \"https://v8std.ru/std/702/\",\n      \"markdown_url\": \"https://v8std.ru/std/702.md\",\n      \"score\": 3990.97\n    },\n    {\n      \"id\": \"std403\",\n      \"type\": \"standard\",\n      \"title\": \"Второй стандарт\",\n      \"description\": \"Описание второго.\",\n      \"url\": \"https://v8std.ru/std/403/\",\n      \"score\": 100.5\n    }\n  ]\n}"}]}}"#;

    struct FakeHttp {
        body: Result<String, String>,
        calls: AtomicUsize,
        last_payload: std::sync::Mutex<Option<Value>>,
    }

    impl HttpClient for FakeHttp {
        fn post_json(&self, _endpoint: &str, payload: &Value) -> Result<String, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_payload.lock().expect("payload lock") = Some(payload.clone());
            self.body.clone()
        }
    }

    fn provider(
        network: NetworkAccess,
        body: Result<String, String>,
    ) -> (V8StdDocumentationProvider, Arc<FakeHttp>) {
        // Endpoint уникален на тест: кеш поиска — процессный, и общий адрес
        // делил бы записи между независимыми тестами.
        static ENDPOINTS: AtomicUsize = AtomicUsize::new(0);
        let unique = ENDPOINTS.fetch_add(1, Ordering::SeqCst);
        let http = Arc::new(FakeHttp {
            body,
            calls: AtomicUsize::new(0),
            last_payload: std::sync::Mutex::new(None),
        });
        (
            V8StdDocumentationProvider {
                endpoint: format!("http://stand.in/{unique}/mcp"),
                network,
                http: Arc::clone(&http) as Arc<dyn HttpClient + Send + Sync>,
                cancellation: unica_work_control::cancellation::CancellationToken::default(),
                search_cache_ttl: Duration::from_secs(3600),
                revalidate_search: false,
            },
            http,
        )
    }

    fn request() -> DocumentationSearchRequest {
        DocumentationSearchRequest {
            query: "ссылка".to_string(),
            source_kinds: Vec::new(),
            limit: 20,
            language: "ru".to_string(),
        }
    }

    fn context() -> DocumentationContext {
        DocumentationContext {
            platform_version: None,
            installation_root: None,
        }
    }

    #[test]
    fn v8std_provider_maps_results_into_a_development_standard_section() {
        let (provider, _http) = provider(NetworkAccess::Allow, Ok(LIVE_BODY.to_string()));
        let sections = provider.search(&request(), &context());
        assert_eq!(sections.len(), 1, "один корпус — одна секция");
        let section = &sections[0];
        assert_eq!(section.corpus, "public-standards");
        assert_eq!(section.source_kind, SourceKind::DevelopmentStandard);
        assert_eq!(section.authority, Authority::Community);
        assert_eq!(section.language, "ru", "стандарты поставляются по-русски");
        assert!(matches!(section.status, DocumentationSectionStatus::Ok));
        assert_eq!(section.hits.len(), 2);
        let first = &section.hits[0];
        assert_eq!(first.rank, 1);
        assert_eq!(first.document_id, "https://v8std.ru/std/702/");
        assert_eq!(first.title, "Реквизит Ссылка #std702");
        assert_eq!(
            first.snippet,
            "Через команду Еще пользователь может добавить реквизиты."
        );
        assert_eq!(
            first.applicable_version, UNVERSIONED,
            "у стандарта нет версии платформы — маркер, а не пустота"
        );
        assert!(first.signature.is_none());
        assert!(first.provider_score > section.hits[1].provider_score);
    }

    struct SearchPages {
        bodies: std::sync::Mutex<std::collections::VecDeque<String>>,
        arguments: std::sync::Mutex<Vec<Value>>,
        cancel_after_first: Option<unica_work_control::cancellation::CancellationToken>,
    }

    impl HttpClient for SearchPages {
        fn post_json(&self, _: &str, payload: &Value) -> Result<String, String> {
            let mut arguments = self.arguments.lock().unwrap();
            arguments.push(payload["params"]["arguments"].clone());
            if arguments.len() == 1 {
                if let Some(token) = &self.cancel_after_first {
                    token.cancel();
                }
            }
            drop(arguments);
            self.bodies
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| "unexpected extra search page".to_string())
        }
    }

    fn search_page_body(results: &[Value], next_cursor: Option<&str>, total: usize) -> String {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "content": [{
                    "type": "text",
                    "text": json!({
                        "results": results,
                        "total": total,
                        "next_cursor": next_cursor,
                    }).to_string(),
                }],
            },
        })
        .to_string()
    }

    /// rule: INV.APP.DOCUMENTATION-SEARCH-PAGES
    /// rule: INV.APP.DOCUMENTATION-STANDARDS-CACHE
    #[test]
    fn v8std_search_reads_past_fifty_and_replays_the_complete_ranked_stream() {
        let results: Vec<Value> = (1..=51)
            .map(|rank| {
                json!({
                    "url": format!("https://v8std.ru/std/{rank}/"),
                    "title": format!("Standard {rank}"),
                    "description": "matched",
                    "score": 100.0 - rank as f64,
                })
            })
            .collect();
        let first = search_page_body(&results[..50], Some("vs1.next"), 51);
        let last = search_page_body(&results[50..], None, 51);
        let mut changed_results = results.clone();
        changed_results[50]["title"] = json!("Changed standard 51");
        let changed_last = search_page_body(&changed_results[50..], None, 51);
        let http = Arc::new(SearchPages {
            bodies: std::sync::Mutex::new(
                [first.clone(), last, first, changed_last]
                    .into_iter()
                    .collect(),
            ),
            arguments: std::sync::Mutex::new(Vec::new()),
            cancel_after_first: None,
        });
        let mut provider = V8StdDocumentationProvider {
            endpoint: "http://paged-standards/mcp".to_string(),
            network: NetworkAccess::Allow,
            http: Arc::clone(&http) as Arc<dyn HttpClient + Send + Sync>,
            cancellation: unica_work_control::cancellation::CancellationToken::default(),
            search_cache_ttl: Duration::from_secs(3600),
            revalidate_search: false,
        };
        let mut request = request();
        request.limit = usize::MAX;
        for _ in 0..2 {
            let sections = provider.search(&request, &context());
            assert!(matches!(sections[0].status, DocumentationSectionStatus::Ok));
            assert!(sections[0].warnings.is_empty());
            assert_eq!(sections[0].hits.len(), 51);
            assert_eq!(sections[0].hits[50].rank, 51);
            assert_eq!(sections[0].hits[50].document_id, "https://v8std.ru/std/51/");
        }
        assert_eq!(
            http.arguments.lock().unwrap().len(),
            2,
            "first-page retry uses cache"
        );
        provider.revalidate_search = true;
        let refreshed = provider.search(&request, &context());
        assert_eq!(refreshed[0].hits.len(), 51);
        assert_eq!(refreshed[0].hits[50].title, "Changed standard 51");
        provider.revalidate_search = false;
        let restarted = provider.search(&request, &context());
        assert_eq!(restarted[0].hits[50].title, "Changed standard 51");
        let arguments = http.arguments.lock().unwrap();
        assert_eq!(arguments.len(), 4, "canonical traversal must revalidate");
        assert_eq!(arguments[0]["limit"], 50);
        assert!(arguments[0].get("cursor").is_none());
        assert_eq!(arguments[1]["cursor"], "vs1.next");
        assert!(arguments[2].get("cursor").is_none());
        assert_eq!(arguments[3]["cursor"], "vs1.next");
    }

    #[test]
    fn v8std_cursor_keeps_the_upstream_page_size_when_requested_limit_is_sixty() {
        let results: Vec<Value> = (1..=70)
            .map(|rank| json!({"url": format!("https://v8std.ru/std/{rank}/")}))
            .collect();
        let http = Arc::new(SearchPages {
            bodies: std::sync::Mutex::new(
                [
                    search_page_body(&results[..50], Some("vs1.next"), 70),
                    search_page_body(&results[50..], None, 70),
                ]
                .into_iter()
                .collect(),
            ),
            arguments: std::sync::Mutex::new(Vec::new()),
            cancel_after_first: None,
        });
        let provider = V8StdDocumentationProvider {
            endpoint: "http://sixty-standards/mcp".to_string(),
            network: NetworkAccess::Allow,
            http: Arc::clone(&http) as Arc<dyn HttpClient + Send + Sync>,
            cancellation: unica_work_control::cancellation::CancellationToken::default(),
            search_cache_ttl: Duration::from_secs(3600),
            revalidate_search: false,
        };
        let mut request = request();
        request.limit = 60;
        let section = provider.search(&request, &context()).remove(0);
        assert!(matches!(section.status, DocumentationSectionStatus::Ok));
        assert_eq!(section.hits.len(), 60);
        assert!(section
            .warnings
            .iter()
            .any(|warning| warning.contains("предел")));
        let arguments = http.arguments.lock().unwrap();
        assert_eq!(arguments.len(), 2);
        assert_eq!(arguments[0]["limit"], 50);
        assert_eq!(arguments[1]["limit"], 50);
    }

    /// rule: INV.APP.DOCUMENTATION-NETWORK-READ-BOUNDARIES
    #[test]
    fn v8std_later_page_failure_or_cancellation_never_publishes_a_partial_stream() {
        let first_results: Vec<Value> = (1..=50)
            .map(|rank| json!({"url": format!("https://v8std.ru/std/{rank}/")}))
            .collect();
        let first = search_page_body(&first_results, Some("vs1.next"), 51);
        let stale = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": {"code": -32602, "message": "stale search cursor"},
        })
        .to_string();
        let http = Arc::new(SearchPages {
            bodies: std::sync::Mutex::new([first.clone(), stale].into_iter().collect()),
            arguments: std::sync::Mutex::new(Vec::new()),
            cancel_after_first: None,
        });
        let mut provider = V8StdDocumentationProvider {
            endpoint: "http://changed-standards/mcp".to_string(),
            network: NetworkAccess::Allow,
            http: Arc::clone(&http) as Arc<dyn HttpClient + Send + Sync>,
            cancellation: unica_work_control::cancellation::CancellationToken::default(),
            search_cache_ttl: Duration::from_secs(3600),
            revalidate_search: false,
        };
        let mut request = request();
        request.limit = usize::MAX;
        let failed = provider.search(&request, &context()).remove(0);
        assert!(matches!(
            failed.status,
            DocumentationSectionStatus::Failed { .. }
        ));
        assert!(failed.hits.is_empty());
        assert_eq!(http.arguments.lock().unwrap().len(), 2);

        let cancellation = unica_work_control::cancellation::CancellationToken::default();
        let http = Arc::new(SearchPages {
            bodies: std::sync::Mutex::new([first].into_iter().collect()),
            arguments: std::sync::Mutex::new(Vec::new()),
            cancel_after_first: Some(cancellation.clone()),
        });
        provider.endpoint = "http://cancelled-standards/mcp".to_string();
        provider.http = Arc::clone(&http) as Arc<dyn HttpClient + Send + Sync>;
        provider.cancellation = cancellation;
        let cancelled = provider.search(&request, &context()).remove(0);
        assert!(matches!(
            cancelled.status,
            DocumentationSectionStatus::Unavailable {
                reason: UnavailableReason::Timeout,
                ..
            }
        ));
        assert!(cancelled.hits.is_empty());
        assert_eq!(http.arguments.lock().unwrap().len(), 1);

        let cancellation = unica_work_control::cancellation::CancellationToken::default();
        let one_hit = search_page_body(&[json!({"url": "https://v8std.ru/std/1/"})], None, 1);
        let http = Arc::new(SearchPages {
            bodies: std::sync::Mutex::new([one_hit.clone(), one_hit].into_iter().collect()),
            arguments: std::sync::Mutex::new(Vec::new()),
            cancel_after_first: Some(cancellation.clone()),
        });
        provider.endpoint = "http://cancelled-after-final-page/mcp".to_string();
        provider.http = Arc::clone(&http) as Arc<dyn HttpClient + Send + Sync>;
        provider.cancellation = cancellation;
        let cancelled = provider.search(&request, &context()).remove(0);
        assert!(matches!(
            cancelled.status,
            DocumentationSectionStatus::Unavailable { .. }
        ));
        assert!(cancelled.hits.is_empty());
        provider.cancellation = unica_work_control::cancellation::CancellationToken::default();
        let recovered = provider.search(&request, &context()).remove(0);
        assert!(matches!(recovered.status, DocumentationSectionStatus::Ok));
        assert_eq!(recovered.hits.len(), 1);
        assert_eq!(http.arguments.lock().unwrap().len(), 2);
    }

    #[test]
    fn rejected_v8std_page_is_not_cached() {
        let too_many: Vec<Value> = (1..=11)
            .map(|rank| json!({"url": format!("https://v8std.ru/std/{rank}/")}))
            .collect();
        let valid = vec![json!({"url": "https://v8std.ru/std/1/"})];
        let http = Arc::new(SearchPages {
            bodies: std::sync::Mutex::new(
                [
                    search_page_body(&too_many, None, 11),
                    search_page_body(&valid, None, 1),
                ]
                .into_iter()
                .collect(),
            ),
            arguments: std::sync::Mutex::new(Vec::new()),
            cancel_after_first: None,
        });
        let provider = V8StdDocumentationProvider {
            endpoint: "http://recovering-standards/mcp".to_string(),
            network: NetworkAccess::Allow,
            http: Arc::clone(&http) as Arc<dyn HttpClient + Send + Sync>,
            cancellation: unica_work_control::cancellation::CancellationToken::default(),
            search_cache_ttl: Duration::from_secs(3600),
            revalidate_search: false,
        };
        let mut request = request();
        request.limit = 10;
        let rejected = provider.search(&request, &context()).remove(0);
        assert!(matches!(
            rejected.status,
            DocumentationSectionStatus::Failed { .. }
        ));
        let recovered = provider.search(&request, &context()).remove(0);
        assert!(matches!(recovered.status, DocumentationSectionStatus::Ok));
        assert_eq!(recovered.hits.len(), 1);
        assert_eq!(http.arguments.lock().unwrap().len(), 2);

        let http = Arc::new(SearchPages {
            bodies: std::sync::Mutex::new(
                [
                    search_page_body(&[], Some("vs1.invalid"), 1),
                    search_page_body(&valid, None, 1),
                ]
                .into_iter()
                .collect(),
            ),
            arguments: std::sync::Mutex::new(Vec::new()),
            cancel_after_first: None,
        });
        let provider = V8StdDocumentationProvider {
            endpoint: "http://empty-continuation-standards/mcp".to_string(),
            network: NetworkAccess::Allow,
            http: Arc::clone(&http) as Arc<dyn HttpClient + Send + Sync>,
            cancellation: unica_work_control::cancellation::CancellationToken::default(),
            search_cache_ttl: Duration::from_secs(3600),
            revalidate_search: false,
        };
        let rejected = provider.search(&request, &context()).remove(0);
        assert!(matches!(
            rejected.status,
            DocumentationSectionStatus::Failed { .. }
        ));
        let recovered = provider.search(&request, &context()).remove(0);
        assert!(matches!(recovered.status, DocumentationSectionStatus::Ok));
        assert_eq!(recovered.hits.len(), 1);
        assert_eq!(http.arguments.lock().unwrap().len(), 2);
    }

    /// rule: INV.APP.DOCUMENTATION-SEARCH-PAGES
    #[test]
    fn old_v8std_without_cursor_marks_a_full_window_incomplete() {
        let results: Vec<Value> = (1..=50)
            .map(|rank| json!({"url": format!("https://v8std.ru/std/{rank}/")}))
            .collect();
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {"content": [{
                "type": "text",
                "text": json!({"results": results}).to_string(),
            }]},
        })
        .to_string();
        let (provider, http) = provider(NetworkAccess::Allow, Ok(body));
        let mut request = request();
        request.limit = usize::MAX;
        let registry = DocumentationRegistry::new(vec![Arc::new(provider)]).unwrap();
        let projected =
            unica_documentation::projection::search(&registry, &request, &context()).unwrap();
        assert_eq!(http.calls.load(Ordering::SeqCst), 1);
        let section = &projected["sections"][0];
        assert_eq!(section["hits"].as_array().unwrap().len(), 50);
        assert_eq!(section["searchComplete"], false);
        assert_eq!(section["matches"]["relation"], "lowerBound");
        assert!(section["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().unwrap().contains("продолжение")));
    }

    /// rule: INV.APP.DOCUMENTATION-NETWORK-READ-BOUNDARIES
    #[test]
    fn an_already_cancelled_search_refuses_its_warm_cache() {
        let (provider, http) = provider(NetworkAccess::Allow, Ok(LIVE_BODY.to_string()));
        let request = request();
        let context = context();
        let first = provider.search(&request, &context);
        assert!(!first[0].hits.is_empty());
        let warm = provider.search(&request, &context);
        assert_eq!(warm[0].hits[0].document_id, first[0].hits[0].document_id);
        assert_eq!(http.calls.load(Ordering::SeqCst), 1);

        provider.cancellation.cancel();
        let cancelled = provider.search(&request, &context);
        assert!(matches!(
            cancelled[0].status,
            DocumentationSectionStatus::Unavailable {
                reason: UnavailableReason::Timeout,
                ..
            }
        ));
        assert!(cancelled[0].hits.is_empty());
        assert_eq!(http.calls.load(Ordering::SeqCst), 1);
    }

    /// Повторный одинаковый запрос сессии отвечается кешем процесса, без
    /// второго обращения к серверу.
    /// rule: INV.APP.DOCUMENTATION-STANDARDS-CACHE
    #[test]
    fn a_repeated_search_answers_from_the_process_cache() {
        let (provider, http) = provider(NetworkAccess::Allow, Ok(LIVE_BODY.to_string()));
        let first = provider.search(&request(), &context());
        let second = provider.search(&request(), &context());
        assert_eq!(
            http.calls.load(Ordering::SeqCst),
            1,
            "второй одинаковый запрос обязан ответить из кеша"
        );
        assert!(matches!(second[0].status, DocumentationSectionStatus::Ok));
        assert_eq!(first[0].hits.len(), second[0].hits.len());
    }

    /// Протухшая запись кеша перечитывается: TTL — не вечность.
    /// rule: INV.APP.DOCUMENTATION-STANDARDS-CACHE
    #[test]
    fn an_expired_search_cache_entry_is_refetched() {
        let (mut provider, http) = provider(NetworkAccess::Allow, Ok(LIVE_BODY.to_string()));
        provider.search_cache_ttl = Duration::ZERO;
        provider.search(&request(), &context());
        provider.search(&request(), &context());
        assert_eq!(
            http.calls.load(Ordering::SeqCst),
            2,
            "нулевой срок жизни обязан перечитывать сервер"
        );
    }

    /// Запрет политики не читает кеш: `policy-denied` означает «обращение
    /// запрещено», включая уже полученные данные.
    /// rule: INV.APP.DOCUMENTATION-DENIED-CACHE
    #[test]
    fn policy_deny_does_not_answer_from_the_search_cache() {
        let (mut provider, http) = provider(NetworkAccess::Allow, Ok(LIVE_BODY.to_string()));
        let warm = provider.search(&request(), &context());
        assert!(
            !warm[0].hits.is_empty(),
            "the cached response contains results"
        );
        assert_eq!(http.calls.load(Ordering::SeqCst), 1, "кеш прогрет");
        provider.network = NetworkAccess::Deny;
        let denied = provider.search(&request(), &context());
        assert!(
            matches!(
                denied[0].status,
                DocumentationSectionStatus::Unavailable {
                    reason: UnavailableReason::PolicyDenied,
                    ..
                }
            ),
            "запрет не подменяется кешированным успехом: {:?}",
            denied[0].status
        );
        assert!(
            denied[0].hits.is_empty(),
            "denied provider must not expose cached hits"
        );
        assert_eq!(http.calls.load(Ordering::SeqCst), 1, "сеть не тронута");
    }

    /// Кеш ограничен по числу записей и вычищает истёкшие при записи:
    /// у долгоживущего процесса поток уникальных запросов не раздувает
    /// память безгранично.
    /// rule: INV.APP.DOCUMENTATION-STANDARDS-CACHE
    #[test]
    fn the_search_cache_is_bounded_and_purges_expired_entries() {
        let (bounded_provider, _http) = provider(NetworkAccess::Allow, Ok(LIVE_BODY.to_string()));
        let mut unique = request();
        for index in 0..(V8STD_SEARCH_CACHE_CAP + 16) {
            unique.query = format!("уникальный запрос {index}");
            bounded_provider.search(&unique, &context());
        }
        assert!(
            v8std_search_cache_len() <= V8STD_SEARCH_CACHE_CAP,
            "кеш обязан быть ограничен: {} записей при пределе {}",
            v8std_search_cache_len(),
            V8STD_SEARCH_CACHE_CAP
        );

        let (mut expired_provider, _http) =
            provider(NetworkAccess::Allow, Ok(LIVE_BODY.to_string()));
        expired_provider.search_cache_ttl = Duration::ZERO;
        let mut query = request();
        query.query = "истекающий один".to_string();
        expired_provider.search(&query, &context());
        query.query = "истекающий два".to_string();
        expired_provider.search(&query, &context());
        assert_eq!(
            v8std_search_cache_len_for(&expired_provider.endpoint),
            1,
            "истёкшая запись обязана вычищаться при следующей записи"
        );
    }

    /// Запрос нормализуется по пробелам до отправки: сервер видит один
    /// канонический текст, и кеш не плодит записи на каждую расстановку
    /// пробелов.
    /// rule: INV.APP.DOCUMENTATION-STANDARDS-CACHE
    #[test]
    fn the_query_is_normalized_before_the_server_call() {
        let (provider, http) = provider(NetworkAccess::Allow, Ok(LIVE_BODY.to_string()));
        let mut spaced = request();
        spaced.query = "  навигационная \t ссылка  ".to_string();
        provider.search(&spaced, &context());
        let payload = http
            .last_payload
            .lock()
            .expect("payload lock")
            .clone()
            .expect("вызов состоялся");
        assert_eq!(
            payload["params"]["arguments"]["query"],
            json!("навигационная ссылка"),
            "{payload}"
        );
    }

    /// Запрет политики — отказ ДО транспорта: сам смысл `policy-denied` в том,
    /// что пользователь запретил обращение, а не в том, что оно не удалось.
    /// rule: INV.APP.DOCUMENTATION-NETWORK-READ-BOUNDARIES
    #[test]
    fn v8std_denied_by_policy_answers_policy_denied_without_touching_the_network() {
        let (provider, http) = provider(NetworkAccess::Deny, Ok(LIVE_BODY.to_string()));
        let sections = provider.search(&request(), &context());
        assert_eq!(sections.len(), 1);
        match &sections[0].status {
            DocumentationSectionStatus::Unavailable { reason, detail } => {
                assert_eq!(*reason, UnavailableReason::PolicyDenied);
                assert!(
                    detail.contains("unica.toml"),
                    "отказ обязан назвать файл политики, получено {detail}"
                );
            }
            other => panic!("ожидался Unavailable{{PolicyDenied}}, получено {other:?}"),
        }
        assert_eq!(
            http.calls.load(Ordering::SeqCst),
            0,
            "запрещённый поставщик не должен трогать сеть"
        );
    }

    /// Локатор попадания — контракт владельца: `unica.documentation.get`
    /// маршрутизирует по префиксу, и чужой адрес из сетевого ответа создал
    /// бы попадание, которое v8std отдать не может, а другой поставщик —
    /// может, но не то. Ответные адреса проверяются: чужой в поиске
    /// пропускается с предупреждением секции, чужой канонический адрес в
    /// получении не подменяет запрошенный.
    #[test]
    fn foreign_urls_from_the_network_response_do_not_become_locators() {
        let mixed = r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"{\"results\": [{\"title\": \"Свой\", \"description\": \"д\", \"url\": \"https://v8std.ru/std/1/\", \"score\": 2.0}, {\"title\": \"Чужой\", \"description\": \"д\", \"url\": \"https://kb.1ci.com/x/\", \"score\": 1.0}]}"}]}}"#;
        let (searcher, _http) = provider(NetworkAccess::Allow, Ok(mixed.to_string()));
        let sections = searcher.search(&request(), &context());
        let section = &sections[0];
        assert_eq!(
            section.hits.len(),
            1,
            "чужой адрес не становится локатором: {:?}",
            section.hits
        );
        assert_eq!(section.hits[0].document_id, "https://v8std.ru/std/1/");
        assert_eq!(
            section.warnings.len(),
            1,
            "пропуск чужого адреса обязан быть назван предупреждением"
        );
        assert!(
            section.warnings[0].contains("kb.1ci.com"),
            "предупреждение обязано назвать адрес, получено {}",
            section.warnings[0]
        );

        let foreign_canonical = r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"{\"found\": true, \"page\": {\"title\": \"Т\", \"url\": \"https://kb.1ci.com/x/\", \"body_markdown\": \"Текст.\"}}"}]}}"#;
        let (getter, _http) = provider(NetworkAccess::Allow, Ok(foreign_canonical.to_string()));
        let document = getter
            .get("https://v8std.ru/std/702/", "ru", &context())
            .expect("локатор наш")
            .expect("стандарт найден");
        assert_eq!(
            document.document_id, "https://v8std.ru/std/702/",
            "чужой канонический адрес не подменяет запрошенный локатор"
        );
    }

    /// Отмена вызова MCP приоритетна и для сервера стандартов: отменённый
    /// вызов не трогает сеть и отвечает диагностикой, а не результатом.
    /// rule: INV.APP.DOCUMENTATION-NETWORK-READ-BOUNDARIES
    #[test]
    fn v8std_cancellation_stops_before_the_network_for_search_and_get() {
        let (mut cancelled, http) = provider(NetworkAccess::Allow, Ok(LIVE_BODY.to_string()));
        let token = unica_work_control::cancellation::CancellationToken::default();
        token.cancel();
        cancelled.cancellation = token;

        let sections = cancelled.search(&request(), &context());
        assert!(
            matches!(
                sections[0].status,
                DocumentationSectionStatus::Unavailable { .. }
            ),
            "отменённый поиск — диагностичная секция, получено {:?}",
            sections[0].status
        );
        let error = cancelled
            .get("https://v8std.ru/std/702/", "ru", &context())
            .expect("локатор наш")
            .expect_err("отменённое получение — отказ владельца");
        assert!(
            error.contains("отмен"),
            "отказ обязан назвать отмену, получено {error}"
        );
        assert_eq!(
            http.calls.load(Ordering::SeqCst),
            0,
            "отменённый вызов не должен трогать сеть"
        );
    }

    #[test]
    fn v8std_transport_failure_is_failed_not_empty() {
        let (provider, _http) =
            provider(NetworkAccess::Allow, Err("connection refused".to_string()));
        let sections = provider.search(&request(), &context());
        assert_eq!(sections.len(), 1);
        match &sections[0].status {
            DocumentationSectionStatus::Failed { diagnostic } => assert!(
                diagnostic.contains("connection refused")
                    && diagnostic.contains("[providers.v8std]")
                    && diagnostic.contains("network = \"deny\""),
                "диагностика обязана нести причину, получено {diagnostic}"
            ),
            other => panic!("ожидался Failed, получено {other:?}"),
        }
    }

    #[test]
    fn v8std_get_transport_failure_names_the_disable_setting() {
        let (provider, _) = provider(NetworkAccess::Allow, Err("TLS trust failure".to_string()));
        let error = provider
            .get("https://v8std.ru/std/702/", "ru", &context())
            .unwrap()
            .unwrap_err();
        assert!(
            error.contains("TLS trust failure")
                && error.contains("[providers.v8std]")
                && error.contains("network = \"deny\""),
            "{error}"
        );
    }

    #[test]
    fn v8std_empty_results_are_empty_not_failed() {
        let body = r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"{\"results\": []}"}]}}"#;
        let (provider, _http) = provider(NetworkAccess::Allow, Ok(body.to_string()));
        let sections = provider.search(&request(), &context());
        assert!(matches!(
            sections[0].status,
            DocumentationSectionStatus::Empty
        ));
        assert!(sections[0].hits.is_empty());
    }

    /// Канон живого `v8std_get_page` (зонд 2026-08-09): `found` и `page` с
    /// `title`, `url`, `body_markdown`.
    const GET_BODY: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"{\"found\": true, \"page\": {\"id\": \"std702\", \"title\": \"Реквизит Ссылка #std702\", \"url\": \"https://v8std.ru/std/702/\", \"body_markdown\": \"ID: #std702\\n\\n# Реквизит Ссылка\\n\\nПолный текст стандарта.\"}}"}]}}"#;

    /// `get` открывает стандарт целиком через тот же движок
    /// (`v8std_get_page`): текст — `body_markdown`, локатор канонизируется
    /// адресом страницы. Стандарт без версии платформы несёт маркер
    /// `unversioned`, как и попадания поиска.
    #[test]
    fn v8std_get_returns_the_standard_body_by_its_url() {
        let (provider, _http) = provider(NetworkAccess::Allow, Ok(GET_BODY.to_string()));
        let document = provider
            .get("https://v8std.ru/std/702/", "ru", &context())
            .expect("локатор наш")
            .expect("стандарт найден");
        assert_eq!(document.corpus, "public-standards");
        assert_eq!(document.source_kind, SourceKind::DevelopmentStandard);
        assert_eq!(document.authority, Authority::Community);
        assert_eq!(document.language, "ru");
        assert_eq!(document.title, "Реквизит Ссылка #std702");
        assert_eq!(document.applicable_version, UNVERSIONED);
        assert!(
            document.text.contains("Полный текст стандарта."),
            "текст — body_markdown, получено {}",
            document.text
        );

        assert!(
            provider
                .get("https://kb.1ci.com/x/", "ru", &context())
                .is_none(),
            "чужая база — не мой локатор"
        );
    }

    /// rule: INV.APP.DOCUMENTATION-NETWORK-READ-BOUNDARIES
    #[test]
    fn v8std_get_not_found_and_policy_deny_are_owner_failures() {
        let not_found = r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"{\"found\": false, \"candidates\": []}"}]}}"#;
        let (provider_missing, _http) = provider(NetworkAccess::Allow, Ok(not_found.to_string()));
        let error = provider_missing
            .get("https://v8std.ru/std/99999/", "ru", &context())
            .expect("локатор наш")
            .expect_err("ненайденный стандарт — отказ владельца");
        assert!(
            error.contains("не найден"),
            "отказ обязан назвать причину, получено {error}"
        );

        // Страница без body_markdown не подтверждает ответ:
        // нужен текст страницы, одного статуса found недостаточно.
        let empty_page = r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"{\"found\": true, \"page\": {\"title\": \"Пустой\", \"url\": \"https://v8std.ru/std/1/\"}}"}]}}"#;
        let (provider_empty, _http) = provider(NetworkAccess::Allow, Ok(empty_page.to_string()));
        let error = provider_empty
            .get("https://v8std.ru/std/1/", "ru", &context())
            .expect("локатор наш")
            .expect_err("страница без текста — отказ владельца");
        assert!(
            error.contains("текст"),
            "отказ обязан назвать отсутствие текста, получено {error}"
        );

        let (provider_denied, http) = provider(NetworkAccess::Deny, Ok(GET_BODY.to_string()));
        let error = provider_denied
            .get("https://v8std.ru/std/702/", "ru", &context())
            .expect("локатор наш")
            .expect_err("запрет политики — отказ владельца");
        assert!(
            error.contains("unica.toml"),
            "отказ обязан назвать политику, получено {error}"
        );
        assert_eq!(
            http.calls.load(Ordering::SeqCst),
            0,
            "запрещённый поставщик не должен трогать сеть"
        );
    }

    /// Порядок слоёв цепочки endpoint: файл политики (локальный оверлей уже
    /// сведён внутри неё) старше окружения, окружение старше встроенного
    /// умолчания.
    /// rule: INV.APP.DOCUMENTATION-NETWORK-POLICY
    #[test]
    fn resolve_standards_endpoint_prefers_config_then_env_then_builtin() {
        let dir = tempfile::tempdir().expect("каталог");
        std::fs::write(
            dir.path().join("unica.toml"),
            "[providers.v8std]\nendpoint = \"http://from.config/mcp\"\n",
        )
        .expect("файл политики");
        let configured = DocumentationPolicy::load(dir.path(), &["v8std", "configuration-help"])
            .expect("политика");
        let empty = DocumentationPolicy::load(
            tempfile::tempdir().expect("каталог").path(),
            &["v8std", "configuration-help"],
        )
        .expect("умолчания");

        assert_eq!(
            resolve_standards_endpoint_with(&configured, Some("http://from.env/mcp".to_string())),
            "http://from.config/mcp",
            "файл политики старше окружения"
        );
        assert_eq!(
            resolve_standards_endpoint_with(&empty, Some("http://from.env/mcp".to_string())),
            "http://from.env/mcp",
            "окружение старше встроенного умолчания"
        );
        assert_eq!(
            resolve_standards_endpoint_with(&empty, None),
            BUILTIN_STANDARDS_ENDPOINT
        );
    }

    fn provider_on_stand(
        stand: &unica_network::test_support::TlsStand,
        variables: &[(&str, &str)],
    ) -> V8StdDocumentationProvider {
        V8StdDocumentationProvider {
            endpoint: stand.url("mcp"),
            network: NetworkAccess::Allow,
            http: Arc::new(crate::standards_transport::NetworkHttpClient::with_client(
                unica_network::test_support::client_with(variables),
            )),
            cancellation: unica_work_control::cancellation::CancellationToken::default(),
            search_cache_ttl: Duration::from_secs(3600),
            revalidate_search: false,
        }
    }

    /// Корень, которого нет в хранилище ОС: секция называет вероятную
    /// причину — перехват TLS — и что исправить.
    /// rule: INV.PKG.NETWORK-TRUST-AND-PROXY
    #[test]
    fn v8std_over_a_root_the_os_does_not_trust_names_interception() {
        use unica_network::test_support::{TestRoot, TlsStand};
        let root = TestRoot::generate("Unica v8std untrusted root");
        let stand = TlsStand::start(&root, LIVE_BODY, "application/json");

        let sections = provider_on_stand(&stand, &[]).search(&request(), &context());

        match &sections[0].status {
            DocumentationSectionStatus::Failed { diagnostic } => {
                // Совет при перехвате: исключение для узла, корень в
                // хранилище ОС, прокси — и как отключить сам поставщик.
                for expected in [
                    "intercepted",
                    "trust store",
                    "HTTPS_PROXY",
                    "[providers.v8std]",
                    "network = \"deny\"",
                ] {
                    assert!(diagnostic.contains(expected), "{expected}: {diagnostic}");
                }
            }
            other => panic!("ожидался отказ сервера, получено {other:?}"),
        }
        assert!(stand.requests().is_empty());
    }

    /// Сервер стандартов видит, что пишет ему Unica: `unica/<версия> (docs; …)`,
    /// а не умолчание HTTP-библиотеки.
    #[test]
    fn v8std_requests_name_unica_in_the_user_agent() {
        let stand = unica_network::test_support::HttpStand::start(LIVE_BODY, "application/json");
        let provider = V8StdDocumentationProvider {
            endpoint: stand.url("mcp"),
            network: NetworkAccess::Allow,
            http: Arc::new(crate::standards_transport::NetworkHttpClient::with_client(
                unica_network::test_support::client_with(&[]),
            )),
            cancellation: unica_work_control::cancellation::CancellationToken::default(),
            search_cache_ttl: Duration::from_secs(3600),
            revalidate_search: false,
        };

        let sections = provider.search(&request(), &context());

        assert!(
            matches!(sections[0].status, DocumentationSectionStatus::Ok),
            "{:?}",
            sections[0].status
        );
        let agents = stand.header("User-Agent");
        assert!(!agents.is_empty());
        for agent in agents {
            assert_eq!(agent, vec![unica_network::DOCS_USER_AGENT.to_owned()]);
        }
    }

    /// rule: INV.PKG.NETWORK-PROXY-ROUTING
    #[test]
    fn v8std_requests_go_through_https_proxy_and_bypass_it_by_no_proxy() {
        use unica_network::test_support::{ConnectProxy, TestRoot, TlsStand};
        let root = TestRoot::generate("Unica v8std proxy root");

        let stand = TlsStand::start(&root, LIVE_BODY, "application/json");
        let proxy = ConnectProxy::start();
        provider_on_stand(&stand, &[("HTTPS_PROXY", &proxy.url())]).search(&request(), &context());
        assert_eq!(proxy.targets(), vec![stand.authority()]);

        let stand = TlsStand::start(&root, LIVE_BODY, "application/json");
        let proxy = ConnectProxy::start();
        provider_on_stand(
            &stand,
            &[("HTTPS_PROXY", &proxy.url()), ("NO_PROXY", "127.0.0.1")],
        )
        .search(&request(), &context());
        assert!(proxy.targets().is_empty(), "{:?}", proxy.targets());
        assert!(stand.connections() >= 1);
    }
}
