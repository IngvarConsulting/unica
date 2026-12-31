//! Маршрут LSP в протоколе демона: дверь редактора в тот же демон.
//!
//! Методы, уведомления и исходы — закрытые варианты, как и остальной
//! протокол v5. Тексты документов и адреса передаются как есть; их смысл
//! разбирает служба LSP за портом [`crate::host::LspHost`].

use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

/// Длиннейший адрес документа или рабочей папки.
// resource-limit: lsp.wire-uri-bytes
// class: format
// unit: bytes
// scope: record
// value: 4096
// resource: Длина адреса документа или рабочей папки в протоколе LSP демона.
// status: unproven
// origin: #2173
// problem: неизвестно
// on-reach: кадр отвергается ответом invalid_request
// issue: #2173
const MAX_LSP_URI_BYTES: usize = 4 * 1024;
/// Длина пространства — сегмента адреса `unica://`.
// resource-limit: lsp.wire-space-bytes
// class: format
// unit: bytes
// scope: record
// value: 64
// resource: Длина пространства — сегмента адреса unica:// — в ответе на открытие сессии LSP.
// status: unproven
// origin: #2173
// problem: неизвестно
// on-reach: ответ демона отвергается как нестрогий, initialize получает RequestFailed
// issue: #2173
pub const MAX_LSP_SPACE_BYTES: usize = 64;
/// Рабочих папок у одного соединения.
// resource-limit: lsp.wire-workspace-folders
// class: corpus
// unit: count
// scope: session
// value: 64
// resource: Рабочих папок одной сессии LSP.
// status: unproven
// origin: #2173
// problem: неизвестно
// on-reach: открытие сессии отвергается ответом invalid_request
// issue: #2173
const MAX_LSP_WORKSPACE_FOLDERS: usize = 64;
// resource-limit: lsp.wire-folder-name-bytes
// class: format
// unit: bytes
// scope: record
// value: 1024
// resource: Длина имени рабочей папки в протоколе LSP демона.
// status: unproven
// origin: #2173
// problem: неизвестно
// on-reach: кадр отвергается ответом invalid_request
// issue: #2173
const MAX_LSP_FOLDER_NAME_BYTES: usize = 1024;
// resource-limit: lsp.wire-language-id-bytes
// class: format
// unit: bytes
// scope: record
// value: 64
// resource: Длина идентификатора языка документа в протоколе LSP демона.
// status: unproven
// origin: #2173
// problem: неизвестно
// on-reach: кадр отвергается ответом invalid_request
// issue: #2173
const MAX_LSP_LANGUAGE_ID_BYTES: usize = 64;
/// Сообщение уведомления редактору.
// resource-limit: lsp.wire-log-message-bytes
// class: format
// unit: bytes
// scope: record
// value: 4096
// resource: Длина текста уведомления демона редактору.
// status: unproven
// origin: #2173
// problem: неизвестно
// on-reach: ответ демона отвергается frontend как нестрогий, опрос уведомлений прекращается
// issue: #2173
const MAX_LSP_LOG_MESSAGE_BYTES: usize = 4 * 1024;
/// Подпись элемента дополнения, который редактор возвращает на описание.
// resource-limit: lsp.wire-completion-label-bytes
// class: format
// unit: count
// scope: frame
// value: 4096
// resource: Подпись элемента дополнения, который редактор возвращает в `completionItem/resolve`.
// status: unproven
// origin: #2578
// problem: неизвестно
// on-reach: фронтенд возвращает элемент как пришёл, без описания
// issue: #2578
const MAX_LSP_COMPLETION_TEXT_BYTES: usize = 4 * 1024;

/// Сессия LSP: выдаётся демоном на `lsp_open` и живёт, пока открыто
/// соединение, на котором она открыта.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct V5LspSessionId(String);

impl V5LspSessionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The id names a session and is checked without carrying it into the
    /// error: a refused frame's text reaches logs.
    pub fn validate(&self) -> Result<(), String> {
        let canonical = Uuid::parse_str(&self.0).is_ok_and(|parsed| {
            parsed.get_version() == Some(uuid::Version::Random)
                && parsed.get_variant() == uuid::Variant::RFC4122
                && parsed.hyphenated().to_string() == self.0
        });
        if canonical {
            Ok(())
        } else {
            Err("v5 lsp session is not a canonical UUIDv4".to_string())
        }
    }
}

impl Default for V5LspSessionId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspWorkspaceFolder {
    pub uri: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspPosition {
    pub line: u32,
    pub character: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspRange {
    pub start: V5LspPosition,
    pub end: V5LspPosition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5DocumentSymbol {
    pub name: String,
    pub kind: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub range: V5LspRange,
    pub selection_range: V5LspRange,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Self>,
}

/// Запрос редактора, на который ждут ответа.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum V5LspCall {
    #[serde(rename = "textDocument/hover")]
    Hover {
        uri: String,
        position: V5LspPosition,
    },
    #[serde(rename = "textDocument/definition")]
    Definition {
        uri: String,
        position: V5LspPosition,
    },
    #[serde(rename = "textDocument/references")]
    References {
        uri: String,
        position: V5LspPosition,
        #[serde(default = "include_declaration_by_default")]
        include_declaration: bool,
    },
    /// Находки документа по запросу редактора.
    #[serde(rename = "textDocument/diagnostic")]
    Diagnostic { uri: String },
    #[serde(rename = "textDocument/completion")]
    Completion {
        uri: String,
        position: V5LspPosition,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        locale: Option<V5LspLocale>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter_prefix: Option<String>,
    },
    /// Complete a separate expression in the scope at the start of a module line.
    #[serde(rename = "unica/expressionCompletion")]
    ExpressionCompletion {
        uri: String,
        context_line: u32,
        expression: String,
        position: V5LspPosition,
    },
    /// Describe a symbol in a separate expression in the scope of a module line.
    #[serde(rename = "unica/expressionHover")]
    ExpressionHover {
        uri: String,
        context_line: u32,
        expression: String,
        position: V5LspPosition,
    },
    #[serde(rename = "textDocument/signatureHelp")]
    SignatureHelp {
        uri: String,
        position: V5LspPosition,
    },
    #[serde(rename = "textDocument/documentSymbol")]
    DocumentSymbol { uri: String },
    #[serde(rename = "textDocument/semanticTokens/full")]
    SemanticTokens { uri: String },
    /// Описание элемента, который служба выдала в `Completion`.
    #[serde(rename = "completionItem/resolve")]
    CompletionResolve { item: Box<V5LspCompletionItem> },
    /// Текст документа по адресу `unica://`, который редактор открывает
    /// без файла на диске.
    #[serde(rename = "workspace/textDocumentContent")]
    TextDocumentContent { uri: String },
}

fn include_declaration_by_default() -> bool {
    true
}

impl V5LspCall {
    /// Документ, к состоянию которого относится ответ.
    pub fn document_uri(&self) -> Option<&str> {
        match self {
            Self::Hover { uri, .. }
            | Self::Definition { uri, .. }
            | Self::References { uri, .. }
            | Self::Diagnostic { uri }
            | Self::Completion { uri, .. }
            | Self::ExpressionCompletion { uri, .. }
            | Self::ExpressionHover { uri, .. }
            | Self::SignatureHelp { uri, .. }
            | Self::DocumentSymbol { uri }
            | Self::SemanticTokens { uri }
            | Self::TextDocumentContent { uri } => Some(uri),
            Self::CompletionResolve { item } => item.data.as_ref().map(|data| data.uri.as_str()),
        }
    }

    fn validate(&self) -> Result<(), String> {
        match self {
            // An item without a document is answered as it came.
            Self::CompletionResolve { item } => {
                validate_short_text(
                    &item.label,
                    MAX_LSP_COMPLETION_TEXT_BYTES,
                    "v5 lsp item label",
                )?;
                match &item.data {
                    Some(data) => validate_uri(&data.uri),
                    None => Ok(()),
                }
            }
            _ => validate_uri(self.document_uri().unwrap_or_default()),
        }
    }
}

/// Одна правка `didChange`: без диапазона — весь текст документа.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspContentChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<V5LspRange>,
    pub text: String,
}

/// Уведомление редактора о документах. Порядок уведомлений одной сессии
/// сохраняется: они идут по соединению, открывшему сессию.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum V5LspNotification {
    #[serde(rename = "textDocument/didOpen")]
    DidOpen {
        uri: String,
        language_id: String,
        version: i32,
        text: String,
    },
    #[serde(rename = "textDocument/didChange")]
    DidChange {
        uri: String,
        version: i32,
        changes: Vec<V5LspContentChange>,
    },
    #[serde(rename = "textDocument/didClose")]
    DidClose { uri: String },
    #[serde(rename = "workspace/didChangeWatchedFiles")]
    ProjectDeclarationChanged { uri: String },
}

impl V5LspNotification {
    pub fn document_uri(&self) -> &str {
        match self {
            Self::DidOpen { uri, .. }
            | Self::DidChange { uri, .. }
            | Self::DidClose { uri }
            | Self::ProjectDeclarationChanged { uri } => uri,
        }
    }

    /// Примет ли демон это уведомление. Frontend проверяет его до отправки:
    /// отвергнутый кадр закрыл бы соединение, а с ним и сессию.
    pub fn validate(&self) -> Result<(), String> {
        validate_uri(self.document_uri())?;
        match self {
            Self::DidOpen { language_id, .. } => {
                validate_short_text(language_id, MAX_LSP_LANGUAGE_ID_BYTES, "v5 lsp language id")
            }
            Self::DidChange { .. }
            | Self::DidClose { .. }
            | Self::ProjectDeclarationChanged { .. } => Ok(()),
        }
    }
}

// Тексты документов — исходники пользователя; в журнал они не попадают.
impl fmt::Debug for V5LspNotification {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DidOpen { version, .. } => formatter
                .debug_struct("V5LspDidOpen")
                .field("version", version)
                .finish_non_exhaustive(),
            Self::DidChange {
                version, changes, ..
            } => formatter
                .debug_struct("V5LspDidChange")
                .field("version", version)
                .field("changes", &changes.len())
                .finish_non_exhaustive(),
            Self::DidClose { .. } => formatter.write_str("V5LspDidClose"),
            Self::ProjectDeclarationChanged { .. } => {
                formatter.write_str("V5LspProjectDeclarationChanged")
            }
        }
    }
}

/// Как служба принимает тексты документов.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum V5LspTextSync {
    None,
    Full,
    Incremental,
}

/// Возможности, которые служба готова обслужить сейчас.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspCapabilities {
    pub text_document_sync: V5LspTextSync,
    pub hover: bool,
    /// Возможности, добавленные после первой версии маршрута, отсутствуют в
    /// кадре, пока выключены: кадр прежней формы читается и пишется как был.
    #[serde(default, skip_serializing_if = "is_false")]
    pub definition: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub references: bool,
    /// `textDocument/diagnostic` по запросу редактора.
    #[serde(default, skip_serializing_if = "is_false")]
    pub diagnostics: bool,
    /// `textDocument/completion` и `completionItem/resolve`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub completion: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub signature_help: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub semantic_tokens: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub document_symbol: bool,
    /// `workspace/textDocumentContent` для адресов `unica://`.
    pub text_document_content: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl V5LspCapabilities {
    pub const NONE: Self = Self {
        text_document_sync: V5LspTextSync::None,
        hover: false,
        definition: false,
        references: false,
        diagnostics: false,
        completion: false,
        signature_help: false,
        document_symbol: false,
        semantic_tokens: false,
        text_document_content: false,
    };
}

/// Token indexes are positions in this public LSP legend.
pub const SEMANTIC_TOKEN_TYPES: [&str; 11] = [
    "namespace",
    "type",
    "parameter",
    "variable",
    "property",
    "method",
    "keyword",
    "modifier",
    "comment",
    "string",
    "number",
];
pub const SEMANTIC_TOKEN_MODIFIERS: [&str; 1] = ["declaration"];

/// Index of a token type in SEMANTIC_TOKEN_TYPES.
#[derive(Clone, Copy, Debug)]
#[repr(u32)]
pub enum SemanticTokenType {
    Namespace,
    Type,
    Parameter,
    Variable,
    Property,
    Method,
    Keyword,
    Modifier,
    Comment,
    String,
    Number,
}

/// Чем стала одна рабочая папка соединения: пространством адресов
/// `unica://<space>/...` или отказом. Ровно одно из двух.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspWorkspaceSpace {
    /// Адрес папки ровно в том виде, в каком его прислал редактор.
    pub folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<V5LspFailure>,
}

impl V5LspWorkspaceSpace {
    pub fn opened(folder: impl Into<String>, space: impl Into<String>) -> Self {
        Self {
            folder: folder.into(),
            space: Some(space.into()),
            failure: None,
        }
    }

    pub fn refused(folder: impl Into<String>, failure: V5LspFailure) -> Self {
        Self {
            folder: folder.into(),
            space: None,
            failure: Some(failure),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_uri(&self.folder)?;
        match (&self.space, self.failure) {
            (Some(space), None) => validate_space(space),
            (None, Some(_)) => Ok(()),
            _ => Err("v5 lsp workspace space names exactly one of space and failure".to_string()),
        }
    }
}

/// Ответ службы на открытие сессии.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V5LspOpening {
    pub capabilities: V5LspCapabilities,
    /// По одной записи на рабочую папку, в порядке папок.
    pub workspaces: Vec<V5LspWorkspaceSpace>,
}

/// Почему запрос не получил ответа. Закрытый набор кодов Unica: поставщик
/// анализа сюда не просачивается.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum V5LspFailure {
    /// Метод не входит в объявленные возможности.
    NotSupported,
    /// Сессия не открыта или уже закрыта.
    SessionUnknown,
    /// Запрос с этим номером уже исполняется в сессии.
    DuplicateRequest,
    /// Очередь LSP полна.
    Busy,
    DeadlineExceeded,
    /// Служба не смогла ответить.
    Unavailable,
    /// Рабочая папка не открылась как рабочая область Unica.
    WorkspaceUnavailable,
    /// Адрес не называет модуль, доступный этому соединению.
    DocumentUnknown,
    /// Координаты запроса не указывают на текст.
    InvalidPosition,
    /// Источник ответа не готов, а без него ничего не найдено: это не
    /// значит, что искомого нет.
    Incomplete,
}

/// Место в документе соединения.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspLocation {
    pub uri: String,
    pub range: V5LspRange,
}

/// Что предлагает элемент дополнения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum V5LspCompletionKind {
    Method,
    Function,
    Field,
    Variable,
    Class,
    Module,
    Property,
    Keyword,
    Snippet,
    Struct,
}

/// Замена текста, которую делает выбранный элемент.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspTextEdit {
    pub range: V5LspRange,
    pub new_text: String,
    /// Insertion for clients that support LSP snippets, with the same range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet_text: Option<String>,
}

/// Документ и метод элемента: по ним служба находит описание метода.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspCompletionData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_owner: Option<String>,
    pub uri: String,
    pub method: String,
    /// Общий модуль, который экспортирует метод; иначе метод самого модуля.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub common_module: Option<String>,
}

/// Supported primary languages from the LSP client's initialize locale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum V5LspLocale {
    Ru,
    En,
}

/// Стабильная группа выдачи и объяснение для приглушённого кандидата.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspCompletionRecommendation {
    pub group: u8,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Элемент дополнения.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspCompletionItem {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_text: Option<String>,
    pub kind: V5LspCompletionKind,
    pub sort_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<V5LspCompletionRecommendation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documentation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_edit: Option<V5LspTextEdit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<V5LspCompletionData>,
}

/// Уровень находки, как его различает редактор.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum V5LspSeverity {
    Error,
    Warning,
    Information,
    Hint,
}

/// Причина, по которой в ответе о находках нет части находок. Список
/// закрыт: редактор показывает причину, не разбирая текст отметки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum V5LspIncompleteReason {
    /// Анализатор ещё строит базу рабочей области.
    Warming,
    /// База готова, анализ модуля идёт или ждёт очереди.
    Analysing,
    /// Анализатор ответил отказом или упал.
    AnalyzerUnavailable,
    /// Анализатора нет на машине, или он не запускается.
    AnalyzerAbsent,
    /// Буфер расходится с сохранённым файлом, а анализ видит только файл.
    UnsavedBuffer,
    /// Находок больше, чем несёт один ответ.
    Capped,
}

/// Находка в документе: код и текст Unica, без слов поставщика анализа.
/// Отметка неполного ответа называет свои причины в `reasons`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspDiagnostic {
    pub range: V5LspRange,
    pub severity: V5LspSeverity,
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<V5LspIncompleteReason>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "result",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum V5LspOutcome {
    /// Markdown подсказки; `None` — подсказки нет.
    Hover {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        contents: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<V5LspRange>,
    },
    /// Текст документа.
    Text {
        text: String,
    },
    /// Места в документах соединения, которые редактор может открыть.
    Locations {
        locations: Vec<V5LspLocation>,
    },
    /// Редактор запрашивает список заново, пока источник готовится или отбор зависит от текущего слова.
    CompletionList {
        incomplete: bool,
        items: Vec<V5LspCompletionItem>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unfiltered_item_count: Option<usize>,
    },
    /// Сигнатура вызова у курсора; None означает, что вызов не разрешён.
    SignatureHelp {
        signature: Option<V5LspSignature>,
    },
    DocumentSymbols {
        symbols: Vec<V5DocumentSymbol>,
    },
    /// Full semantic token list in LSP relative encoding.
    SemanticTokens {
        data: Vec<u32>,
    },
    /// Элемент с описанием.
    CompletionItem {
        item: Box<V5LspCompletionItem>,
    },
    /// Все находки документа. Неполный ответ несёт находку-отметку
    /// `unica.diagnostics_incomplete`, которая называет, чего в нём нет.
    Diagnostics {
        items: Vec<V5LspDiagnostic>,
    },
    /// Запрос отменён до ответа; его результат не выдаётся.
    Cancelled {},
    Failed {
        failure: V5LspFailure,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum V5LspMessageLevel {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspSignature {
    pub signatures: Vec<V5LspSignatureInformation>,
    pub active_signature: usize,
    pub active_parameter: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspSignatureInformation {
    pub label: String,
    pub parameters: Vec<V5LspSignatureParameter>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5LspSignatureParameter {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documentation: Option<String>,
}

/// Уведомление демона редактору.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum V5LspServerNotification {
    LogMessage {
        level: V5LspMessageLevel,
        message: String,
    },
    /// Источник находок стал готов или его стоит спросить заново: редактору
    /// предлагают запросить находки открытых документов.
    DiagnosticsRefresh {},
    /// Ход подготовки анализа: начало, стадия или конец. `token` один на
    /// подготовку набора исходников; `title` есть только у начала.
    AnalysisProgress {
        token: String,
        phase: V5LspProgressPhase,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum V5LspProgressPhase {
    Begin,
    Report,
    End,
}

impl V5LspServerNotification {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::LogMessage { message, .. } if message.len() > MAX_LSP_LOG_MESSAGE_BYTES => {
                Err("v5 lsp log message exceeds its limit".to_string())
            }
            Self::AnalysisProgress {
                token,
                title,
                message,
                ..
            } if token.len() > MAX_LSP_FOLDER_NAME_BYTES * 2
                || title.as_ref().map_or(0, String::len) + message.len()
                    > MAX_LSP_LOG_MESSAGE_BYTES =>
            {
                Err("v5 lsp analysis progress exceeds its limit".to_string())
            }
            Self::LogMessage { .. }
            | Self::DiagnosticsRefresh {}
            | Self::AnalysisProgress { .. } => Ok(()),
        }
    }
}

pub fn validate_open(folders: &[V5LspWorkspaceFolder]) -> Result<(), String> {
    if folders.len() > MAX_LSP_WORKSPACE_FOLDERS {
        return Err("v5 lsp session has too many workspace folders".to_string());
    }
    for folder in folders {
        validate_uri(&folder.uri)?;
        if folder.name.len() > MAX_LSP_FOLDER_NAME_BYTES
            || folder.name.chars().any(char::is_control)
        {
            return Err("v5 lsp workspace folder name is not short text".to_string());
        }
    }
    Ok(())
}

pub fn validate_call(call: &V5LspCall) -> Result<(), String> {
    call.validate()
}

pub fn validate_notification(notification: &V5LspNotification) -> Result<(), String> {
    notification.validate()
}

/// Имя пространства передаётся без URI-кодирования. При построении
/// `unica://` редактор кодирует компонент адреса отдельно.
fn validate_space(space: &str) -> Result<(), String> {
    if space.is_empty()
        || space.len() > MAX_LSP_SPACE_BYTES
        || !space.chars().all(|ch| {
            ch.is_ascii_alphanumeric()
                || matches!(ch, '-' | '_' | '.' | ' ')
                || (!ch.is_ascii() && !ch.is_control())
        })
    {
        return Err("v5 lsp workspace space is not an address segment".to_string());
    }
    Ok(())
}

fn validate_uri(uri: &str) -> Result<(), String> {
    validate_short_text(uri, MAX_LSP_URI_BYTES, "v5 lsp document uri")
}

fn validate_short_text(value: &str, limit: usize, field: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > limit || value.chars().any(char::is_control) {
        return Err(format!("{field} must be non-empty short text"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_spaces_accept_dotted_and_cyrillic_folder_names() {
        for name in ["fixture.zodc8u", "тестовая база.1с"] {
            let space = V5LspWorkspaceSpace::opened("file:///workspace", name);
            assert!(space.validate().is_ok(), "{name}");
        }
        for name in ["folder/child", "folder#fragment", "folder\nname"] {
            let space = V5LspWorkspaceSpace::opened("file:///workspace", name);
            assert!(space.validate().is_err(), "{name:?}");
        }
    }

    /// A frame of the first form of the route reads as all later
    /// capabilities off and is written back as it was; a capability on is
    /// written.
    #[test]
    fn later_capabilities_keep_the_first_frame_form() {
        let first = r#"{"textDocumentSync":"incremental","hover":true,"textDocumentContent":true}"#;
        let read: V5LspCapabilities = serde_json::from_str(first).unwrap();
        assert!(!read.definition && !read.references);
        assert_eq!(serde_json::to_string(&read).unwrap(), first);
        let on = V5LspCapabilities {
            definition: true,
            ..read
        };
        assert!(serde_json::to_string(&on)
            .unwrap()
            .contains(r#""definition":true"#));
    }
}
