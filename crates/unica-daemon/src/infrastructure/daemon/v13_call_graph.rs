//! Ветви `Caller` и `Callee` у узла метода.
//!
//! Граф вызовов живёт не в дереве исходников, а в индексе анализатора, поэтому
//! он и не приходит из читателя. Узел метода только называет обе ветви, не
//! спрашивая анализатор: на холодном пространстве к чтению метода добавилось бы
//! построение индекса. Граф читается одним входом — адресом ветви.

use crate::domain::call_graph_identity::{CallGraphIdentity, CallGraphIdentityError};
use serde_json::{json, Map, Value};
use unica_address::address::{AddressSegment, NodeKind, QualifiedAddress};
use unica_code_intelligence::model::CallEdgeProvenance;
use unica_code_intelligence::model::CallGraphDirection;
use unica_code_intelligence::model::CallGraphResult;
use unica_code_intelligence::model::CallGraphState;
use unica_execution_contract::invocation::DomainResult;
use unica_execution_contract::view_error::ViewError;
use unica_refusal::RefusalCode;

pub(super) enum CallGraphFetchError {
    Provider(String),
    Changed,
}

impl From<String> for CallGraphFetchError {
    fn from(error: String) -> Self {
        Self::Provider(error)
    }
}

/// Что служба узнала у анализатора по обоим направлениям.
#[derive(Debug, Clone)]
pub(super) struct CallGraphSummary {
    pub(super) callers: CallGraphResult,
    pub(super) callees: CallGraphResult,
    /// Почему граф недоступен, если он недоступен.
    ///
    /// Состояние `unavailable` без причины прячет её: читатель видит, что
    /// графа нет, и не знает, движок не поставлен или запрос не дошёл. Причина
    /// идёт предупреждением ответа, а не подменяет состояние.
    pub(super) reason: Option<String>,
}

impl CallGraphSummary {
    /// Есть ли в запрошенном направлении сосед, чей адрес даёт раскладка: файл
    /// формы или команды. Остальным соседям она не нужна. Направление
    /// спрашивается именно потому, что страница отвечает за своё: сосед другого
    /// направления не повод строить раскладку и не повод отказать этой странице.
    pub(super) fn names_a_peer_by_layout(&self, direction: CallGraphDirection) -> bool {
        self.result(direction).edges.iter().any(|edge| {
            matches!(
                CallGraphIdentity::parse_analyzer_id(&edge.id),
                Ok(CallGraphIdentity::File { path, .. }) if placed_for_module_file(&path).is_some()
            )
        })
    }

    pub(super) fn result(&self, direction: CallGraphDirection) -> &CallGraphResult {
        match direction {
            CallGraphDirection::Callers => &self.callers,
            CallGraphDirection::Callees => &self.callees,
        }
    }
}

/// A capped analyzer answer is only a sizing probe. Never publish its edges
/// as a complete branch, even when it contains enough for the first page.
pub(super) fn required_full_branch_limit(
    summary: &CallGraphSummary,
    direction: CallGraphDirection,
) -> Result<Option<usize>, String> {
    let result = summary.result(direction);
    if result.state != CallGraphState::Ready || result.complete {
        return Ok(None);
    }
    result
        .total
        .and_then(|total| usize::try_from(total).ok())
        .map(Some)
        .ok_or_else(|| "call graph neighbour count cannot be represented".to_string())
}

pub(super) fn full_branch_matches(
    first: &CallGraphSummary,
    full: &CallGraphSummary,
    direction: CallGraphDirection,
) -> bool {
    let first = first.result(direction);
    let full = full.result(direction);
    first.state == CallGraphState::Ready
        && full.state == CallGraphState::Ready
        && full.complete
        && full.total == first.total
        && full.revision == first.revision
}

#[derive(Debug)]
pub(super) enum CompleteBranchError<E> {
    CountTooLarge(String),
    Fetch(E),
    Changed,
    Incomplete,
}

/// Obtain one complete immutable branch before the caller publishes page one.
/// The initial 50-neighbour answer only sizes the request; a capped answer is
/// never returned to the pager. `fetch` runs only when another provider read is
/// necessary and its exact limit is derived from the provider's own total.
pub(super) fn complete_branch<D, E>(
    initial: (CallGraphSummary, Option<D>),
    direction: CallGraphDirection,
    fetch: impl FnOnce(usize) -> Result<(CallGraphSummary, Option<D>), E>,
) -> Result<(CallGraphSummary, Option<D>), CompleteBranchError<E>> {
    let limit = required_full_branch_limit(&initial.0, direction)
        .map_err(CompleteBranchError::CountTooLarge)?;
    let Some(limit) = limit else {
        return Ok(initial);
    };
    let (full, full_directory) = fetch(limit).map_err(CompleteBranchError::Fetch)?;
    let first_result = initial.0.result(direction);
    let full_result = full.result(direction);
    if full_result.state != CallGraphState::Ready {
        // Reindexing or provider loss is a named state, not a malformed
        // complete answer. Publish that state without any truncated edges or cursor.
        return Ok((full, full_directory.or(initial.1)));
    }
    if first_result.revision != full_result.revision || first_result.total != full_result.total {
        return Err(CompleteBranchError::Changed);
    }
    if !full_branch_matches(&initial.0, &full, direction) {
        return Err(CompleteBranchError::Incomplete);
    }
    Ok((full, full_directory.or(initial.1)))
}

/// Назвать у узла метода ветви `Caller` и `Callee`, не спрашивая анализатор.
///
/// Ветвь объявляется без `count`: счёт и состояние графа знает только ответ
/// самой ветви. Узел лишь сообщает, по какому адресу граф читается, чтобы
/// агенту не приходилось угадывать адрес. Метод HTTP-сервиса и метод модуля
/// роли, которую граф ещё не покрывает, ветвей не получают: их адрес ветви
/// всё равно ответил бы отказом.
pub(super) fn declare_method_branches(data: &mut Map<String, Value>) {
    if data.get("kind").and_then(Value::as_str) != Some(NodeKind::Method.as_str()) {
        return;
    }
    let Some(at) = data.get("at").and_then(Value::as_str).map(str::to_owned) else {
        return;
    };
    if !method_has_call_graph(&at) {
        return;
    }
    let mut branches = data
        .get("branches")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for kind in [NodeKind::Caller, NodeKind::Callee] {
        let branch = format!("{at}.{}", kind.as_str());
        if !branches
            .iter()
            .any(|declared| declared.get("at").and_then(Value::as_str) == Some(&branch))
        {
            branches.push(json!({ "at": branch }));
        }
    }
    data.insert("branches".to_string(), Value::Array(branches));
}

/// Есть ли у узла метода граф вызовов: метод BSL-модуля роли, которую
/// анализатор называет. Модули формы и команды объекта, общей команды, набора
/// записей последовательности и сеанса он называет файлом — такой метод
/// узнаётся по месту модуля в адресе. Ответ не спрашивает анализатор и не
/// строит раскладку: им узел называет ветви, а ветвь отказывает до заказа
/// поставки.
pub(super) fn call_graph_support(at: &QualifiedAddress) -> Result<(), String> {
    match CallGraphIdentity::from_address(at, None) {
        Ok(_) => Ok(()),
        Err(CallGraphIdentityError::PathRequired) => {
            let segments = at.segments();
            let module = segments
                .len()
                .checked_sub(2)
                .and_then(|index| segments.get(index))
                .filter(|segment| segment.kind() == NodeKind::Module);
            match module.and_then(AddressSegment::name) {
                Some("Form" | "Command") if segments.len() > 3 => Ok(()),
                Some("RecordSet")
                    if segments.len() == 3 && segments[0].kind() == NodeKind::Sequence =>
                {
                    Ok(())
                }
                Some("Session") if segments.len() == 2 => Ok(()),
                Some("Command") if segments[0].kind() == NodeKind::CommonCommand => Ok(()),
                _ => Err("call graph answers for a BSL module method only".to_string()),
            }
        }
        Err(CallGraphIdentityError::UnsupportedRole(role)) => Err(format!(
            "call graph does not cover module role `{role}` yet"
        )),
        Err(CallGraphIdentityError::NotAMethod) => {
            Err("call graph answers for a method node only".to_string())
        }
        Err(CallGraphIdentityError::Malformed(detail)) => Err(detail),
    }
}

fn method_has_call_graph(at: &str) -> bool {
    QualifiedAddress::parse(at).is_ok_and(|address| call_graph_support(&address).is_ok())
}

/// Страница одной ветви: элементы показывают наружу.
///
/// Элемент несёт адрес чужого метода и происхождение ребра. Личность, которую
/// в адрес перевести нечем, не выбрасывается и не отдаётся внутренним именем
/// анализатора: она названа в `limits`. Приём уже применён к командам
/// интерфейса, заданным идентификатором исчезнувшего объекта. Туда же попадает
/// адрес, который `openable` не подтвердил; её ошибка отменяет всю страницу.
pub(super) fn branch_collection<E>(
    at: &QualifiedAddress,
    direction: CallGraphDirection,
    summary: &CallGraphSummary,
    address_for_path: impl Fn(&str) -> Option<QualifiedAddress> + Copy,
    mut openable: impl FnMut(&QualifiedAddress) -> Result<bool, E>,
) -> Result<Value, E> {
    let result = summary.result(direction);
    let kind = match direction {
        CallGraphDirection::Callers => NodeKind::Caller,
        CallGraphDirection::Callees => NodeKind::Callee,
    };
    let mut items = Vec::new();
    let mut unaddressable = 0usize;
    for edge in &result.edges {
        let peer = CallGraphIdentity::parse_analyzer_id(&edge.id)
            .and_then(|identity| identity.to_address(at.source_set(), address_for_path));
        match peer {
            Ok(address) if openable(&address)? => items.push(json!({
                "at": address.to_string(),
                "kind": address
                    .segments()
                    .last()
                    .map(AddressSegment::kind)
                    .unwrap_or(NodeKind::Method)
                    .as_str(),
                "provenance": match edge.provenance {
                    CallEdgeProvenance::Resolved => "resolved",
                    CallEdgeProvenance::Inferred => "inferred",
                },
            })),
            Ok(_) | Err(_) => unaddressable += 1,
        }
    }
    let mut node = Map::new();
    node.insert("at".to_string(), json!(at.to_string()));
    node.insert("kind".to_string(), json!(kind.as_str()));
    node.insert("title".to_string(), json!(kind.as_str()));
    let mut props = Map::new();
    props.insert(
        "callGraph".to_string(),
        serde_json::to_value(result.state).unwrap_or(Value::Null),
    );
    if let Some(stale) = result.stale {
        props.insert("stale".to_string(), json!(stale));
    }
    if let Some(revision) = result.revision {
        props.insert("graphRevision".to_string(), json!(revision));
    }
    // Счёт соседей — от анализатора, а не длина страницы: он верен и при
    // урезанной странице и включает соседей без адреса. Печатается только
    // у готового графа, где ноль — доказанное отсутствие вызовов.
    if result.state == CallGraphState::Ready {
        if let Some(total) = result.total {
            props.insert("total".to_string(), json!(total));
        }
    }
    node.insert("props".to_string(), Value::Object(props));
    node.insert("items".to_string(), Value::Array(items));
    if unaddressable > 0 {
        node.insert(
            "limits".to_string(),
            json!([{
                "kind": "unaddressablePeer",
                "count": unaddressable,
                "reason": "the logical address of this method was not resolved or does not open in this source set",
            }]),
        );
    }
    Ok(Value::Object(node))
}

/// A graph that is still indexing or unavailable has no complete collection
/// to paginate. Name its state without a misleading completed page.
pub(super) fn unready_branch_result(
    at: &QualifiedAddress,
    direction: CallGraphDirection,
    summary: &CallGraphSummary,
) -> DomainResult {
    debug_assert_ne!(summary.result(direction).state, CallGraphState::Ready);
    let Ok(mut data) = branch_collection(
        at,
        direction,
        summary,
        |_| None,
        |_| Ok::<_, std::convert::Infallible>(true),
    );
    data.as_object_mut()
        .expect("branch collection is a node")
        .remove("items");
    let mut result = DomainResult::success("call graph branch is not ready");
    result.at = Some(at.to_string());
    result.data = Some(data);
    if let Some(reason) = &summary.reason {
        result.warnings.push(json!({"callGraph": reason}));
    }
    result
}

/// Направление, которое называет адрес, если это адрес ветви графа.
pub(super) fn branch_direction(at: &QualifiedAddress) -> Option<CallGraphDirection> {
    let terminal = at.segments().last()?;
    if terminal.name().is_some() {
        return None;
    }
    match terminal.kind() {
        NodeKind::Caller => Some(CallGraphDirection::Callers),
        NodeKind::Callee => Some(CallGraphDirection::Callees),
        _ => None,
    }
}

/// Адрес метода, которому принадлежит ветвь.
pub(super) fn branch_owner(at: &QualifiedAddress) -> Option<QualifiedAddress> {
    let raw = at.to_string();
    let (owner, _) = raw.rsplit_once('.')?;
    QualifiedAddress::parse(owner).ok()
}

/// Спросить у анализатора оба направления для одного метода.
///
/// Провайдер выбирается по возможности, а не по имени: `CallGraph` объявлен
/// только у анализатора BSL, и если его в поставке нет, состояние называется
/// `unavailable`, а не превращается в нулевой счёт.
pub(super) fn fetch_summary(
    ports: &dyn crate::application::ports::ApplicationPorts,
    workspace: &unica_source_contract::workspace::WorkspaceContext,
    source_set: &str,
    identity: &CallGraphIdentity,
    limit: usize,
    budget: std::time::Duration,
    cancellation: &unica_work_control::cancellation::CancellationToken,
) -> Result<CallGraphSummary, CallGraphFetchError> {
    let mut args = Map::new();
    args.insert("sourceSet".to_string(), json!(source_set));
    let (context, _scope) = ports.resolve_code_search_context(workspace, &args)?;
    let registry = ports.code_intelligence_registry()?;
    let id = identity.to_analyzer_id();
    let mut answers = Vec::with_capacity(2);
    let mut reason = None;
    for direction in [CallGraphDirection::Callers, CallGraphDirection::Callees] {
        let Some(provider) =
            registry.provider_for(unica_code_intelligence::model::ProviderCapability::CallGraph)
        else {
            return Ok(CallGraphSummary {
                callers: unavailable(),
                callees: unavailable(),
                reason: Some("no code intelligence provider implements the call graph".to_string()),
            });
        };
        let outcome = unica_code_intelligence::coordinator::execute_provider_read(
            provider,
            unica_code_intelligence::model::CodeIntelligenceReadRequest::CallGraph {
                id: id.clone(),
                direction,
                limit,
            },
            context.clone(),
            budget,
            cancellation,
        );
        answers.push(match outcome {
            Ok(outcome) => match outcome.data {
                Some(unica_code_intelligence::model::CodeIntelligenceReadData::CallGraph(
                    result,
                )) => {
                    if result.state == CallGraphState::Unavailable && reason.is_none() {
                        reason = outcome.errors.first().cloned();
                    }
                    result
                }
                // Провайдер ответил, но не графом: это дефект провода, и он
                // назван недоступностью, а не нулём.
                _ => {
                    reason = Some(format!(
                        "{} answered without a call graph",
                        outcome.provider.provider
                    ));
                    unavailable()
                }
            },
            Err(error) => {
                if reason.is_none() {
                    reason = Some(error);
                }
                unavailable()
            }
        });
    }
    let callees = answers.pop().expect("два направления");
    let callers = answers.pop().expect("два направления");
    if callers.state == CallGraphState::Ready
        && callees.state == CallGraphState::Ready
        && callers.revision != callees.revision
    {
        return Err(CallGraphFetchError::Changed);
    }
    Ok(CallGraphSummary {
        callers,
        callees,
        reason,
    })
}

/// Файл модуля сеанса от корня набора: своего дескриптора у него нет.
pub(super) const SESSION_MODULE_FILE: &str = "Ext/SessionModule.bsl";

/// Адрес модуля, который виден по самому пути файла: модуль сеанса и набор
/// записей последовательности. Раскладка им не нужна, но путь не доказывает ни
/// самого файла, ни состава конфигурации: их проверяет вызывающий.
pub(super) fn module_addressed_by_path(source_set: &str, path: &str) -> Option<QualifiedAddress> {
    let module = if path == SESSION_MODULE_FILE {
        "Module.Session".to_string()
    } else {
        let name = path
            .strip_prefix("Sequences/")?
            .strip_suffix("/Ext/RecordSetModule.bsl")
            .filter(|name| !name.contains('/'))?;
        format!("Sequence.{name}.Module.RecordSet")
    };
    QualifiedAddress::parse(&format!("{source_set}:{module}")).ok()
}

/// Модуль, который адрес соседа называет, но не доказывает: набор записей,
/// значение константы, модуль сеанса. Анализатор читает файлы и не сверяет их с
/// составом конфигурации, поэтому регистрацию владельца и сам файл проверяет
/// вызывающий. Форму и команду объекта доказывает раскладка.
pub(super) fn module_to_confirm(method: &QualifiedAddress) -> Option<QualifiedAddress> {
    let module = method.segments().len().checked_sub(2)?;
    let segment = &method.segments()[module];
    (segment.kind() == NodeKind::Module
        && matches!(
            segment.name(),
            Some("RecordSet" | "ValueManager" | "Session")
        ))
    .then(|| method.prefix(module + 1))
}

/// Что проверка модуля доказала о его адресе. Прерванная проверка не доказала
/// ничего: она остаётся ошибкой, а не отсутствием объекта.
pub(super) fn module_confirmed<T>(checked: Result<T, ViewError>) -> Result<bool, ViewError> {
    match checked {
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error.code(),
                RefusalCode::Cancelled
                    | RefusalCode::DeadlineExceeded
                    | RefusalCode::StaleCursor
                    | RefusalCode::ConcurrentChange
            ) =>
        {
            Err(error)
        }
        Err(_) => Ok(false),
    }
}

/// Файл модуля, которым анализатор называет форму или команду, по месту их
/// дескриптора в раскладке: форма размещена по `…/Forms/<Имя>.xml`, её модуль
/// лежит в `…/Forms/<Имя>/Ext/Form/Module.bsl`. У общей команды есть свой
/// дескриптор XML, у команды объекта раскладка указывает сразу на каталог, а
/// модуль обеих — `Ext/CommandModule.bsl`. Остальным видам раскладка не нужна:
/// их анализатор называет логически или файлом, известным по адресу.
pub(super) fn module_file_for_placed(kind: &str, placed: &str) -> Option<String> {
    match kind {
        "Form" => placed
            .strip_suffix(".xml")
            .map(|directory| format!("{directory}/Ext/Form/Module.bsl")),
        "CommonCommand" => placed
            .strip_suffix(".xml")
            .map(|directory| format!("{directory}/Ext/CommandModule.bsl")),
        "Command" => Some(format!(
            "{}/Ext/CommandModule.bsl",
            placed.trim_end_matches('/')
        )),
        _ => None,
    }
}

/// Обратный перевод: по пути файла модуля из ответа анализатора — место
/// дескриптора в раскладке и роль модуля, которой заканчивается адрес.
pub(super) fn placed_for_module_file(path: &str) -> Option<(String, &'static str)> {
    if let Some(directory) = path.strip_suffix("/Ext/Form/Module.bsl") {
        return Some((format!("{directory}.xml"), "Form"));
    }
    if let Some(directory) = path.strip_suffix("/Ext/CommandModule.bsl") {
        if directory
            .strip_prefix("CommonCommands/")
            .is_some_and(|name| !name.is_empty() && !name.contains('/'))
        {
            return Some((format!("{directory}.xml"), "Command"));
        }
        return Some((directory.to_string(), "Command"));
    }
    None
}

fn unavailable() -> CallGraphResult {
    CallGraphResult {
        state: CallGraphState::Unavailable,
        total: None,
        edges: Vec::new(),
        revision: None,
        stale: None,
        complete: false,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        branch_collection, branch_direction, branch_owner, complete_branch,
        declare_method_branches, full_branch_matches, module_addressed_by_path, module_confirmed,
        module_file_for_placed, module_to_confirm, placed_for_module_file,
        required_full_branch_limit, unready_branch_result, CallGraphSummary, CompleteBranchError,
    };
    use serde_json::{json, Map, Value};
    use unica_address::address::QualifiedAddress;
    use unica_code_intelligence::model::CallEdgeProvenance;
    use unica_code_intelligence::model::CallGraphDirection;
    use unica_code_intelligence::model::CallGraphEdge;
    use unica_code_intelligence::model::CallGraphResult;
    use unica_code_intelligence::model::CallGraphState;
    use unica_execution_contract::view_error::ViewError;
    use unica_refusal::{RefusalCode, RefusalDetail};

    fn address(raw: &str) -> QualifiedAddress {
        QualifiedAddress::parse(raw).expect("адрес разбирается")
    }

    /// Страница вызывающих, у которой открывается всякий адрес.
    fn callers_page(
        at: &QualifiedAddress,
        summary: &CallGraphSummary,
        address_for_path: impl Fn(&str) -> Option<QualifiedAddress> + Copy,
    ) -> Value {
        branch_collection(
            at,
            CallGraphDirection::Callers,
            summary,
            address_for_path,
            |_| Ok::<_, ViewError>(true),
        )
        .unwrap()
    }

    fn ready(total: u64, edges: Vec<CallGraphEdge>) -> CallGraphResult {
        CallGraphResult {
            state: CallGraphState::Ready,
            total: Some(total),
            edges,
            revision: Some(1),
            stale: Some(false),
            complete: true,
        }
    }

    fn edge(id: &str, provenance: CallEdgeProvenance) -> CallGraphEdge {
        CallGraphEdge {
            id: id.to_string(),
            provenance,
        }
    }

    /// rule: INV.SOURCE.CALL-GRAPH-STATE-IS-NAMED
    #[test]
    fn a_capped_graph_requires_a_complete_same_revision_snapshot_before_paging() {
        let mut first = CallGraphSummary {
            callers: ready(
                73,
                (0..50)
                    .map(|n| {
                        edge(
                            &format!("method/common/Модуль/Метод{n}"),
                            CallEdgeProvenance::Resolved,
                        )
                    })
                    .collect(),
            ),
            callees: ready(0, Vec::new()),
            reason: None,
        };
        first.callers.complete = false;
        assert_eq!(
            required_full_branch_limit(&first, CallGraphDirection::Callers).unwrap(),
            Some(73)
        );

        let mut full = first.clone();
        full.callers.complete = true;
        full.callers.edges.extend((50..73).map(|n| {
            edge(
                &format!("method/common/Модуль/Метод{n}"),
                CallEdgeProvenance::Resolved,
            )
        }));
        assert!(full_branch_matches(
            &first,
            &full,
            CallGraphDirection::Callers
        ));
        assert_eq!(
            required_full_branch_limit(&full, CallGraphDirection::Callers).unwrap(),
            None
        );
        full.callers.revision = Some(2);
        assert!(!full_branch_matches(
            &first,
            &full,
            CallGraphDirection::Callers
        ));
        full.callers.revision = Some(1);
        full.callers.complete = false;
        assert!(!full_branch_matches(
            &first,
            &full,
            CallGraphDirection::Callers
        ));
    }

    /// rule: INV.SOURCE.CALL-GRAPH-STATE-IS-NAMED
    #[test]
    fn capped_graph_refetches_exact_total_before_publishing_a_branch() {
        let mut first = CallGraphSummary {
            callers: ready(
                73,
                (0..50)
                    .map(|n| {
                        edge(
                            &format!("method/common/Модуль/Метод{n}"),
                            CallEdgeProvenance::Resolved,
                        )
                    })
                    .collect(),
            ),
            callees: ready(0, Vec::new()),
            reason: None,
        };
        first.callers.complete = false;
        let mut full = first.clone();
        full.callers.complete = true;
        full.callers.edges.extend((50..73).map(|n| {
            edge(
                &format!("method/common/Модуль/Метод{n}"),
                CallEdgeProvenance::Resolved,
            )
        }));
        let mut requested = Vec::new();
        let (accepted, _): (CallGraphSummary, Option<()>) = complete_branch(
            (first.clone(), None),
            CallGraphDirection::Callers,
            |limit| {
                requested.push(limit);
                Ok::<_, ()>((full.clone(), None))
            },
        )
        .unwrap();
        assert_eq!(requested, [73]);
        let at = address("main:CommonModule.Модуль.Method.Проба.Caller");
        let collection = callers_page(&at, &accepted, |_| None);
        assert_eq!(collection["items"].as_array().unwrap().len(), 73);
        assert_eq!(
            collection["items"][72]["at"],
            "main:CommonModule.Модуль.Method.Метод72"
        );

        let mut changed = full.clone();
        changed.callers.revision = Some(2);
        assert!(matches!(
            complete_branch(
                (first.clone(), None::<()>),
                CallGraphDirection::Callers,
                |_| Ok::<_, ()>((changed, None))
            ),
            Err(CompleteBranchError::Changed)
        ));
        full.callers.complete = false;
        assert!(matches!(
            complete_branch(
                (first.clone(), None::<()>),
                CallGraphDirection::Callers,
                |_| { Ok::<_, ()>((full, None)) }
            ),
            Err(CompleteBranchError::Incomplete)
        ));

        let mut unavailable = first.clone();
        unavailable.callers = CallGraphResult {
            state: CallGraphState::Unavailable,
            total: None,
            edges: Vec::new(),
            revision: None,
            stale: None,
            complete: false,
        };
        let (not_ready, _): (CallGraphSummary, Option<()>) =
            complete_branch((first, None), CallGraphDirection::Callers, |_| {
                Ok::<_, ()>((unavailable, None))
            })
            .unwrap();
        assert_eq!(not_ready.callers.state, CallGraphState::Unavailable);
        assert!(not_ready.callers.edges.is_empty());
        let not_ready_answer = unready_branch_result(&at, CallGraphDirection::Callers, &not_ready);
        assert!(not_ready_answer.ok);
        assert_eq!(
            not_ready_answer.data.as_ref().unwrap()["props"]["callGraph"],
            "unavailable"
        );
        assert!(not_ready_answer
            .data
            .as_ref()
            .unwrap()
            .get("items")
            .is_none());
        assert!(
            not_ready_answer.data.as_ref().unwrap()["props"]
                .get("total")
                .is_none(),
            "a graph that is not ready prints no total"
        );
        assert!(not_ready_answer.page.is_none());
        assert!(not_ready_answer.cursor.is_none());
        assert!(not_ready_answer.rev.is_none());

        let mut indexing = not_ready;
        indexing.callers.state = CallGraphState::Indexing;
        let (still_indexing, _): (CallGraphSummary, Option<()>) = complete_branch(
            (
                CallGraphSummary {
                    callers: CallGraphResult {
                        complete: false,
                        ..ready(73, Vec::new())
                    },
                    callees: ready(0, Vec::new()),
                    reason: None,
                },
                None,
            ),
            CallGraphDirection::Callers,
            |_| Ok::<_, ()>((indexing, None)),
        )
        .unwrap();
        assert_eq!(still_indexing.callers.state, CallGraphState::Indexing);
        assert!(still_indexing.callers.edges.is_empty());
        let indexing_answer =
            unready_branch_result(&at, CallGraphDirection::Callers, &still_indexing);
        assert_eq!(
            indexing_answer.data.as_ref().unwrap()["props"]["callGraph"],
            "indexing"
        );
        assert!(indexing_answer.page.is_none());
    }

    /// Узел метода называет обе ветви графа без счёта и без состояния: их
    /// знает только ответ ветви, а узел к анализатору не обращается.
    /// rule: INV.ANALYSIS.CALL-GRAPH-ON-DEMAND
    #[test]
    fn the_method_node_names_both_branches_without_a_count() {
        let mut data = Map::new();
        data.insert("kind".to_string(), json!("Method"));
        data.insert(
            "at".to_string(),
            json!("main:CommonModule.Общий.Method.Утилита"),
        );
        data.insert(
            "branches".to_string(),
            json!([{"at": "main:CommonModule.Общий.Method.Утилита.Body", "count": 3}]),
        );
        declare_method_branches(&mut data);
        // Повтор не объявляет ветвь дважды.
        declare_method_branches(&mut data);

        assert_eq!(
            data["branches"],
            json!([
                {"at": "main:CommonModule.Общий.Method.Утилита.Body", "count": 3},
                {"at": "main:CommonModule.Общий.Method.Утилита.Caller"},
                {"at": "main:CommonModule.Общий.Method.Утилита.Callee"}
            ])
        );
        assert!(data.get("props").is_none(), "узел не несёт сводку графа");
        // Модуль формы анализатор называет файлом, но граф у метода есть.
        let mut form = Map::new();
        form.insert("kind".to_string(), json!("Method"));
        form.insert(
            "at".to_string(),
            json!("main:Catalog.Валюты.Form.Форма.Module.Form.Method.ПриОткрытии"),
        );
        declare_method_branches(&mut form);
        assert_eq!(form["branches"].as_array().unwrap().len(), 2);
        for supported in [
            "main:InformationRegister.Курсы.Module.RecordSet.Method.ПередЗаписью",
            "main:Constant.Курс.Module.ValueManager.Method.ПередЗаписью",
            "main:Sequence.Партии.Module.RecordSet.Method.ПередЗаписью",
            "main:Module.Session.Method.УстановкаПараметровСеанса",
        ] {
            let mut node = Map::new();
            node.insert("kind".to_string(), json!("Method"));
            node.insert("at".to_string(), json!(supported));
            declare_method_branches(&mut node);
            assert_eq!(
                node.get("branches"),
                Some(&json!([
                    {"at": format!("{supported}.Caller")},
                    {"at": format!("{supported}.Callee")}
                ])),
                "{supported}"
            );
        }
        // Модуль общей формы, приложения и перерасчёта граф пока не покрывает.
        for unsupported in [
            "main:CommonForm.Форма.Module.Form.Method.ПриОткрытии",
            "main:Module.ManagedApplication.Method.ПриНачалеРаботыСистемы",
            "main:CalculationRegister.Начисления.Recalculation.База.Module.RecordSet.Method.ПередЗаписью",
        ] {
            let mut node = Map::new();
            node.insert("kind".to_string(), json!("Method"));
            node.insert("at".to_string(), json!(unsupported));
            declare_method_branches(&mut node);
            assert!(node.get("branches").is_none(), "{unsupported}");
        }
        // Команда объекта, как и форма, названа файлом, и граф у неё есть.
        let mut command = Map::new();
        command.insert("kind".to_string(), json!("Method"));
        command.insert(
            "at".to_string(),
            json!("main:Catalog.Валюты.Command.Обновить.Module.Command.Method.Обработка"),
        );
        declare_method_branches(&mut command);
        assert_eq!(command["branches"].as_array().unwrap().len(), 2);
        // Метод HTTP-сервиса — не метод BSL: ветвей графа у него нет.
        let mut http = Map::new();
        http.insert("kind".to_string(), json!("Method"));
        http.insert(
            "at".to_string(),
            json!("main:HTTPService.ПроверкаСвязи.URLTemplate.ПринятьДанные.Method.POST"),
        );
        declare_method_branches(&mut http);
        assert!(http.get("branches").is_none());
        for branch in data["branches"].as_array().unwrap().iter().skip(1) {
            let at = address(branch["at"].as_str().unwrap());
            assert!(
                branch_direction(&at).is_some(),
                "объявлен адрес ветви графа"
            );
        }
    }

    /// Элемент ветви показывает наружу и несёт происхождение ребра.
    ///
    /// Личность, названную файлом, без резолвера в адрес перевести нечем; она
    /// не выбрасывается и не отдаётся внутренним именем анализатора, а названа
    /// в `limits`.
    /// rule: INV.SOURCE.CALL-GRAPH-STATE-IS-NAMED
    #[test]
    fn the_branch_points_outward_and_names_what_it_could_not_address() {
        let at = address("main:CommonModule.Общий.Method.Утилита.Caller");
        let owner = branch_owner(&at).expect("владелец ветви");
        assert_eq!(owner.to_string(), "main:CommonModule.Общий.Method.Утилита");
        assert_eq!(
            branch_direction(&at),
            Some(CallGraphDirection::Callers),
            "адрес ветви называет направление"
        );

        let summary = CallGraphSummary {
            reason: None,
            callers: ready(
                3,
                vec![
                    edge(
                        "method/object/Catalog/Валюты/ПриЗаписи",
                        CallEdgeProvenance::Resolved,
                    ),
                    edge(
                        "method/manager/Catalog/Валюты/Одноимённый",
                        CallEdgeProvenance::Inferred,
                    ),
                    edge(
                        "method/file/Catalogs/Валюты/Forms/Форма/Ext/Form/Module.bsl::ПриОткрытии",
                        CallEdgeProvenance::Resolved,
                    ),
                ],
            ),
            callees: ready(0, Vec::new()),
        };
        let page = callers_page(&at, &summary, |_| None);

        assert_eq!(page["kind"], "Caller");
        assert_eq!(page["props"]["callGraph"], "ready");
        assert_eq!(page["props"]["graphRevision"], 1);
        // Счёт — от анализатора: в нём и сосед без адреса.
        assert_eq!(page["props"]["total"], 3);
        assert_eq!(
            page["items"],
            json!([
                {
                    "at": "main:Catalog.Валюты.Module.Object.Method.ПриЗаписи",
                    "kind": "Method",
                    "provenance": "resolved"
                },
                {
                    "at": "main:Catalog.Валюты.Module.Manager.Method.Одноимённый",
                    "kind": "Method",
                    "provenance": "inferred"
                }
            ])
        );
        assert_eq!(page["limits"][0]["kind"], "unaddressablePeer");
        assert_eq!(page["limits"][0]["count"], 1);
        assert!(page["limits"][0]["reason"]
            .as_str()
            .is_some_and(|reason| !reason.trim().is_empty()));

        // С резолвером тот же элемент получает адрес, и `limits` исчезает.
        let resolved = callers_page(&at, &summary, |path| {
            assert_eq!(path, "Catalogs/Валюты/Forms/Форма/Ext/Form/Module.bsl");
            QualifiedAddress::parse("main:Catalog.Валюты.Form.Форма.Module.Form").ok()
        });
        assert_eq!(resolved["items"].as_array().expect("страница").len(), 3);
        assert!(resolved.get("limits").is_none());
        assert_eq!(
            resolved["items"][2]["at"],
            "main:Catalog.Валюты.Form.Форма.Module.Form.Method.ПриОткрытии"
        );
    }

    /// rule: INV.ANALYSIS.CALL-GRAPH-ON-DEMAND
    #[test]
    fn common_command_method_has_both_branches_and_a_descriptor_backed_path() {
        let method = "main:CommonCommand.RecalcStock.Module.Command.Method.RecalcAtServer";
        let mut node = json!({"kind":"Method", "at":method});
        declare_method_branches(node.as_object_mut().unwrap());
        assert_eq!(
            node["branches"],
            json!([{"at":format!("{method}.Caller")}, {"at":format!("{method}.Callee")}])
        );
        let descriptor = "CommonCommands/RecalcStock.xml";
        let file = "CommonCommands/RecalcStock/Ext/CommandModule.bsl";
        assert_eq!(
            module_file_for_placed("CommonCommand", descriptor).as_deref(),
            Some(file)
        );
        assert_eq!(
            placed_for_module_file(file),
            Some((descriptor.to_string(), "Command"))
        );
    }

    /// Перевод адреса формы и команды в файл модуля и обратно замкнут: то, что
    /// раскладка размещает дескриптором, анализатор называет файлом модуля.
    #[test]
    fn form_and_command_modules_translate_between_placement_and_analyzer_file() {
        assert_eq!(
            module_file_for_placed("Form", "Catalogs/Валюты/Forms/Форма.xml").as_deref(),
            Some("Catalogs/Валюты/Forms/Форма/Ext/Form/Module.bsl")
        );
        assert_eq!(
            module_file_for_placed("Command", "Catalogs/Валюты/Commands/Обновить").as_deref(),
            Some("Catalogs/Валюты/Commands/Обновить/Ext/CommandModule.bsl")
        );
        assert_eq!(
            module_file_for_placed("Catalog", "Catalogs/Валюты.xml"),
            None
        );
        assert_eq!(
            placed_for_module_file("Catalogs/Валюты/Forms/Форма/Ext/Form/Module.bsl"),
            Some(("Catalogs/Валюты/Forms/Форма.xml".to_string(), "Form"))
        );
        assert_eq!(
            placed_for_module_file("Catalogs/Валюты/Commands/Обновить/Ext/CommandModule.bsl"),
            Some(("Catalogs/Валюты/Commands/Обновить".to_string(), "Command"))
        );
        assert_eq!(
            placed_for_module_file("Catalogs/Валюты/Ext/ObjectModule.bsl"),
            None
        );
    }

    /// Модуль сеанса и набор записей последовательности узнаются по пути и
    /// раскладки не просят.
    #[test]
    fn session_and_sequence_modules_are_addressed_by_their_path() {
        for (path, module) in [
            ("Ext/SessionModule.bsl", "main:Module.Session"),
            (
                "Sequences/Партии/Ext/RecordSetModule.bsl",
                "main:Sequence.Партии.Module.RecordSet",
            ),
        ] {
            assert_eq!(
                module_addressed_by_path("main", path),
                Some(address(module)),
                "{path}"
            );
            assert_eq!(placed_for_module_file(path), None, "{path}");
        }
        for foreign in [
            "InformationRegisters/Курсы/Ext/RecordSetModule.bsl",
            "ext/Sequences/Партии/Ext/RecordSetModule.bsl",
            "Sequences/Ext/RecordSetModule.bsl",
            "Sequences//Ext/RecordSetModule.bsl",
            "Catalogs/Валюты/Forms/Форма/Ext/Form/Module.bsl",
        ] {
            assert_eq!(module_addressed_by_path("main", foreign), None, "{foreign}");
        }
    }

    /// Проверки просят только модули, которых адрес не доказывает.
    #[test]
    fn only_a_module_the_address_does_not_prove_asks_for_confirmation() {
        for (method, module) in [
            (
                "main:InformationRegister.Курсы.Module.RecordSet.Method.ПриЗаписи",
                Some("main:InformationRegister.Курсы.Module.RecordSet"),
            ),
            (
                "main:Constant.Курс.Module.ValueManager.Method.ПриЗаписи",
                Some("main:Constant.Курс.Module.ValueManager"),
            ),
            (
                "main:Sequence.Партии.Module.RecordSet.Method.ПриЗаписи",
                Some("main:Sequence.Партии.Module.RecordSet"),
            ),
            (
                "main:Module.Session.Method.УстановкаПараметровСеанса",
                Some("main:Module.Session"),
            ),
            ("main:CommonModule.Общий.Method.Утилита", None),
            ("main:Catalog.Валюты.Module.Object.Method.ПриЗаписи", None),
            (
                "main:Catalog.Валюты.Form.Форма.Module.Form.Method.ПриОткрытии",
                None,
            ),
        ] {
            assert_eq!(
                module_to_confirm(&address(method)),
                module.map(address),
                "{method}"
            );
        }
    }

    /// Адрес, который не открывается, уходит в `limits`, а прерванная проверка
    /// страницу не выдаёт: иначе она выглядела бы как отсутствие объекта.
    /// rule: INV.SOURCE.CALL-GRAPH-STATE-IS-NAMED
    #[test]
    fn an_interrupted_check_refuses_the_branch_instead_of_hiding_the_peer() {
        let at = address("main:CommonModule.Общий.Method.Утилита.Caller");
        let summary = CallGraphSummary {
            reason: None,
            callers: ready(
                1,
                vec![edge(
                    "method/recordset/InformationRegister/Курсы/ПриЗаписи",
                    CallEdgeProvenance::Resolved,
                )],
            ),
            callees: ready(0, Vec::new()),
        };
        let page = |error: ViewError| {
            branch_collection(
                &at,
                CallGraphDirection::Callers,
                &summary,
                |_| None,
                |_| module_confirmed(Err::<(), _>(error.clone())),
            )
        };

        for absent in [
            ViewError::new(RefusalCode::NotFound, "not registered"),
            ViewError::detailed(RefusalDetail::SourceUnreadable, "no descriptor"),
        ] {
            let page = page(absent).unwrap();
            assert_eq!(page["props"]["total"], 1);
            assert_eq!(page["items"], json!([]));
            assert_eq!(page["limits"][0]["kind"], "unaddressablePeer");
            assert_eq!(page["limits"][0]["count"], 1);
        }
        for interrupted in [
            RefusalCode::Cancelled,
            RefusalCode::DeadlineExceeded,
            RefusalCode::StaleCursor,
            RefusalCode::ConcurrentChange,
        ] {
            let error = page(ViewError::new(interrupted, "interrupted")).unwrap_err();
            assert_eq!(error.code(), interrupted);
        }
    }

    /// Страница отвечает за своё направление: файловый сосед у вызываемых не
    /// заставляет страницу вызывающих просить раскладку, а сосед, чей адрес
    /// виден по пути, не просит её и в своём направлении.
    #[test]
    fn a_peer_placed_by_layout_is_seen_only_in_its_own_direction() {
        let summary = CallGraphSummary {
            callers: ready(
                3,
                [
                    "method/object/Catalog/Валюты/ПриЗаписи",
                    "method/file/Ext/SessionModule.bsl::УстановкаПараметровСеанса",
                    "method/file/Sequences/Партии/Ext/RecordSetModule.bsl::ПриЗаписи",
                ]
                .map(|id| edge(id, CallEdgeProvenance::Resolved))
                .to_vec(),
            ),
            callees: ready(
                1,
                vec![edge(
                    "method/file/Catalogs/Валюты/Forms/Форма/Ext/Form/Module.bsl::ПриОткрытии",
                    CallEdgeProvenance::Resolved,
                )],
            ),
            reason: None,
        };

        assert!(!summary.names_a_peer_by_layout(CallGraphDirection::Callers));
        assert!(summary.names_a_peer_by_layout(CallGraphDirection::Callees));
    }

    /// Адрес, не называющий ветвь графа, направления не даёт.
    #[test]
    fn only_a_nameless_branch_terminal_names_a_direction() {
        assert_eq!(
            branch_direction(&address("main:CommonModule.Общий.Method.Утилита")),
            None
        );
        assert_eq!(
            branch_direction(&address(
                "main:CommonModule.Общий.Method.Утилита.Caller.Что"
            )),
            None,
            "именованный лист ветвью не является"
        );
        assert!(
            branch_owner(&address("main:CommonModule")).is_none(),
            "у одного сегмента владельца ветви нет"
        );
    }
}
