//! Дополнение для редактора: имена, которые может употребить код в месте
//! ввода.
//!
//! Кандидатов собирает служба дополнения Unica по тексту, который видит
//! соединение, метаданным набора и глобальному контексту платформы. Её
//! составляет продукт за портом [`LspCompletion`]; служба LSP переводит
//! позиции в UTF-16 и строит элементы протокола.

use unica_code_model::completion::{Completion, CompletionMethod};
use unica_lsp_contract::protocol::V5LspFailure;
use unica_work_control::cancellation::CancellationToken;

/// Вопрос о месте ввода в модуле.
#[derive(Debug, Clone, Copy)]
pub struct LspCompletionRequest<'a> {
    /// Сессия, буферы которой видны чтению модулей.
    pub session: &'a str,
    pub source_set: &'a str,
    /// Модуль, тело которого — документ.
    pub module: &'a crate::ModuleDocument,
    /// Текст, который видит соединение.
    pub text: &'a str,
    /// Байт текста, на котором стоит курсор.
    pub offset: usize,
    pub locale: Option<unica_lsp_contract::protocol::V5LspLocale>,
}

/// Кандидаты и полнота списка.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspCompletionAnswer {
    /// `None` — в этом месте дополнения нет (комментарий, строка).
    pub completion: Option<Completion>,
    /// `false`, пока источник не готов (глобальный контекст грузится) или
    /// не ответил (метаданные не прочитались): список неполон, и редактор
    /// переспросит.
    pub complete: bool,
}

/// Hover content and the selected identifier in UTF-8 bytes.
pub struct HoverDocumentation {
    pub markdown: String,
    pub range: std::ops::Range<usize>,
}

/// A platform description rendered from the installed help.
pub struct ResolvedDocumentation {
    pub detail: Option<String>,
    pub documentation: Option<String>,
}

/// A parser-owned, byte-indexed token before LSP position conversion.
pub struct SemanticToken {
    pub range: std::ops::Range<usize>,
    pub kind: unica_lsp_contract::protocol::SemanticTokenType,
    pub declaration: bool,
}

/// Служба дополнения допущенной рабочей области. Реализует продукт.
pub trait LspCompletion: Send + Sync {
    /// Чтения источников прерываются, как только `cancellation` отменён.
    fn complete(
        &self,
        request: LspCompletionRequest<'_>,
        filter_prefix: Option<&str>,
        cancellation: &CancellationToken,
    ) -> Result<LspCompletionAnswer, V5LspFailure>;

    fn hover(
        &self,
        _request: LspCompletionRequest<'_>,
        _cancellation: &CancellationToken,
    ) -> Result<Option<HoverDocumentation>, V5LspFailure> {
        Ok(None)
    }

    fn resolve_platform(
        &self,
        _owner: &str,
        _label: &str,
        _applied_owner: Option<&str>,
        _locale: Option<unica_lsp_contract::protocol::V5LspLocale>,
    ) -> Option<ResolvedDocumentation> {
        None
    }

    fn semantic_tokens(
        &self,
        _request: LspCompletionRequest<'_>,
        _cancellation: &CancellationToken,
    ) -> Result<Vec<SemanticToken>, V5LspFailure> {
        Ok(Vec::new())
    }

    fn signature_help(
        &self,
        _request: LspCompletionRequest<'_>,
        _cancellation: &CancellationToken,
    ) -> Result<Option<unica_lsp_contract::protocol::V5LspSignature>, V5LspFailure> {
        Ok(None)
    }

    /// Описание метода, который называет элемент: из этого модуля или из
    /// общего модуля, который его экспортирует.
    fn describe(
        &self,
        session: &str,
        source_set: &str,
        module: &crate::ModuleDocument,
        method: &CompletionMethod,
        locale: Option<unica_lsp_contract::protocol::V5LspLocale>,
        cancellation: &CancellationToken,
    ) -> Option<ResolvedDocumentation>;
}
