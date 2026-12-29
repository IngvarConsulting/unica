//! Обновление ИБ и запуск клиента — самостоятельные операции.
//! Выбор следующего действия F5 остаётся у Дизайнера. Состав файлов
//! и состояние подключения к ИБ определяет раннер.
pub(super) mod inputs;
pub(super) mod launch;
mod outcome;
pub(super) mod push;
mod runner;

/// Имя базы, которую обслуживает адаптер.
pub(super) const INFOBASE_NAME: &str = "origin";

const PUSH: &str = "push";

#[allow(clippy::result_large_err)]
fn request_workspace(
    request: &super::protocol::InvocationRequest,
    operation: &str,
) -> Result<
    unica_source_contract::workspace::WorkspaceContext,
    unica_execution_contract::invocation::DomainResult,
> {
    crate::infrastructure::workspace::discover_workspace(Some(request.workspace_hint().into()))
        .map_err(|error| {
            unica_execution_contract::invocation::DomainResult::canonical_rejection(
                Some(operation.to_owned()),
                unica_refusal::RefusalCode::ProviderUnavailable,
                format!("workspace discovery failed: {error}"),
            )
        })
}

fn reject_push(
    code: unica_refusal::RefusalCode,
    message: impl Into<String>,
) -> unica_execution_contract::invocation::DomainResult {
    unica_execution_contract::invocation::DomainResult::canonical_rejection(
        Some(PUSH.to_owned()),
        code,
        message,
    )
}
