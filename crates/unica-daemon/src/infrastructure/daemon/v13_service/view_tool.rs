//! `unica.view`: узел, его ветви и граф вызовов.

use super::*;

impl CanonicalV13ReadService {
    pub(super) fn execute_view(
        &self,
        invocation: &ActorBoundExecution,
        cancellation: &CancellationToken,
    ) -> DomainResult {
        self.execute_view_arguments(invocation, invocation.arguments(), cancellation)
    }

    pub(super) fn execute_view_arguments(
        &self,
        invocation: &ActorBoundExecution,
        arguments: &Map<String, Value>,
        cancellation: &CancellationToken,
    ) -> DomainResult {
        let Some(at) = arguments.get("at").and_then(Value::as_str) else {
            return error_result(
                None,
                RefusalCode::BadValue,
                "view requires string argument `at`",
            );
        };
        if candidate::is_candidate_address(at) {
            return self.candidates.view_candidate(
                &invocation.workspace_context().workspace_root,
                &self.cursors,
                invocation.workspace_identity_hash().as_str(),
                at,
                arguments,
                cancellation,
            );
        }
        // `<узел>.Can.<op>` спрашивает контракт одной операции словаря узла:
        // читается сам узел, а ответ — его операция.
        let mut operation = None;
        // `<узел>.Props.<имя>` читает одно свойство узла целиком (#2088):
        // узел проецируется без предела размера, ответ — это свойство.
        let mut property = None;
        let read_at = match QualifiedAddress::parse(at) {
            Ok(address) if address.property_query().is_some() => {
                let (owner, name) = address.property_query().expect("checked above");
                // A property is one value: like any single node it accepts a
                // page size it does not need, but it has no continuation.
                if ["cursor", "offset", "from"]
                    .iter()
                    .any(|key| arguments.contains_key(*key))
                {
                    return error_result(
                        Some(at.to_string()),
                        RefusalCode::BadValue,
                        "a node property is one value and has no pages; omit cursor",
                    );
                }
                property = Some(name.to_string());
                owner.to_string()
            }
            Ok(address) => match address.operation_query() {
                Some((owner, Some(op))) => {
                    // A contract is one node: like a source node it accepts a
                    // page size it does not need, but it has no continuation.
                    if ["cursor", "offset", "from"]
                        .iter()
                        .any(|key| arguments.contains_key(*key))
                    {
                        return error_result(
                            Some(at.to_string()),
                            RefusalCode::BadValue,
                            "an operation contract is one node and has no pages; omit cursor",
                        );
                    }
                    operation = Some(op.to_string());
                    owner.to_string()
                }
                Some((owner, None)) => {
                    let mut refusal = error_result(
                        Some(at.to_string()),
                        RefusalCode::BadValue,
                        "Can names one operation: `<node>.Can.<op>`; the node answer lists its operations in can",
                    );
                    refusal.next.push(json!({
                        "tool": "unica.view",
                        "args": {"at": owner.to_string()},
                        "reason": "операции узла перечислены в его can",
                    }));
                    return refusal;
                }
                None => at.to_string(),
            },
            Err(_) => at.to_string(),
        };
        let mut request = match ViewRequest::new(&read_at) {
            Ok(request) => request,
            Err(error) => return view_error_result(Some(at.to_string()), error),
        };
        if let Some(limit) = arguments.get("limit") {
            let Some(limit) = bounded_usize(limit) else {
                return error_result(
                    Some(at.to_string()),
                    RefusalCode::BadValue,
                    "view limit must be a positive integer",
                );
            };
            request = match request.with_limit(limit) {
                Ok(request) => request,
                Err(error) => return view_error_result(Some(at.to_string()), error),
            };
        }
        if let Some(offset) = arguments.get("offset") {
            let Some(offset) = offset
                .as_u64()
                .and_then(|value| usize::try_from(value).ok())
            else {
                return error_result(
                    Some(at.to_string()),
                    RefusalCode::BadValue,
                    "view offset must be a nonnegative integer",
                );
            };
            request = match request.with_offset(offset) {
                Ok(request) => request,
                Err(error) => return view_error_result(Some(at.to_string()), error),
            };
        }
        if let Some(from) = arguments.get("from") {
            let Some(from) = from.as_str() else {
                return error_result(
                    Some(at.to_string()),
                    RefusalCode::BadValue,
                    "view from must be a string",
                );
            };
            request = match request.with_from(from.to_owned()) {
                Ok(request) => request,
                Err(error) => return view_error_result(Some(at.to_string()), error),
            };
        }
        if let Some(cursor) = arguments.get("cursor") {
            let Some(cursor) = cursor.as_str() else {
                return error_result(
                    Some(at.to_string()),
                    RefusalCode::BadValue,
                    "view cursor must be a string",
                );
            };
            request = request.with_cursor(cursor.to_string());
        }
        let address = match QualifiedAddress::parse(&read_at) {
            Ok(address) => address,
            Err(error) => {
                return error_result(
                    Some(at.to_string()),
                    RefusalCode::BadValue,
                    error.to_string(),
                )
            }
        };
        if address
            .segments()
            .last()
            .is_some_and(|part| part.kind() == NodeKind::Relations)
        {
            if property.is_some()
                || operation.is_some()
                || (request.cursor().is_some() && arguments.contains_key("drafts"))
                || arguments
                    .keys()
                    .any(|k| !matches!(k.as_str(), "at" | "limit" | "cursor" | "drafts"))
            {
                return error_result(
                    Some(at.into()),
                    RefusalCode::BadValue,
                    "Relations accepts at, limit and either drafts or cursor",
                );
            }
            return self.module_relations(invocation, cancellation, address, request);
        }
        if address
            .segments()
            .last()
            .is_some_and(|s| s.kind() == NodeKind::ChangeControl)
        {
            let reject =
                |message: &str| error_result(Some(at.into()), RefusalCode::BadValue, message);
            if property.is_some() || operation.is_some() || address.segments().len() < 2 {
                return reject("ChangeControl requires a module or method");
            }
            let owner = address.prefix(address.segments().len() - 1);
            if !owner
                .segments()
                .last()
                .is_some_and(|s| s.kind() == NodeKind::Method)
            {
                if arguments
                    .keys()
                    .any(|k| !matches!(k.as_str(), "at" | "limit" | "drafts" | "cursor"))
                    || (request.cursor().is_some() && arguments.contains_key("drafts"))
                {
                    return reject(
                        "module ChangeControl accepts at, limit and either drafts or cursor",
                    );
                }
                request = request.with_control_budget(invocation.control_response_bytes());
                return self.module_relations(invocation, cancellation, address, request);
            }
            if arguments
                .keys()
                .any(|k| !matches!(k.as_str(), "at" | "drafts" | "edit"))
            {
                return reject("method ChangeControl accepts only at, drafts and edit");
            }
            let (rev, props) = if arguments.contains_key("drafts") {
                let module = owner.prefix(owner.segments().len() - 1);
                let drafts = match module_relations::parse_drafts(arguments) {
                    Ok(drafts) => drafts,
                    Err(message) => return reject(message),
                };
                if arguments.contains_key("edit") && !drafts.contains_key(&module.to_string()) {
                    return reject("edit requires the full extension draft");
                }
                let document = match self.control_document(
                    invocation,
                    cancellation,
                    &module,
                    Some(&owner.to_string()),
                    drafts,
                ) {
                    Ok(doc) => doc,
                    Err(result) => return *result,
                };
                let rev = document.rev.clone();
                match document.method(arguments.get("edit")) {
                    Ok(props) => (rev, props),
                    Err(err) => return view_error_result(Some(at.into()), err),
                }
            } else {
                if arguments.contains_key("edit") {
                    return reject("edit requires drafts");
                }
                match self.control_snapshot(invocation, cancellation, &owner) {
                    Ok(snapshot) => (snapshot.rev.clone(), snapshot.props().clone()),
                    Err(result) => return *result,
                }
            };
            let mut result = DomainResult::success("controlled method compared");
            result.at = Some(at.to_owned());
            result.data = Some(json!({"at":at,"kind":"ChangeControl","props":props}));
            result.rev = Some(rev);
            return enforce_view_result_limit(result, at);
        }
        invocation.open_reference_index(&address);
        let sources = match invocation.read_sources() {
            Ok(sources) => sources,
            Err(error) => {
                return error_result(
                    Some(at.to_string()),
                    RefusalCode::ProviderUnavailable,
                    error,
                )
            }
        };
        let Some(source) = sources
            .into_iter()
            .find(|source| source.source_set_name() == address.source_set())
        else {
            return error_result(
                Some(at.to_string()),
                RefusalCode::ProviderUnavailable,
                "view source set was not admitted by the workspace actor",
            );
        };
        #[cfg(test)]
        if request.cursor().is_none() {
            observe_fresh_view_capability_for_test(&address.to_string(), || {
                source.revision_identity()
            });
        }
        if invocation.source_is_declared(address.source_set())
            && unica_metadata::source_creation::is_anchor(address.segments(), source.source_kind())
        {
            if ["cursor", "offset", "from"]
                .iter()
                .any(|key| arguments.contains_key(*key))
            {
                return error_result(
                    Some(at.to_string()),
                    RefusalCode::BadValue,
                    "a declared source root has no pages",
                );
            }
            return declared_source_root_view(
                invocation,
                &address,
                source.source_kind(),
                operation.as_deref(),
                property.as_deref(),
                at,
                cancellation,
            );
        }
        let authority = match source.logical_view_read_authority(cancellation) {
            Ok(authority) => authority,
            Err(error) => {
                return error_result(
                    Some(at.to_string()),
                    RefusalCode::ProviderUnavailable,
                    error,
                )
            }
        };
        // Ветвь графа вызовов не живёт в дереве исходников, поэтому читатель о
        // ней не знает: страницу собирает служба, а существование владельца
        // доказывает тот же читатель обычным чтением узла метода.
        if let Some(direction) = branch_direction(&address) {
            let Some(owner) = branch_owner(&address) else {
                return error_result(
                    Some(at.to_string()),
                    RefusalCode::NotFound,
                    "call graph branch has no owning method",
                );
            };
            if operation.is_some() {
                return error_result(
                    Some(at.to_string()),
                    RefusalCode::UnsupportedSection,
                    "a call graph branch has no operation dictionary",
                );
            }
            // Ветвь метода, у которого графа нет (метод HTTP-сервиса, модуль
            // непокрытой роли), отказывает по адресу, до чтения владельца и заказа поставки: ни скачивание,
            // ни наличие движка не меняют этого ответа.
            if let Err(message) = call_graph_support(&owner) {
                return error_result(Some(at.to_string()), RefusalCode::BadValue, message);
            }
            let service = ViewService::with_shared_cursors(authority, Arc::clone(&self.cursors));
            if request.cursor().is_some() {
                return enforce_view_result_limit(
                    service.view_saved_collection(request, &owner),
                    at,
                );
            }
            let owner_result = service.view(match ViewRequest::new(&owner.to_string()) {
                Ok(request) => request,
                Err(error) => return view_error_result(Some(owner.to_string()), error),
            });
            if !owner_result.ok {
                return owner_result;
            }
            let Some(expected_revision) = owner_result.rev.as_deref() else {
                return error_result(
                    Some(at.to_string()),
                    RefusalCode::InvalidResult,
                    "owning method has no source revision",
                );
            };
            // Ветвь — единственный вход в граф, и анализатор, которого нет на
            // машине, она поставляет этим же вызовом, как `check` и `search`:
            // пока поставка идёт, ответ просит повтор, провал поставки — её
            // типизированный отказ, а движок, которого и после поставки нет,
            // — общий отказ «нет поставляемого движка» (#549), а не граф
            // «недоступен».
            // Тестовый поставщик графа заменяет анализатор: заказывать его
            // поставку тогда незачем, и тест не зависит от окружения.
            #[cfg(not(test))]
            let analyzer_engine = true;
            #[cfg(test)]
            let analyzer_engine =
                crate::infrastructure::application_ports::CODE_INTELLIGENCE_PROVIDER_OVERRIDE
                    .with(|slot| slot.borrow().is_none());
            let cwd = &invocation.workspace_context().cwd;
            if analyzer_engine {
                if let Err(refusal) = require_engine(cwd, BSL_ANALYZER_ENGINE, Some(at.to_string()))
                {
                    return *refusal;
                }
            }
            return match self.call_graph_summary(
                invocation,
                &owner,
                CALL_GRAPH_PAGE_LIMIT,
                cancellation,
            ) {
                Ok(initial) => {
                    let (summary, directory) = match complete_branch(initial, direction, |limit| {
                        self.call_graph_summary(invocation, &owner, limit, cancellation)
                    }) {
                        Ok(answer) => answer,
                        Err(CompleteBranchError::CountTooLarge(message)) => {
                            return error_result(
                                Some(at.to_string()),
                                RefusalCode::ResultTooLarge,
                                message,
                            )
                        }
                        Err(CompleteBranchError::Fetch(refusal)) => return *refusal,
                        Err(CompleteBranchError::Changed) => {
                            return error_result(
                                Some(at.to_string()),
                                RefusalCode::ConcurrentChange,
                                "call graph changed while collecting its page; retry",
                            )
                        }
                        Err(CompleteBranchError::Incomplete) => {
                            return error_result(
                                Some(at.to_string()),
                                RefusalCode::InvalidResult,
                                "call graph provider did not return the complete branch",
                            )
                        }
                    };
                    // Анализатор не ответил на ветвь: движок, не прошедший
                    // проверку поставки или не запустившийся, — тот же отказ
                    // «нет движка», что на всех маршрутах (#549).
                    if analyzer_engine
                        && summary.result(direction).state == CallGraphState::Unavailable
                    {
                        if let Some(refusal) = engine_failure_refusal(
                            cwd,
                            BSL_ANALYZER_ENGINE,
                            Some(at.to_string()),
                            cancellation,
                        ) {
                            return refusal;
                        }
                    }
                    if summary.result(direction).state != CallGraphState::Ready {
                        return enforce_view_result_limit(
                            unready_branch_result(&address, direction, &summary),
                            at,
                        );
                    }
                    // Сосед, которого анализатор называет файлом, получает адрес
                    // через раскладку: файл модуля → дескриптор → узел → роль
                    // модуля. Раскладка строится один раз и только когда такой
                    // сосед есть; кого раскладка не размещает, тот остаётся в
                    // `limits`. Модуль сеанса и последовательность обходятся
                    // без неё: их адрес виден по пути.
                    let directory = match directory {
                        Some(directory) => Some(directory),
                        None if summary.names_a_peer_by_layout(direction) => {
                            match self.layout_directory(
                                invocation,
                                Some(owner.to_string()),
                                owner.source_set(),
                                cancellation,
                            ) {
                                Ok(directory) => Some(directory),
                                Err(refusal) => return *refusal,
                            }
                        }
                        None => None,
                    };
                    let source_set = owner.source_set();
                    // Имя у анализатора не доказывает состава конфигурации.
                    // Регистрацию и файл модуля проверяет один читатель на всю
                    // ветвь: сам модуль он не читает, а соседи из одного модуля
                    // проверяются один раз.
                    let reader = match source.logical_view_read_authority(cancellation) {
                        Ok(reader) => reader,
                        Err(error) => {
                            return error_result_detailed(
                                Some(at.to_string()),
                                RefusalDetail::ProviderAbsent,
                                error,
                            )
                        }
                    };
                    let module_opens = |module: &QualifiedAddress| -> Result<String, ViewError> {
                        let snapshot = reader.snapshot(module)?;
                        if module.segments().len() > 1 {
                            reader.validate_search_scope_owner(&module.prefix(1), &snapshot)?;
                        }
                        reader.existing_export_path(module, None)
                    };
                    let mut confirmed = std::collections::BTreeMap::<String, bool>::new();
                    let openable = |method: &QualifiedAddress| -> Result<bool, ViewError> {
                        let Some(module) = module_to_confirm(method) else {
                            return Ok(true);
                        };
                        let key = module.to_string();
                        if let Some(known) = confirmed.get(&key) {
                            return Ok(*known);
                        }
                        let opens = module_confirmed(module_opens(&module))?;
                        confirmed.insert(key, opens);
                        Ok(opens)
                    };
                    let address_for_path = |path: &str| {
                        if let Some(module) = module_addressed_by_path(source_set, path) {
                            return Some(module);
                        }
                        let directory = directory.as_ref()?;
                        let (placed, role) = placed_for_module_file(path)?;
                        let entry = directory.locate_path(&placed)?;
                        let entry = entry.owner;
                        if entry.at().split(':').next() != Some(source_set) {
                            return None;
                        }
                        let module =
                            QualifiedAddress::parse(&format!("{}.Module.{role}", entry.at()))
                                .ok()?;
                        if entry.kind() == "CommonCommand" {
                            // Один XML на диске не подтверждает регистрацию команды.
                            let resolved = self
                                .resolve_projected_source(invocation, &module, cancellation)
                                .ok()?;
                            if resolved.path() != path {
                                return None;
                            }
                        }
                        Some(module)
                    };
                    let data = match branch_collection(
                        &address,
                        direction,
                        &summary,
                        address_for_path,
                        openable,
                    ) {
                        Ok(data) => data,
                        Err(error) => return view_error_result(Some(at.to_string()), error),
                    };
                    let mut answer = service.view_preloaded_collection(
                        request,
                        &owner,
                        expected_revision,
                        Some(data),
                    );
                    if let Some(reason) = summary.reason {
                        answer.warnings.push(json!({"callGraph": reason}));
                    }
                    enforce_view_result_limit(answer, at)
                }
                Err(refusal) => *refusal,
            };
        }
        let mut can_context = crate::domain::apply::source_set_traits_for_read(
            source.source_kind(),
            authority.platform_profile(),
        );
        let mut external_root_availability = None;
        let mut template_add_available = None;
        let mut external_form_availability = None;
        if let Some([owner, remaining @ ..]) = source
            .source_kind()
            .is_external()
            .then_some(address.segments())
            .filter(|segments| {
                segments.first().is_some_and(|owner| {
                    owner.kind() == unica_metadata::source_creation::anchor(source.source_kind())
                        && owner.name().is_some()
                })
            })
        {
            let name = owner.name().expect("a named external owner");
            let format = unica_source_contract::format_identity::INITIAL_DESIGNER_FORMAT;
            let template_add =
                remaining.is_empty() && operation.as_deref().is_none_or(|op| op == "template.add");
            if template_add {
                template_add_available =
                    match authority.can_write_external_template(name, None, format) {
                        Ok(available) => Some(available),
                        Err(error) => return view_error_result(Some(at.to_string()), error),
                    };
            }
            let writable = if operation.as_deref() == Some("template.add") && remaining.is_empty() {
                Ok(template_add_available == Some(true))
            } else if matches!(remaining, [leaf] if leaf.kind() == NodeKind::Template && leaf.name().is_some())
            {
                authority.can_write_external_template(name, remaining[0].name(), format)
            } else if remaining.is_empty() {
                let check_attribute = operation.as_deref().is_none_or(|op| {
                    matches!(
                        op,
                        "attribute.add" | "tabularSection.add" | "props.set" | "form.set"
                    )
                });
                authority
                    .external_member_add_availability(name, format, check_attribute)
                    .map(|(form, attribute)| match operation.as_deref() {
                        Some("attribute.add" | "tabularSection.add" | "props.set" | "form.set") => {
                            attribute
                        }
                        Some(_) => form,
                        None => {
                            external_root_availability = Some((form, attribute));
                            form || attribute || template_add_available == Some(true)
                        }
                    })
            } else if matches!(
                remaining.first().map(|segment| segment.kind()),
                Some(NodeKind::Attribute | NodeKind::TabularSection)
            ) {
                authority
                    .external_member_add_availability(name, format, true)
                    .map(|(_, attribute)| attribute)
            } else if remaining.last().is_some_and(|segment| {
                matches!(
                    segment.kind(),
                    NodeKind::Module | NodeKind::Method | NodeKind::Body
                )
            }) {
                authority.can_edit_external_code(&address, format)
            } else if remaining
                .last()
                .is_some_and(|segment| segment.kind() == NodeKind::Event)
            {
                if operation.as_deref() == Some("event.bind") {
                    authority.can_edit_external_form(&address, format)
                } else {
                    authority.can_implement_external_event(&address, format)
                }
            } else if let Some(form) = match remaining {
                [form] if form.kind() == NodeKind::Form => form.name(),
                _ => None,
            } {
                match operation.as_deref() {
                    Some("form.remove") => authority.can_remove_external_form(name, form, format),
                    Some(_) => authority.can_edit_external_form(&address, format),
                    None => authority
                        .can_remove_external_form(name, form, format)
                        .and_then(|remove| {
                            authority
                                .can_edit_external_form(&address, format)
                                .map(|edit| {
                                    external_form_availability = Some((remove, edit));
                                    remove || edit
                                })
                        }),
                }
            } else if remaining
                .first()
                .is_some_and(|node| node.kind() == NodeKind::Form && node.name().is_some())
            {
                authority.can_edit_external_form(&address, format)
            } else {
                Ok(true)
            };
            match writable {
                Ok(true) => {}
                Ok(false) => {
                    can_context = unica_source_contract::context::SourceSetTraits::from_profiles(
                        source.source_kind(),
                        None,
                        can_context.classification_profile(),
                    );
                }
                Err(error) => return view_error_result(Some(at.to_string()), error),
            }
        }
        let service = ViewService::with_shared_cursors(authority, Arc::clone(&self.cursors));
        let enrich_and_project = |mut data: Value| -> Result<Value, ViewError> {
            let external_events =
                source.source_kind().is_external() && data["kind"].as_str() == Some("Event");
            if external_events && can_context.exact_writable_profile().is_none() {
                if let Some(items) = data.get_mut("items").and_then(Value::as_array_mut) {
                    for item in items {
                        if let Some(can) = item.get_mut("can").and_then(Value::as_array_mut) {
                            can.retain(|operation| operation["op"] != "event.implement");
                        }
                    }
                }
            }
            let can_context = if external_events
                && !matches!(
                    data["props"]["state"].as_str(),
                    Some("available" | "missing")
                ) {
                unica_source_contract::context::SourceSetTraits::from_profiles(
                    source.source_kind(),
                    None,
                    can_context.classification_profile(),
                )
            } else {
                can_context
            };
            if source.source_kind() == unica_source_contract::SourceSetKind::Extension
                && data
                    .get("props")
                    .is_some_and(|props| props.get("belonging").is_none())
            {
                let borrowing = source
                    .logical_view_read_authority(cancellation)
                    .map_err(|message| ViewError::detailed(RefusalDetail::ProviderAbsent, message))?
                    .object_borrowing(&address)?;
                if let Some(borrowing) = borrowing {
                    if let Some(props) = data.get_mut("props").and_then(Value::as_object_mut) {
                        props.extend(crate::infrastructure::v13_read_projection::borrowing_props(
                            &borrowing,
                        ));
                    }
                }
            }
            self.resolve_borrowed_parent(invocation, &address, &mut data, cancellation);
            // Узел метода называет ветви графа, не спрашивая анализатор: граф
            // читается только адресом ветви.
            if let Some(node) = data.as_object_mut() {
                declare_method_branches(node);
            }
            // Read failures are not evidence that this Color profile is absent.
            // Resolve the fallible observation before passing a pure lookup to Can.
            let observed_color = if address.segments().len() == 1
                && address.segments()[0].kind() == NodeKind::StyleItem
                && address.segments()[0].name().is_some()
            {
                source
                    .logical_view_read_authority(cancellation)
                    .map_err(|message| ViewError::detailed(RefusalDetail::ProviderAbsent, message))?
                    .style_item_properties_observation(&address)?
            } else {
                None
            };
            let color = |at: &QualifiedAddress| {
                if at == &address {
                    observed_color
                } else {
                    None
                }
            };
            let update_op =
                unica_metadata::apply_operations::MetadataOperation::ExtensionUpdate.name();
            let extension_update_unavailable = source.source_kind() == SourceSetKind::Extension
                && unica_metadata::source_creation::is_anchor(
                    address.segments(),
                    SourceSetKind::Extension,
                )
                && operation.as_deref().is_none_or(|op| op == update_op)
                && !invocation.can_update_extension_source(address.source_set());
            match operation.as_deref() {
                Some(op) => {
                    if extension_update_unavailable && op == update_op {
                        return Err(ViewError::new(
                            RefusalCode::InvalidState,
                            "extension update requires a separate declared extension directory",
                        ));
                    }
                    let owner_at = data
                        .get("at")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    operation_node_with(&data, op, &owner_at, can_context, &color).map_err(
                        |error| {
                            let mut refused = ViewError::new(error.code(), error.to_string());
                            refused.set_next(json!({
                                "tool": "unica.view",
                                "args": {"at": owner_at},
                                "reason": "операции, применимые к этому узлу",
                            }));
                            refused
                        },
                    )
                }
                None => {
                    attach_can_with_color(&mut data, can_context, &color);
                    if let Some((remove, edit)) = external_form_availability {
                        if let Some(entries) = data.get_mut("can").and_then(Value::as_array_mut) {
                            entries.retain(|entry| {
                                if entry["op"] == "form.remove" {
                                    remove
                                } else {
                                    edit
                                }
                            });
                        }
                    }
                    if template_add_available == Some(false) {
                        if let Some(entries) = data.get_mut("can").and_then(Value::as_array_mut) {
                            entries.retain(|entry| entry["op"] != "template.add");
                        }
                    }
                    if let Some((form, attribute)) = external_root_availability {
                        if let Some(entries) = data.get_mut("can").and_then(Value::as_array_mut) {
                            entries.retain(|entry| {
                                (form || entry["op"] != "form.add")
                                    && (attribute
                                        || !matches!(
                                            entry["op"].as_str(),
                                            Some(
                                                "attribute.add"
                                                    | "tabularSection.add"
                                                    | "props.set"
                                                    | "form.set"
                                            )
                                        ))
                            });
                        }
                    }
                    if extension_update_unavailable {
                        if let Some(entries) = data.get_mut("can").and_then(Value::as_array_mut) {
                            entries.retain(|entry| entry["op"] != update_op);
                        }
                    }
                    // Возможность правки узла — ответ того же гейта поддержки,
                    // что спросит `apply`, при политике проекта (#2877).
                    let policy = || {
                        unica_workspace::policy_evidence::observe_support_policy_mode(
                            &invocation.workspace_context().workspace_root,
                            source.retained_root().path(),
                            source.deadline(),
                            cancellation,
                        )
                    };
                    source
                        .logical_view_read_authority(cancellation)
                        .map_err(|message| {
                            ViewError::detailed(RefusalDetail::ProviderAbsent, message)
                        })?
                        .attach_editability(&address, &mut data, policy)?;
                    Ok(data)
                }
            }
        };
        let mut result = match property.as_deref() {
            Some(name) => property_view(
                crate::infrastructure::v13_read_projection::with_whole_prop(name, || {
                    service.view_projected_owned(request, &enrich_and_project)
                }),
                at,
                name,
            ),
            None => service.view_projected_owned(request, &enrich_and_project),
        };
        // Ответ операции адресован ею самой, а не узлом, который читался.
        if let Some(op) = operation.as_deref() {
            let owner = result.at.clone();
            match (result.ok, owner) {
                (true, Some(owner)) => {
                    let can_at = format!("{owner}.Can.{op}");
                    if let Some(data) = result.data.as_mut().and_then(Value::as_object_mut) {
                        data.insert("at".to_string(), Value::String(can_at.clone()));
                    }
                    result.at = Some(can_at);
                }
                _ => result.at = Some(at.to_string()),
            }
        }
        enforce_view_result_limit(result, at)
    }

    /// Сводка графа вызовов для одного метода.
    ///
    /// Личность узла строится из адреса. Если анализатор называет модуль
    /// файлом, путь к форме и команде даёт раскладка — та же, которой живёт
    /// `resolve`. Она строится только для них и возвращается вызывающему, чтобы
    /// соседей, названных файлом, не переводить второй сборкой. У модуля сеанса
    /// путь постоянен, а у последовательности его даёт чтение самого модуля.
    pub(super) fn call_graph_summary(
        &self,
        invocation: &ActorBoundExecution,
        method_at: &QualifiedAddress,
        limit: usize,
        cancellation: &CancellationToken,
    ) -> Result<(CallGraphSummary, Option<FindIndex>), Box<DomainResult>> {
        let mut directory = None;
        let identity = match CallGraphIdentity::from_address(method_at, None) {
            Err(CallGraphIdentityError::PathRequired)
                if method_at.segments()[0].kind() == NodeKind::Module
                    && method_at.segments()[0].name() == Some("Session") =>
            {
                CallGraphIdentity::from_address(method_at, Some(SESSION_MODULE_FILE))
            }
            Err(CallGraphIdentityError::PathRequired)
                if method_at.segments()[0].kind() == NodeKind::Sequence =>
            {
                let resolved = self
                    .resolve_projected_source(invocation, method_at, cancellation)
                    .map_err(|error| {
                        Box::new(view_error_result(Some(method_at.to_string()), error))
                    })?;
                CallGraphIdentity::from_address(method_at, Some(resolved.path()))
            }
            Err(CallGraphIdentityError::PathRequired) => {
                let built = self.layout_directory(
                    invocation,
                    Some(method_at.to_string()),
                    method_at.source_set(),
                    cancellation,
                )?;
                let owner = owning_metadata_address(method_at);
                let path = built
                    .locate_address(&owner)
                    .and_then(|entry| module_file_for_placed(entry.kind(), entry.placed_path()?))
                    .ok_or_else(|| {
                        Box::new(error_result(
                            Some(method_at.to_string()),
                            RefusalCode::NotFound,
                            format!(
                                "the source layout does not place the module file of `{owner}`"
                            ),
                        ))
                    })?;
                let identity = CallGraphIdentity::from_address(method_at, Some(&path));
                directory = Some(built);
                identity
            }
            other => other,
        };
        let identity = identity.map_err(|error| {
            Box::new(error_result(
                Some(method_at.to_string()),
                RefusalCode::BadValue,
                match error {
                    CallGraphIdentityError::PathRequired => {
                        "the analyzer names this module by file, and its path could not be resolved"
                            .to_string()
                    }
                    CallGraphIdentityError::UnsupportedRole(role) => {
                        format!("call graph does not cover module role `{role}` yet")
                    }
                    CallGraphIdentityError::NotAMethod => {
                        "call graph answers for a method node only".to_string()
                    }
                    CallGraphIdentityError::Malformed(detail) => detail,
                },
            ))
        })?;
        let workspace = invocation.workspace_context();
        let operational = crate::infrastructure::operational_config::load_operational_config(
            &workspace.workspace_root,
        )
        .map_err(|diagnostic| {
            Box::new(error_result(
                Some(method_at.to_string()),
                RefusalCode::InvalidState,
                format!("operational config is unreadable: {diagnostic}"),
            ))
        })?;
        let summary = fetch_summary(
            self.ports.as_ref(),
            workspace,
            method_at.source_set(),
            &identity,
            // Первая попытка берёт не более 50 соседей. Ветвь с большим
            // счётом повторяет запрос для полного снимка до публикации курсора.
            limit,
            operational.code_intelligence().provider_read_timeout(),
            cancellation,
        )
        .map_err(|error| {
            let (code, message) = match error {
                CallGraphFetchError::Provider(message) => {
                    (RefusalCode::ProviderUnavailable, message)
                }
                CallGraphFetchError::Changed => (
                    RefusalCode::ConcurrentChange,
                    "call graph changed between directions; retry the question".to_string(),
                ),
            };
            Box::new(error_result(Some(method_at.to_string()), code, message))
        })?;
        Ok((summary, directory))
    }

    pub(super) fn resolve_borrowed_parent(
        &self,
        invocation: &ActorBoundExecution,
        address: &QualifiedAddress,
        data: &mut Value,
        cancellation: &CancellationToken,
    ) {
        let Some(data) = data.as_object_mut() else {
            return;
        };
        let Some(owner) = address
            .segments()
            .first()
            .filter(|_| address.segments().len() == 1)
        else {
            return;
        };
        let kind = owner.kind().as_str();
        let Some(props) = data.get_mut("props").and_then(Value::as_object_mut) else {
            return;
        };
        let Some(parent_id) = props
            .get("parentId")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return;
        };
        let mut matches = Vec::new();
        let sources = match invocation
            .admit_borrowing_parent_sources(cancellation)
            .and_then(|()| {
                invocation.read_sources().map(|sources| {
                    sources
                        .into_iter()
                        .filter(|source| {
                            source.source_kind()
                                == unica_source_contract::SourceSetKind::Configuration
                        })
                        .collect::<Vec<_>>()
                })
            }) {
            Ok(sources) if !sources.is_empty() => sources,
            _ => {
                props.insert("parentStatus".into(), json!("unavailable"));
                return;
            }
        };
        for source in sources {
            let candidate = source
                .logical_view_read_authority(cancellation)
                .map_err(|_| ())
                .and_then(|authority| {
                    authority
                        .borrowed_parent_matches(&parent_id, kind)
                        .map_err(|_| ())
                });
            match candidate {
                Ok(found) => matches.extend(found),
                Err(_) => {
                    props.insert("parentStatus".into(), json!("unavailable"));
                    return;
                }
            }
        }
        let status = match matches.as_slice() {
            [parent] => {
                props.insert("extends".into(), json!(parent));
                "resolved"
            }
            [] => "not_found",
            _ => "ambiguous",
        };
        props.insert("parentStatus".into(), json!(status));
    }

    /// Справочник раскладки одного допущенного набора — тот же, что строит
    /// `resolve`: адрес ↔ место в исходниках.
    pub(super) fn layout_directory(
        &self,
        invocation: &ActorBoundExecution,
        at: Option<String>,
        source_set: &str,
        cancellation: &CancellationToken,
    ) -> Result<FindIndex, Box<DomainResult>> {
        let source = admitted_read_source(
            invocation.read_sources(),
            |source| source.source_set_name(),
            at.as_deref(),
            source_set,
        )?;
        let root = source.retained_root();
        let layout = vec![LayoutFindSource::new(
            source.source_set_name(),
            source.source_kind(),
            root.as_ref(),
        )];
        self.find_builder
            .build(&layout, source.deadline(), cancellation)
            .map_err(|error| Box::new(find_build_error_result(at, error)))
    }
}

fn declared_source_root_view(
    invocation: &ActorBoundExecution,
    address: &QualifiedAddress,
    kind: SourceSetKind,
    operation: Option<&str>,
    property: Option<&str>,
    requested_at: &str,
    cancellation: &CancellationToken,
) -> DomainResult {
    use unica_source_contract::context::SourceSetTraits;

    let can_create = match invocation.can_create_source(address.source_set(), cancellation) {
        Ok(answer) => answer,
        Err(error) => {
            use unica_workspace::selection_evidence::SourceSelectionEvidenceErrorKind;
            let code = match error.kind() {
                SourceSelectionEvidenceErrorKind::Cancelled => RefusalCode::Cancelled,
                SourceSelectionEvidenceErrorKind::Changed => RefusalCode::SourceSelectionChanged,
                SourceSelectionEvidenceErrorKind::Deadline => RefusalCode::DeadlineExceeded,
                SourceSelectionEvidenceErrorKind::Provider => {
                    return error_result_detailed(
                        Some(requested_at.to_string()),
                        RefusalDetail::SourceUnreadable,
                        error.to_string(),
                    );
                }
            };
            return error_result(Some(requested_at.to_string()), code, error.to_string());
        }
    };
    let declared = SourceSetTraits::for_declared_platform_xml(kind);
    let traits = if can_create {
        declared
    } else {
        SourceSetTraits::from_profiles(kind, None, declared.classification_profile())
    };
    let canonical = address.to_string();
    let mut data = json!({
        "at": canonical,
        "kind": unica_metadata::source_creation::anchor(kind).as_str(),
        "title": address.source_set(),
        "props": {"state": "declared"},
    });
    let mut result = DomainResult::success("Declared Designer source root");
    result.at = Some(canonical.clone());
    if let Some(op) = operation {
        let can_at = format!("{canonical}.Can.{op}");
        data = match operation_node_with(&data, op, &can_at, traits, &|_| None) {
            Ok(node) => node,
            Err(error) => {
                let mut result = error_result(
                    Some(requested_at.to_string()),
                    error.code(),
                    error.to_string(),
                );
                result.next.push(json!({"tool":"unica.view", "args":{"at":canonical}, "reason":"операции, применимые к этому узлу"}));
                return result;
            }
        };
        result.at = Some(can_at);
    } else {
        attach_can_with_color(&mut data, traits, &|_| None);
    }
    result.data = Some(data);
    let result = match property {
        Some(name) => property_view(result, requested_at, name),
        None => result,
    };
    enforce_view_result_limit(result, requested_at)
}
