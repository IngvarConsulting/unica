//! `unica.apply`: исполнение операций правки.

use super::*;

const PUBLISHED: &str = "metadata apply published atomically";

impl CanonicalV13ReadService {
    pub(super) fn execute_apply(
        &self,
        invocation: &ActorBoundExecution,
        cancellation: &CancellationToken,
    ) -> DomainResult {
        if let Some(token) = invocation.arguments().get("executionToken") {
            if invocation.arguments().len() != 1 || token.as_str().is_none_or(str::is_empty) {
                return error_result(
                    None,
                    RefusalCode::BadValue,
                    "execution requires only a nonempty executionToken",
                );
            }
            let deadline = unica_work_control::operation_deadline::OperationDeadline::NoDeadline;
            return invocation.execute_saved_apply(token.as_str().unwrap(), cancellation, deadline, |mut result, publication| {
                match publication {
                    Ok(publication) => {
                        if publication.effects().disposition() == ApplyEffectDisposition::Committed
                            && !publication.effects().events().is_empty()
                        {
                            use crate::application::ports::ApplicationPorts;
                            self.ports.notify_committed_changes(
                                invocation.workspace_context(),
                                publication.effects().events(),
                                cancellation,
                                deadline,
                            );
                        }
                        result.summary.insert_str(0, PUBLISHED);
                        result.rev = Some(publication.rev().to_owned());
                        if let Some(data) = result.data.as_mut() {
                            data["mode"] = json!("published");
                        }
                        result.next.clear();
                        if !publication.cleanup_diagnostics().is_empty() {
                            result.warnings.push(json!({"code": "retained_cleanup_incomplete", "count": publication.cleanup_diagnostics().len(), "message": "published apply left bounded internal recovery cleanup diagnostics"}));
                        }
                        result
                    }
                    Err(error) => error_result(result.at.clone(), apply_publication_error_code(error.kind()), format!("{error}; request a fresh plan with apply(at, ops)")),
                }
            }).unwrap_or_else(saved_apply_execution_error_result);
        }
        if invocation.arguments().contains_key("dryRun")
            || invocation.arguments().contains_key("ifRev")
        {
            return error_result(
                None,
                RefusalCode::BadValue,
                "apply accepts at and ops to prepare a plan, or only executionToken to execute it",
            );
        }
        let source_sets = invocation.admitted_source_set_names();
        // A person's answer to the question about a vendor-support lock comes
        // back as the same call with the door's confirmation mark.
        let call =
            unica_execution_contract::invocation::without_confirmation(invocation.arguments());
        let answered = call.len() != invocation.arguments().len();
        let mut planning_arguments = call.clone();
        planning_arguments.insert("dryRun".into(), json!(true));
        let request = match parse_apply_request(&planning_arguments, &source_sets) {
            Ok(request) => request,
            Err(error) => {
                return error_result(
                    Some(error.location().to_string()),
                    error.code(),
                    error.to_string(),
                )
            }
        };
        // A line selector is a read address. Refuse before write admission
        // creates staging, even if an op overrides the top-level target.
        if let Some(ranged) = std::iter::once(request.at())
            .chain(request.ops().iter().map(|op| op.at()))
            .find(|at| at.line_range().is_some())
        {
            let mut refusal = error_result(Some(ranged.to_string()), RefusalCode::BadValue, "Body line ranges are read-only; replace a whole containing Method or use the module Body");
            if let Ok(source) = invocation.apply_range_refusal_source(ranged) {
                if let Ok(authority) = source.logical_view_read_authority(cancellation) {
                    let range = ranged.line_range().expect("selected ranged address");
                    if let Ok(body) =
                        authority.narrowest_body_for_lines(ranged, range.from, range.to)
                    {
                        let segments = body.segments();
                        let target = if segments.len() >= 2
                            && segments[segments.len() - 2].kind() == NodeKind::Method
                        {
                            body.prefix(segments.len() - 1)
                        } else {
                            body
                        };
                        refusal.next.push(json!({"tool":"unica.view","args":{"at":target.to_string()},"reason":"прочитать целый метод или Body модуля перед правкой"}));
                    }
                }
            }
            if refusal.next.is_empty() {
                let segments = ranged.segments();
                let module_body = if segments.len() >= 2
                    && segments[segments.len() - 2].kind() == NodeKind::Method
                {
                    format!("{}.Body", ranged.prefix(segments.len() - 2))
                } else {
                    ranged.without_line_range().to_string()
                };
                refusal.next.push(json!({"tool":"unica.view","args":{"at":module_body},"reason":"прочитать Body модуля и выбрать семантическую цель правки"}));
            }
            return refusal;
        }
        let guarded = request
            .ops()
            .iter()
            .any(|op| op.name() == "code.replace" && op.args().contains_key("control"));
        let manual = guarded
            && matches!(request.at().segments(),[..,m,b] if b.kind()==NodeKind::Body && m.kind()!=NodeKind::Method)
            && unica_address::module_routes::module_route(
                &request.at().prefix(request.at().segments().len() - 1),
            )
            .is_some();
        if guarded {
            let op = &request.ops()[0];
            let args = op.args();
            let revision = |v: Option<&Value>| {
                v.and_then(Value::as_str).is_some_and(|s| {
                    s.len() == 64
                        && s.bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                })
            };
            let valid=args.get("control").and_then(Value::as_object).is_some_and(|c|{
                if !revision(c.get("ifControlRev")) || !revision(args.get("ifRev")) {return false}
                if manual {return c.len()==1;}
                matches!(op.at().segments(),[..,m,b] if b.kind()==NodeKind::Body && m.kind()==NodeKind::Method && m.name().is_some())
                    && c.keys().all(|k|matches!(k.as_str(),"from"|"ifBaseRev"|"ifControlRev"|"resolve"))
                    && c.get("resolve").is_none_or(Value::is_boolean)
                    && c.get("from").and_then(Value::as_str).is_some_and(|s|QualifiedAddress::parse(s).is_ok())
                    && revision(c.get("ifBaseRev"))
            });
            if request.ops().len() != 1
                || op.at() != request.at()
                || !valid
                || !args.get("text").is_some_and(Value::is_string)
                || args
                    .keys()
                    .any(|k| !matches!(k.as_str(), "at" | "ifRev" | "control" | "text"))
            {
                return error_result(Some("ops[0].args.control".into()),RefusalCode::BadValue,"control requires one extension Body replacement with its matching revision fields");
            }
        }
        let creation = match request.source_creation() {
            Ok(creation) => creation,
            Err(error) => {
                return error_result(
                    Some(error.location().to_string()),
                    error.code(),
                    error.to_string(),
                )
            }
        };
        let (binding, mut admission) =
            match invocation.admit_apply(&request, creation.as_ref(), cancellation) {
                Ok(admitted) => admitted,
                Err(ApplyAdmissionError::InvalidState(error)) => {
                    return error_result(
                        Some(request.at().to_string()),
                        RefusalCode::InvalidState,
                        error,
                    )
                }
                Err(ApplyAdmissionError::Other(error)) => {
                    return error_result(
                        Some(request.at().to_string()),
                        RefusalCode::ProviderUnavailable,
                        error,
                    )
                }
            };
        let traits = if creation.is_some() {
            unica_source_contract::context::SourceSetTraits::for_declared_platform_xml(
                binding.source_kind(),
            )
        } else {
            crate::domain::apply::source_set_traits_of_source(
                binding.source_kind(),
                binding.source_format(),
                binding.source_profile(),
            )
        };
        let template_format = |template: &QualifiedAddress| {
            crate::infrastructure::native_operations::apply_families::staged_template_format(
                &admission, &binding, template,
            )
        };
        let form_observation = |item: &QualifiedAddress| {
            // Roles of previously edited members are checked against the proposal.
            if request.ops().len() > 1
                && item
                    .segments()
                    .iter()
                    .any(|part| part.kind() == unica_address::address::NodeKind::Item)
            {
                return None;
            }
            crate::infrastructure::native_operations::apply_families::staged_form_observation(
                &admission, &binding, item,
            )
        };
        let color = |at: &QualifiedAddress| {
            crate::infrastructure::native_operations::apply_families::staged_style_item_properties_hint(
                &admission, &binding, at,
            )
        };
        if let Err(refusal) = preflight_apply_operations_observed(
            &request,
            traits,
            &template_format,
            &form_observation,
            &color,
        ) {
            return with_unknown_argument_contract(*refusal, &request, traits);
        }
        if let Err(refusal) =
            validate_style_item_apply_capabilities(&request, traits, &admission, &binding)
        {
            return with_unknown_argument_contract(*refusal, &request, traits);
        }
        let handler = match unica_coder::composition::apply_handler::select(&request) {
            Ok(update) => update,
            Err(error) => {
                return with_unknown_argument_contract(
                    error_result(
                        Some(error.location().to_string()),
                        error.code(),
                        error.to_string(),
                    ),
                    &request,
                    traits,
                );
            }
        };
        admission.bind_request_identity(
            &request.at().to_string(),
            request.ops().iter().map(|operation| {
                (
                    operation.name(),
                    operation.at().to_string(),
                    operation.args(),
                )
            }),
        );
        // Bind the public request above. Only the verified module postimage is
        // sent through ordinary code planning, including support and ownership.
        let mut controlled = None;
        let mut internal = None;
        if guarded {
            let args = request.ops()[0].args();
            let method = request.at().prefix(request.at().segments().len() - 1);
            let Ok(view) = invocation.control_view(&method, &binding, &admission, cancellation)
            else {
                return error_result(
                    Some(method.to_string()),
                    RefusalCode::InvalidState,
                    "control inputs unavailable",
                );
            };
            let (proof, prepared) = if manual {
                let text = args["text"].as_str().unwrap();
                if text.starts_with('\u{feff}') || text.replace("\r\n", "").contains('\r') {
                    return error_result(
                        Some("ops[0].args.text".into()),
                        RefusalCode::BadValue,
                        "send the full Body without BOM and use LF or CRLF",
                    );
                }
                let draft = crate::infrastructure::v13_read::module_relations::Draft {
                    at: method.clone(),
                    if_rev: args["ifRev"].as_str().unwrap(),
                    text,
                };
                let doc = match self.control_document(
                    &view,
                    cancellation,
                    &method,
                    None,
                    [(method.to_string(), draft)].into(),
                ) {
                    Ok(doc) => doc,
                    Err(error)
                        if error
                            .diagnostics
                            .first()
                            .is_some_and(|d| d["code"] == "stale_revision") =>
                    {
                        return error_result(
                            Some("ops[0].args.ifRev".into()),
                            RefusalCode::Conflict,
                            "the extension text changed",
                        );
                    }
                    Err(error) => return *error,
                };
                if doc.rev != args["control"]["ifControlRev"] {
                    return error_result(
                        Some("ops[0].args.control.ifControlRev".into()),
                        RefusalCode::StaleRevision,
                        "control inputs changed, read module ChangeControl again",
                    );
                }
                if doc.props["complete"] != true {
                    if let Err(error) = unica_bsl::change_control::validate_module(text) {
                        return apply_plan_error_result(&error);
                    }
                    return error_result(
                        Some("ops[0].args.text".into()),
                        RefusalCode::BadValue,
                        "resolve the control problems before saving",
                    );
                }
                let Some(binding) = doc.binding else {
                    return error_result(
                        Some("ops[0].args.control".into()),
                        RefusalCode::InvalidState,
                        "missing control binding",
                    );
                };
                (
                    binding,
                    unica_bsl::change_control::Prepared {
                        body: String::new(),
                        text: String::new(),
                        module: text.to_owned(),
                    },
                )
            } else {
                let proof = match self.control_snapshot(&view, cancellation, &method) {
                    Ok(snapshot) => snapshot,
                    Err(error) => return *error,
                };
                let prepared = match proof.prepare(args) {
                    Ok(value) => value,
                    Err(error) => return apply_plan_error_result(&error),
                };
                (proof.binding, prepared)
            };
            // Preserve bytes and line endings outside the method. A genuinely
            // empty replacement has no BSL statements to send as a Method.Body.
            let replacement = if prepared.body.is_empty() {
                planning_arguments.insert("at".into(), json!(format!("{}.Body", proof.module())));
                &prepared.module
            } else {
                &prepared.body
            };
            planning_arguments.insert(
                "ops".into(),
                json!([{"op":"code.replace","args":{"ifRev":args["ifRev"],"text":replacement}}]),
            );
            internal = Some(
                match parse_apply_request(&planning_arguments, &source_sets) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        return error_result(
                            Some(error.location().to_string()),
                            error.code(),
                            error.to_string(),
                        )
                    }
                },
            );
            controlled = Some((proof, prepared));
        }
        // Each refusal the person answered is lifted in the same plan; the
        // next one asks its own question, and the call keeps every answer.
        use crate::infrastructure::native_operations::apply_families as families;
        let source_set = request.at().source_set().to_string();
        let mut mode_raise: Option<(
            unica_source_contract::proposal::ReadOnlyMode,
            crate::domain::apply::ApplyRequest,
        )> = None;
        let mut support: Vec<(
            unica_source_contract::proposal::SupportLock,
            Vec<crate::domain::apply::ApplyOp>,
        )> = Vec::new();
        let mut remove_support = false;
        let report_removal_scan = |done, total| {
            cancellation.publish_task_progress(json!({
                "phase": {"id": "scan_references"},
                "count": {"done": done, "total": total, "unit": "files"},
            }));
        };
        let observe_removal_scan = cancellation
            .observes_task_progress()
            .then_some(&report_removal_scan as &dyn Fn(usize, usize));
        let mut extension_import = None;
        let mut extension_update_details = None;
        let planned = loop {
            if let Some(crate::domain::apply::SourceCreation::ExtensionImport { input, parent }) =
                &creation
            {
                break crate::infrastructure::daemon::v13_extension_import::plan(
                    invocation.workspace_context(),
                    &mut admission,
                    input,
                    parent,
                    cancellation,
                )
                .map(|(staged, effects, details)| {
                    extension_import = Some(details);
                    (staged, effects)
                });
            }
            if let Some(planned) = handler.plan(
                &request,
                &binding,
                &mut admission,
                &|mode, installed_mode, package| {
                    if package {
                        support_choice::extension_package_mode_raise_chosen(
                            mode,
                            &source_set,
                            installed_mode,
                            invocation.arguments(),
                        )
                    } else {
                        support_choice::mode_raise_chosen(mode, &source_set, invocation.arguments())
                    }
                },
                &|admission, input, profile| {
                    super::super::v13_extension_import::prepare_package(
                        invocation.workspace_context(),
                        admission,
                        input,
                        profile,
                        cancellation,
                    )
                },
            ) {
                break planned.map(|(staged, effects, details)| {
                    extension_update_details = Some(details);
                    (staged, effects)
                });
            }
            if let Some(creation) = &creation {
                break families::plan_source_creation(creation, &admission);
            }
            let cache = if request.ops().iter().any(|op| op.name() == "object.remove") {
                match invocation.apply_source_artifacts(&binding) {
                    Ok(cache) => Some(cache),
                    Err(message) => return error_result(None, RefusalCode::InvalidState, message),
                }
            } else {
                None
            };
            let planned = families::plan_hidden_v13_apply_with_person_choices(
                internal.as_ref().unwrap_or(&request),
                &binding,
                &admission,
                families::PersonChosenChanges {
                    mode_raise: mode_raise.as_ref().map(|(read_only, request)| {
                        families::PersonChosenModeRaise { read_only, request }
                    }),
                    support: support
                        .iter()
                        .map(|(lock, operations)| families::PersonChosenSupportChange {
                            lock,
                            operations,
                        })
                        .collect(),
                    remove_support,
                },
                observe_removal_scan,
                cache.as_deref(),
                controlled.as_ref().map(|(_, prepared)| prepared),
            );
            let Err(error) = &planned else {
                break planned;
            };
            if !answered {
                break planned;
            }
            if let Some(read_only) = error.read_only_mode().filter(|_| mode_raise.is_none()) {
                if support_choice::mode_raise_chosen(read_only, &source_set, invocation.arguments())
                {
                    let raise = support_choice::mode_raise_request(read_only, &source_set);
                    match parse_apply_request(&raise, &source_sets) {
                        Ok(raise) => mode_raise = Some((read_only.clone(), raise)),
                        Err(error) => {
                            return error_result(
                                Some(error.location().to_string()),
                                error.code(),
                                error.to_string(),
                            )
                        }
                    }
                    continue;
                }
            }
            if error.support_state_unreadable()
                && !remove_support
                && support_choice::remove_support_chosen(&source_set, invocation.arguments())
            {
                remove_support = true;
                continue;
            }
            // Each lock is lifted once; a lock the answers leave asks anew.
            if let Some(lock) = error
                .support_lock()
                .filter(|lock| support.iter().all(|(lifted, _)| lifted != *lock))
            {
                if let Some(answer) = support_choice::chosen_answer(lock, invocation.arguments()) {
                    let mut operations = Vec::new();
                    for change in support_choice::support_requests(lock, &answer) {
                        match parse_apply_request(&change, &source_sets) {
                            Ok(change) => operations.extend(change.ops().iter().cloned()),
                            Err(error) => {
                                return error_result(
                                    Some(error.location().to_string()),
                                    error.code(),
                                    error.to_string(),
                                )
                            }
                        }
                    }
                    support.push((lock.clone(), operations));
                    continue;
                }
            }
            break planned;
        };
        let (mut staged, mut effects) = match planned {
            Err(error)
                if error.kind() == ApplyPlanErrorKind::ProviderUnavailable
                    && error.to_string().contains("not implemented") =>
            {
                return error_result(
                    error.path().map(str::to_string),
                    RefusalCode::UnsupportedOperation,
                    "canonical v0.13 apply operation is not implemented",
                )
            }
            Err(error) => {
                let refusal = apply_plan_error_result(&error);
                let node_exists = |at: &QualifiedAddress| {
                    crate::infrastructure::native_operations::apply_families::staged_node_existence(
                        &admission, &binding, at,
                    )
                };
                let refusal = with_missing_target_parent(refusal, &request, &error, &node_exists);
                let refusal = with_unknown_argument_contract(refusal, &request, traits);
                let mut refusal =
                    with_argument_dictionary(refusal, &request, &error, traits, &node_exists);
                // The question carries the answers the person already gave
                // about this call, so the plan comes out once, with all of them.
                let choice = match (error.read_only_mode(), error.support_lock()) {
                    (Some(read_only), _) if handler.is_package_mode_refusal(&error) => {
                        Some(support_choice::extension_package_mode_choice(
                            read_only,
                            &source_set,
                            unica_coder::composition::apply_handler::installed_mode_in_refusal(
                                &error,
                            ),
                            invocation.arguments(),
                        ))
                    }
                    (Some(read_only), _) => Some(support_choice::mode_choice(
                        read_only,
                        &source_set,
                        invocation.arguments(),
                    )),
                    (None, Some(lock)) => {
                        support_choice::support_choice(lock, invocation.arguments())
                    }
                    (None, None) if error.support_state_unreadable() => Some(
                        support_choice::remove_support_choice(&source_set, invocation.arguments()),
                    ),
                    (None, None) => error.format_reexport().map(|reexport| {
                        support_choice::format_choice(reexport, invocation.arguments())
                    }),
                };
                if let Some(choice) = choice {
                    refusal.human_choice = Some(Box::new(choice));
                }
                return refusal;
            }
            Ok(planned) => planned,
        };
        if let Some((snapshot, prepared)) = &controlled {
            if let Err(error) = snapshot.retain(&admission, &mut staged, prepared) {
                return apply_plan_error_result(&error);
            }
        }
        let borrowing = effects.borrowing().to_vec();
        let plan_details = effects
            .details()
            .map(|(key, rows)| (key, rows.to_vec()))
            .collect::<Vec<_>>();
        let has_changes = !staged.planned_changes().is_empty();
        if !has_changes {
            effects = Default::default();
        }
        let plan_warnings = effects.warnings().to_vec();
        // The answer does not echo the request: only an operation that
        // attached a warning is named, so the answer does not grow with `ops`.
        let operations = effects
            .warned_operations()
            .iter()
            .filter_map(|index| {
                request
                    .ops()
                    .get(*index)
                    .map(|operation| (index, operation))
            })
            .map(|(index, operation)| {
                serde_json::json!({
                    "index": index,
                    "op": operation.name(),
                    "at": operation.at(),
                })
            })
            .collect::<Vec<_>>();
        let plan_hash = apply_plan_hash(&staged, &effects);
        let changed = effects
            .events()
            .iter()
            .map(|event| {
                let at = if event.artifact.contains(':') {
                    event.artifact.clone()
                } else {
                    format!("{}:{}", request.at().source_set(), event.artifact)
                };
                serde_json::json!({
                    "at": at,
                    "event": event.name(),
                })
            })
            .collect::<Vec<_>>();
        let prepared = match admission.prepare_with_effects(staged, effects) {
            Ok(prepared) => prepared,
            Err(error) => {
                return apply_staging_refusal(
                    Some("ops".to_string()),
                    error.kind(),
                    error.to_string(),
                )
            }
        };
        let publication = match invocation.preview_prepared_apply(&prepared) {
            Ok(publication) => publication,
            Err(error) => {
                return error_result(
                    Some(request.at().to_string()),
                    apply_publication_error_code(error.kind()),
                    error.to_string(),
                )
            }
        };
        let (disposition, phase) = match publication.effects().disposition() {
            ApplyEffectDisposition::Projected => (
                "preview",
                "metadata apply plan prepared without publication",
            ),
            ApplyEffectDisposition::Committed => ("published", PUBLISHED),
        };
        // Only the text check belongs to both phases. Store it with the plan
        // and prepend the actual phase when returning each response.
        let checked_text = request
            .ops()
            .iter()
            .any(|op| matches!(op.name(), "code.insert" | "code.replace"));
        let mut result = DomainResult::success(if checked_text {
            ". Text edits were checked for BSL syntax only."
        } else {
            ""
        });
        result.at = Some(request.at().to_string());
        result.data = Some(serde_json::json!({
            "validated": true,
            "mode": disposition,
            "executable": true,
            "operationCount": request.ops().len(),
            "planHash": plan_hash,
            "effects": publication.effects().events().len(),
        }));
        if binding.source_kind().is_external() {
            let paths = prepared
                .changed_source_files()
                .into_iter()
                .map(|(path_encoding, path)| json!({"pathEncoding":path_encoding,"path":path}))
                .collect();
            result.data.as_mut().expect("apply data exists")["changedFiles"] =
                serde_json::Value::Array(paths);
        }
        if let Some(details) = extension_update_details {
            result.data.as_mut().expect("apply data exists")["extensionUpdate"] = json!(details);
        }
        if !operations.is_empty() {
            result.data.as_mut().expect("apply data exists")["operations"] =
                serde_json::Value::Array(operations);
        }
        if !borrowing.is_empty() {
            result.data.as_mut().expect("apply data exists")["borrowing"] =
                serde_json::json!(borrowing);
        }
        if let Some(details) = extension_import {
            result.data.as_mut().expect("apply data exists")["extensionImport"] = json!(details);
        }
        for (key, rows) in plan_details {
            debug_assert!(
                PLAN_DETAIL_KEYS.contains(&key),
                "plan detail section `{}` is not registered",
                key.as_str()
            );
            result.data.as_mut().expect("apply data exists")[key.as_str()] =
                serde_json::Value::Array(rows);
        }
        if has_changes {
            result.changed = changed;
        }
        result.warnings.extend(plan_warnings);
        if !publication.cleanup_diagnostics().is_empty() {
            result.warnings.push(serde_json::json!({
                "code": "retained_cleanup_incomplete",
                "count": publication.cleanup_diagnostics().len(),
                "message": "published apply left bounded internal recovery cleanup diagnostics"
            }));
        }
        result.rev = Some(publication.rev().to_string());
        match invocation.save_prepared_apply(prepared, result.clone()) {
            Ok(token) => {
                result.summary.insert_str(0, phase);
                if let Some((_, prepared)) = controlled.filter(|_| !manual) {
                    result.data.as_mut().expect("plan data")["control"] =
                        json!({"body":prepared.body,"text":prepared.text});
                }
                result.data.as_mut().expect("apply plan data exists")["executionToken"] =
                    json!(token);
                result
                    .next
                    .push(json!({"tool": "unica.diff", "arguments": {"executionToken": token}}));
                result
                    .next
                    .push(json!({"tool": "unica.apply", "arguments": {"executionToken": token}}));
                result
            }
            Err(error) => error_result(
                result.at.clone(),
                RefusalCode::InvalidState,
                error.to_string(),
            ),
        }
    }
}

/// Аргумент, которого нет в контракте операции на адресованном узле,
/// отклоняется `bad_value`, и `next` ведёт к этому контракту,
/// `<адрес>.Can.<op>` (INV.WIRE.OPERATION-TARGET-ADDRESS). Отказ любого слоя — предварительной
/// проверки, разбора семейства или планировщика — получает один и тот же путь.
pub(in crate::infrastructure::daemon) fn with_unknown_argument_contract(
    refusal: DomainResult,
    request: &crate::domain::apply::ApplyRequest,
    source: unica_source_contract::context::SourceSetTraits,
) -> DomainResult {
    let bad_value = refusal
        .diagnostics
        .first()
        .and_then(|diagnostic| diagnostic["code"].as_str())
        == Some(RefusalCode::BadValue.as_str());
    if refusal.ok || !bad_value {
        return refusal;
    }
    let Some((index, segments)) = refusal.at.as_deref().and_then(argument_place) else {
        return refusal;
    };
    let Some(operation) = request.ops().get(index) else {
        return refusal;
    };
    let Some(site) = crate::domain::apply::operation_site(operation.at(), source) else {
        return refusal;
    };
    let Some(descriptor) =
        crate::domain::apply::operation_registry().lookup_at(operation.name(), &site)
    else {
        return refusal;
    };
    // Ключ из контракта на этом узле — плохое значение, а не лишний
    // аргумент; без подробного контракта их не различить. Слой, уже
    // назвавший продолжение, не дополняется.
    let Some(contract) = descriptor.argument_contract_at(&site) else {
        return refusal;
    };
    if published_path(&contract.schema, &segments) || !refusal.next.is_empty() {
        return refusal;
    }
    let mut refusal = refusal;
    refusal.next.push(json!({
        "tool": "unica.view",
        "args": {"at": format!("{}.Can.{}", operation.at(), descriptor.name())},
        "reason": format!("аргументы операции `{}` на этом узле", descriptor.name()),
    }));
    refusal
}

/// `ops[<i>].args.<путь>` → номер операции и шаги пути: ключи и номера.
fn argument_place(path: &str) -> Option<(usize, Vec<Option<&str>>)> {
    let (index, rest) = path.strip_prefix("ops[")?.split_once(']')?;
    let rest = rest.strip_prefix(".args.")?;
    let mut segments = Vec::new();
    for part in rest.split('.') {
        let (key, indexes) = part
            .split_once('[')
            .map_or((part, ""), |(key, tail)| (key, tail));
        if !key.is_empty() {
            segments.push(Some(key));
        }
        segments.extend(
            indexes
                .split('[')
                .filter(|tail| !tail.is_empty())
                .map(|_| None),
        );
    }
    Some((index.parse().ok()?, segments))
}

/// Путь, который схема контракта публикует: ключ — свойство уровня (любой
/// ветви `oneOf` или `anyOf`) или его псевдоним, номер — элемент `items`.
/// Открытый уровень (`additionalProperties`) и уровень без описания
/// принимают любой путь: лишним ключ признаётся, только если схема его
/// уровня закрыта и ключа не называет.
fn published_path(schema: &Value, segments: &[Option<&str>]) -> bool {
    let Some((step, rest)) = segments.split_first() else {
        return true;
    };
    let levels = schema_branches(schema);
    match step {
        None => {
            let items = levels
                .iter()
                .filter_map(|level| level.get("items"))
                .collect::<Vec<_>>();
            items.is_empty() || items.iter().any(|item| published_path(item, rest))
        }
        Some(key) => {
            if levels.iter().any(|level| {
                level
                    .get("additionalProperties")
                    .is_some_and(|open| open != &Value::Bool(false))
                    || level["x-unica-aliases"]
                        .as_array()
                        .is_some_and(|aliases| aliases.iter().any(|alias| alias == key))
            }) || levels.iter().all(|level| level.get("properties").is_none())
            {
                return true;
            }
            levels
                .iter()
                .filter_map(|level| level["properties"].get(*key))
                .any(|child| published_path(child, rest))
        }
    }
}

/// Уровень схемы вместе с ветвями `oneOf` и `anyOf` на любой глубине.
fn schema_branches(schema: &Value) -> Vec<&Value> {
    let mut levels = vec![schema];
    for choice in ["oneOf", "anyOf"] {
        for branch in schema[choice].as_array().into_iter().flatten() {
            levels.extend(schema_branches(branch));
        }
    }
    levels
}

/// Enum errors may need the full domain after a bounded preview. Keep
/// a planner's more specific continuation and never point to an unknown node.
pub(in crate::infrastructure::daemon) fn with_argument_dictionary(
    result: DomainResult,
    request: &crate::domain::apply::ApplyRequest,
    error: &unica_source_contract::proposal::ApplyPlanError,
    source: unica_source_contract::context::SourceSetTraits,
    node_exists: &dyn Fn(&QualifiedAddress) -> Option<bool>,
) -> DomainResult {
    if error.kind() != ApplyPlanErrorKind::BadValue || !result.next.is_empty() {
        return result;
    }
    let Some((index, tail)) = error.path().and_then(|path| {
        let rest = path.strip_prefix("ops[")?;
        let (index, tail) = rest.split_once(']')?;
        Some((index.parse::<usize>().ok()?, tail))
    }) else {
        return result;
    };
    if tail != ".args" && !tail.starts_with(".args.") && !tail.starts_with(".args[") {
        return result;
    }
    let Some(operation) = request.ops().get(index) else {
        return result;
    };
    let Some(site) = crate::domain::apply::operation_site(operation.at(), source) else {
        return result;
    };
    let Some(descriptor) =
        crate::domain::apply::operation_registry().lookup_at(operation.name(), &site)
    else {
        return result;
    };
    let Some(contract) = descriptor.argument_contract_at(&site) else {
        return result;
    };
    // Reuse the schema at the addressed node to distinguish enum failures
    // from other bad values, such as a duplicate member name.
    let cause = contract.normalize(
        &Value::Object(operation.args().clone()),
        &format!("ops[{index}].args"),
    );
    if !cause.is_err_and(|cause| cause.enum_value && Some(cause.path.as_str()) == error.path())
        || node_exists(operation.at()) != Some(true)
    {
        return result;
    }
    let mut result = result;
    result.next.push(json!({
        "tool":"unica.view",
        "args":{"at":format!("{}.Can.{}", operation.at(), operation.name())},
        "reason":"полный контракт аргументов операции",
    }));
    result
}

#[cfg(test)]
mod tests {
    use super::{argument_place, published_path};
    use serde_json::json;

    #[test]
    fn an_argument_path_names_the_operation_keys_and_items() {
        assert_eq!(
            argument_place("ops[2].args.scope"),
            Some((2, vec![Some("scope")]))
        );
        assert_eq!(
            argument_place("ops[0].args.items[0].into"),
            Some((0, vec![Some("items"), None, Some("into")]))
        );
        assert_eq!(argument_place("ops[0].at"), None);
        assert_eq!(argument_place("ops[x].args.a"), None);
    }

    /// rule: INV.WIRE.OPERATION-TARGET-ADDRESS
    #[test]
    fn a_key_is_unknown_only_where_its_level_is_closed_and_does_not_name_it() {
        let schema = json!({
            "type": "object",
            "properties": {
                "values": {"type": "object", "properties": {"name": {"type": "string"}}},
                "items": {"type": "array", "items": {"properties": {"name": {}}}},
                "meta": {"type": "object", "additionalProperties": true},
            },
            "oneOf": [{"properties": {"scope": {}}}],
            "x-unica-aliases": ["alias"],
        });
        for (path, published) in [
            (vec![Some("values"), Some("name")], true),
            (vec![Some("values"), Some("dataSet")], false),
            (vec![Some("items"), None, Some("name")], true),
            (vec![Some("items"), None, Some("group")], false),
            (vec![Some("meta"), Some("anything")], true),
            (vec![Some("scope")], true),
            (vec![Some("alias")], true),
            (vec![Some("unknown")], false),
        ] {
            assert_eq!(published_path(&schema, &path), published, "{path:?}");
        }
    }
}
