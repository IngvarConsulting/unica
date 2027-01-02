//! The door asks a person the choice a refusal offers, through `tools/call`
//! on the wire: a client without form elicitation gets the refusal, a
//! session before `2026-07-28` gets an `elicitation/create` request and a
//! `2026-07-28` client an `input_required` result.
//!
//! rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
//! rule: INV.MCP.HUMAN-CHOICE

use super::*;
use crate::test_support::*;
use serde_json::json;
use unica_execution_contract::invocation::{
    DomainResult, HumanChoice, HumanChoiceCall, HumanChoiceOption,
};

const REFUSAL: &str = "push loaded nothing";
const LOADED: &str = "loaded with force";

fn push_call(force: bool) -> Map<String, Value> {
    let mut args = json!({"sourceSet": "main"});
    if force {
        args["force"] = json!(true);
    }
    json!({"op": "push", "args": args, "dryRun": false})
        .as_object()
        .unwrap()
        .clone()
}

fn choice() -> HumanChoice {
    let pull = json!({"op": "pull", "args": {"force": true, "sourceSet": "main"}, "dryRun": false});
    HumanChoice {
        code: "source.base_divergence".into(),
        question: "push of source set `main` loaded nothing".into(),
        data: None,
        options: vec![
            HumanChoiceOption {
                id: "overwrite".into(),
                title: "Overwrite the infobase".into(),
                description: "infobase changes are lost".into(),
                tool: "unica.run".into(),
                arguments: push_call(true),
                then: Vec::new(),
            },
            HumanChoiceOption {
                id: "pull".into(),
                title: "Take the infobase into the set".into(),
                description: "unsaved file edits are lost".into(),
                tool: "unica.run".into(),
                arguments: pull.as_object().unwrap().clone(),
                then: Vec::new(),
            },
        ],
        cancel_description: None,
        proceeds_unasked: false,
    }
}

/// A daemon fake: a push without `force` is refused with the choice, any
/// other call succeeds. Every call's arguments are recorded.
/// Every call's arguments, in order.
type Calls = Arc<Mutex<Vec<Map<String, Value>>>>;

fn choosing_server() -> (UnicaServer, Calls) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&calls);
    let handler: Arc<CanonicalCallHandler> = Arc::new(move |_, arguments, _, _, _| {
        observed.lock().unwrap().push(arguments.clone());
        if arguments == &push_call(false) {
            let refusal = DomainResult::canonical_rejection(
                None,
                unica_refusal::RefusalCode::InvalidState,
                REFUSAL,
            );
            let refusal = crate::task_projection::call_tool_result(
                &refusal,
                unica_bootstrap::ResponseBudget::default(),
            )
            .unwrap();
            return Ok(CanonicalCallOutcome::Choice {
                refusal,
                choice: Box::new(choice()),
            });
        }
        let mut loaded = DomainResult::success(LOADED);
        loaded.at = Some("main".into());
        direct_outcome(loaded)
    });
    (UnicaServer::with_canonical_v13(handler), calls)
}

async fn initialize_with(client: &mut McpClient, capabilities: Value) {
    client
        .send(json!({
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": capabilities,
                "clientInfo": {"name": "unica-tests", "version": "1"}
            }
        }))
        .await;
    assert_eq!(client.receive().await["id"], 0);
    client
        .send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await;
}

fn call_push(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": "unica.run", "arguments": push_call(false)}
    })
}

fn texts(response: &Value) -> String {
    response["result"]["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn modern_elicitation_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {"elicitation": {"form": {}}}
    })
}

/// A client that cannot ask gets the refusal at once; nothing else runs.
#[tokio::test]
async fn a_client_that_cannot_ask_gets_the_refusal() {
    let (server, calls) = choosing_server();
    let (mut client, _) = spawn_unica_server(server);
    initialize_with(&mut client, json!({})).await;

    client.send(call_push(1)).await;
    let response = client.receive().await;

    assert_eq!(response["id"], 1, "{response}");
    assert_eq!(response["result"]["isError"], true, "{response}");
    assert!(texts(&response).contains(REFUSAL), "{response}");
    assert!(response["result"]["structuredContent"]
        .get("humanChoice")
        .is_none());
    assert_eq!(calls.lock().unwrap().len(), 1);
    client.shutdown().await;
}

/// A session before `2026-07-28` is asked by `elicitation/create`; the
/// chosen call runs in the same `tools/call`, and the response names it.
#[tokio::test]
async fn a_legacy_session_is_asked_and_the_chosen_call_runs() {
    let (server, calls) = choosing_server();
    let (mut client, _) = spawn_unica_server(server);
    initialize_with(&mut client, json!({"elicitation": {}})).await;

    client.send(call_push(1)).await;
    let asked = client.receive().await;
    assert_eq!(asked["method"], "elicitation/create", "{asked}");
    assert_eq!(
        asked["params"]["message"],
        human_choice::question_text(&choice())
    );
    client
        .send(json!({
            "jsonrpc": "2.0", "id": asked["id"],
            "result": {"action": "accept", "content": {"choice": "overwrite"}}
        }))
        .await;
    let response = client.receive().await;

    assert_eq!(response["id"], 1, "{response}");
    assert_ne!(response["result"]["isError"], true, "{response}");
    let text = texts(&response);
    assert!(text.contains("Overwrite the infobase"), "{text}");
    assert_eq!(response["result"]["structuredContent"]["summary"], LOADED);
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls.as_slice(), [push_call(false), push_call(true)]);
    client.shutdown().await;
}

/// Cancel, decline and an answer outside the options keep the refusal:
/// without the person's choice Unica adds no `force`.
#[tokio::test]
async fn no_choice_keeps_the_refusal() {
    for (reply, reason) in [
        (
            json!({"result": {"action": "accept", "content": {"choice": "cancel"}}}),
            "client_cancelled",
        ),
        (json!({"result": {"action": "decline"}}), "client_declined"),
        (json!({"result": {"action": "cancel"}}), "client_cancelled"),
        (
            json!({"result": {"action": "accept", "content": {"choice": "force"}}}),
            "invalid_answer",
        ),
        (
            json!({"error": {"code": -32601, "message": "probe"}}),
            "rpc_error",
        ),
    ] {
        let (server, calls) = choosing_server();
        let (mut client, _) = spawn_unica_server(server);
        initialize_with(&mut client, json!({"elicitation": {"form": {}}})).await;

        client.send(call_push(1)).await;
        let asked = client.receive().await;
        assert_eq!(asked["method"], "elicitation/create", "{asked}");
        let mut reply = reply;
        reply["jsonrpc"] = json!("2.0");
        reply["id"] = asked["id"].clone();
        client.send(reply).await;
        let response = client.receive().await;

        assert_eq!(response["result"]["isError"], true, "{response}");
        assert!(texts(&response).contains(REFUSAL), "{response}");
        let diagnosis = &response["result"]["_meta"]["unica/humanChoice"];
        assert_eq!(diagnosis["reason"], reason, "{response}");
        assert_eq!(diagnosis["channel"], "elicitation/create", "{response}");
        assert_eq!(
            diagnosis["questionCode"], "source.base_divergence",
            "{response}"
        );
        if reason == "rpc_error" {
            assert_eq!(diagnosis["rpcCode"], -32601, "{response}");
        }
        let question = diagnosis.get("fallbackQuestion");
        if reason == "client_cancelled" {
            assert!(question.is_none(), "{response}");
        } else {
            let question = question.and_then(Value::as_str).expect("fallback question");
            assert!(question.contains("Overwrite the infobase"));
            assert!(question.contains("infobase changes are lost"));
            assert!(question.contains("Take the infobase into the set"));
            assert!(question.contains("Отменить"));
            assert!(texts(&response).contains(question), "{response}");
        }
        assert_eq!(calls.lock().unwrap().len(), 1);
        client.shutdown().await;
    }
}

/// A `2026-07-28` client gets `input_required`; the retry repeats the call
/// and, refused with the same question, runs the chosen call.
#[tokio::test]
async fn a_modern_client_answers_by_retrying_the_call() {
    let (server, calls) = choosing_server();
    let (mut client, _) = spawn_unica_server(server);
    let params = json!({
        "name": "unica.run",
        "arguments": push_call(false),
        "_meta": modern_elicitation_meta()
    });

    client
        .send(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params}))
        .await;
    let asked = client.receive().await;
    assert_eq!(asked["result"]["resultType"], "input_required", "{asked}");
    let request = &asked["result"]["inputRequests"][human_choice::CHOICE_INPUT_KEY];
    assert_eq!(request["method"], "elicitation/create", "{asked}");
    assert_eq!(
        request["params"]["message"],
        human_choice::question_text(&choice())
    );
    let state = asked["result"]["requestState"].clone();
    assert_eq!(calls.lock().unwrap().len(), 1);

    let mut retry = params.clone();
    retry["requestState"] = state;
    retry["inputResponses"] = json!({
        human_choice::CHOICE_INPUT_KEY: {"action": "accept", "content": {"choice": "pull"}}
    });
    client
        .send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": retry}))
        .await;
    let response = client.receive().await;

    assert_eq!(response["id"], 2, "{response}");
    assert_ne!(response["result"]["isError"], true, "{response}");
    assert!(texts(&response).contains("Take the infobase into the set"));
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0], push_call(false));
    assert_eq!(calls[1], push_call(false));
    assert_eq!(calls[2]["op"], "pull");
    assert_eq!(calls[2]["args"]["force"], true);
    client.shutdown().await;
}

/// A modern decline is reported as a client action; it gives no authority
/// to the original push or to a later call.
#[tokio::test]
async fn a_declined_modern_confirmation_keeps_the_destructive_refusal() {
    let (server, calls) = confirming_server();
    let (mut client, _) = spawn_unica_server(server);
    let params = json!({
        "name": "unica.run",
        "arguments": push_call(true),
        "_meta": modern_elicitation_meta(),
    });
    let mut call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params});
    client.send(call.clone()).await;
    let asked = client.receive().await;
    assert_eq!(asked["result"]["resultType"], "input_required", "{asked}");

    call["id"] = json!(2);
    call["params"]["requestState"] = asked["result"]["requestState"].clone();
    call["params"]["inputResponses"] =
        json!({human_choice::CHOICE_INPUT_KEY: {"action": "decline"}});
    client.send(call).await;
    let response = client.receive().await;

    assert_eq!(
        response["result"]["structuredContent"]["diagnostics"][0]["code"],
        "cancelled"
    );
    assert_eq!(
        response["result"]["structuredContent"]["diagnostics"][0]["outcome"],
        "deadEnd"
    );
    let diagnosis = &response["result"]["_meta"]["unica/humanChoice"];
    assert_eq!(diagnosis["questionCode"], "infobase.push_force");
    assert_eq!(diagnosis["channel"], "input_required");
    assert_eq!(diagnosis["reason"], "client_declined");
    assert!(diagnosis["fallbackQuestion"]
        .as_str()
        .unwrap()
        .contains(CONFIRM_QUESTION));
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        [push_call(true), push_call(true)]
    );
    client.shutdown().await;
}

/// rule: CTR.WIRE.NATIVE-TASK-PROJECTION
#[tokio::test]
async fn declining_a_native_task_question_keeps_the_stored_result() {
    use unica_execution_contract::invocation::{InvocationStatus, TaskId};

    let id = TaskId::new();
    let mut refusal =
        DomainResult::canonical_rejection(None, unica_refusal::RefusalCode::InvalidState, REFUSAL);
    refusal.human_choice = Some(Box::new(choice()));
    let snapshot = canonical_snapshot(id, InvocationStatus::Completed, Some(refusal));
    let expected = serde_json::to_value(
        crate::task_projection::detailed_task_v5(
            &snapshot,
            unica_bootstrap::ResponseBudget::default(),
        )
        .unwrap(),
    )
    .unwrap();
    let get: Arc<CanonicalTaskHandler> = Arc::new(move |_, _| Ok(snapshot.clone()));
    let call: Arc<CanonicalCallHandler> =
        Arc::new(|_, _, _, _, _| panic!("decline must not invoke a call"));
    let (mut client, _) = spawn_unica_server(UnicaServer::with_canonical_v13_tasks(
        call,
        Arc::clone(&get),
        get,
    ));
    let params = json!({"taskId":id, "_meta":modern_tasks_meta()});
    client
        .send(json!({"jsonrpc":"2.0","id":1,"method":"tasks/get","params":params}))
        .await;
    assert_eq!(client.receive().await["result"]["status"], "input_required");

    let mut reply = params.clone();
    reply["inputResponses"] = json!({human_choice::CHOICE_INPUT_KEY: {"action":"decline"}});
    client
        .send(json!({"jsonrpc":"2.0","id":2,"method":"tasks/update","params":reply}))
        .await;
    assert_eq!(client.receive().await["result"]["resultType"], "complete");

    client
        .send(json!({"jsonrpc":"2.0","id":3,"method":"tasks/get","params":params}))
        .await;
    let response = client.receive().await;
    assert_eq!(response["result"]["status"], expected["status"]);
    assert_eq!(response["result"]["result"], expected["result"]);
    assert_eq!(
        response["result"]["_meta"]["unica/humanChoice"]["reason"],
        "client_declined"
    );
    client.shutdown().await;
}

/// A retry without the state of this question is asked again, not executed.
#[tokio::test]
async fn a_retry_with_a_foreign_state_is_asked_again() {
    let (server, calls) = choosing_server();
    let (mut client, _) = spawn_unica_server(server);
    let params = json!({
        "name": "unica.run",
        "arguments": push_call(false),
        "_meta": modern_elicitation_meta(),
        "requestState": "unica-choice-1:other",
        "inputResponses": {
            human_choice::CHOICE_INPUT_KEY: {"action": "accept", "content": {"choice": "overwrite"}}
        }
    });

    client
        .send(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params}))
        .await;
    let asked = client.receive().await;

    assert_eq!(asked["result"]["resultType"], "input_required", "{asked}");
    assert_eq!(calls.lock().unwrap().as_slice(), [push_call(false)]);
    client.shutdown().await;
}

fn pull_call() -> Map<String, Value> {
    json!({"op": "pull", "args": {"force": true, "sourceSet": "main"}, "dryRun": false})
        .as_object()
        .unwrap()
        .clone()
}

fn refusal_result(code: unica_refusal::RefusalCode, message: &str) -> CallToolResult {
    crate::task_projection::call_tool_result(
        &DomainResult::canonical_rejection(None, code, message),
        unica_bootstrap::ResponseBudget::default(),
    )
    .unwrap()
}

/// A daemon fake answering each call by `answer`; every call is recorded.
fn scripted_server(
    answer: impl Fn(&Map<String, Value>) -> Result<CanonicalCallOutcome, ErrorData>
        + Send
        + Sync
        + 'static,
) -> (UnicaServer, Calls) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&calls);
    let handler: Arc<CanonicalCallHandler> = Arc::new(move |_, arguments, _, _, _| {
        observed.lock().unwrap().push(arguments.clone());
        answer(arguments)
    });
    (UnicaServer::with_canonical_v13(handler), calls)
}

fn loaded() -> Result<CanonicalCallOutcome, ErrorData> {
    direct_outcome(DomainResult::success(LOADED))
}

/// A choice whose one answer is a chain: overwrite the infobase, then take
/// it back into the set.
fn chain_choice() -> HumanChoice {
    let mut choice = choice();
    choice.options.truncate(1);
    choice.options[0].id = "both".into();
    choice.options[0].title = "Overwrite, then pull".into();
    choice.options[0].then = vec![HumanChoiceCall {
        tool: "unica.run".into(),
        arguments: pull_call(),
    }];
    choice
}

async fn ask_and_answer(client: &mut McpClient, answer: Value) -> Value {
    client.send(call_push(1)).await;
    let asked = client.receive().await;
    assert_eq!(asked["method"], "elicitation/create", "{asked}");
    client
        .send(json!({"jsonrpc": "2.0", "id": asked["id"], "result": answer}))
        .await;
    client.receive().await
}

/// The calls of a chosen answer run in order in the same `tools/call`, and
/// the response names each of them.
#[tokio::test]
async fn a_chosen_chain_runs_every_call_in_order() {
    let (server, calls) = scripted_server(|arguments| {
        if arguments == &push_call(false) {
            return Ok(CanonicalCallOutcome::Choice {
                refusal: refusal_result(unica_refusal::RefusalCode::InvalidState, REFUSAL),
                choice: Box::new(chain_choice()),
            });
        }
        loaded()
    });
    let (mut client, _) = spawn_unica_server(server);
    initialize_with(&mut client, json!({"elicitation": {}})).await;

    let response = ask_and_answer(
        &mut client,
        json!({"action": "accept", "content": {"choice": "both"}}),
    )
    .await;

    assert_ne!(response["result"]["isError"], true, "{response}");
    let text = texts(&response);
    assert!(text.contains("Overwrite, then pull"), "{text}");
    assert!(text.contains("1/2 done: unica.run"), "{text}");
    assert!(text.contains("2/2 done: unica.run"), "{text}");
    let calls = calls.lock().unwrap().clone();
    assert_eq!(
        calls.as_slice(),
        [push_call(false), push_call(true), pull_call()]
    );
    client.shutdown().await;
}

/// A refused call stops the chain: the calls after it do not run, and the
/// response says so.
#[tokio::test]
async fn a_refused_call_stops_the_chain() {
    let (server, calls) = scripted_server(|arguments| {
        if arguments == &push_call(false) {
            return Ok(CanonicalCallOutcome::Choice {
                refusal: refusal_result(unica_refusal::RefusalCode::InvalidState, REFUSAL),
                choice: Box::new(chain_choice()),
            });
        }
        if arguments == &push_call(true) {
            return Ok(CanonicalCallOutcome::Direct(refusal_result(
                unica_refusal::RefusalCode::ProviderFailed,
                "the runner failed",
            )));
        }
        loaded()
    });
    let (mut client, _) = spawn_unica_server(server);
    initialize_with(&mut client, json!({"elicitation": {}})).await;

    let response = ask_and_answer(
        &mut client,
        json!({"action": "accept", "content": {"choice": "both"}}),
    )
    .await;

    assert_eq!(response["result"]["isError"], true, "{response}");
    let text = texts(&response);
    assert!(text.contains("1/2 refused: unica.run"), "{text}");
    assert!(
        text.contains("The remaining 1 call(s) did not run."),
        "{text}"
    );
    assert!(text.contains("the runner failed"), "{text}");
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls.as_slice(), [push_call(false), push_call(true)]);
    client.shutdown().await;
}

const CONFIRM_QUESTION: &str = "Перезаписать базу «origin» исходниками набора «main»?";

/// A daemon fake that runs `push force:true` only with the person's
/// confirmation of it and refuses it as cancelled otherwise.
fn confirming_server() -> (UnicaServer, Calls) {
    scripted_server(|arguments| {
        if HumanChoice::is_confirmed(CONFIRM_QUESTION, "unica.run", arguments) {
            return loaded();
        }
        Ok(CanonicalCallOutcome::Choice {
            refusal: refusal_result(
                unica_refusal::RefusalCode::Cancelled,
                "push with force:true needs the person's confirmation",
            ),
            choice: Box::new(HumanChoice::confirmation(
                "infobase.push_force",
                CONFIRM_QUESTION,
                "Перезаписать базу",
                "изменения, сделанные в базе после последнего обмена, пропадут",
                "unica.run",
                arguments,
            )),
        })
    })
}

fn call_force_push(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": "unica.run", "arguments": push_call(true)}
    })
}

/// A client that cannot ask runs a destructive call as before: the door
/// confirms it on its own, and the response says nothing about a question.
#[tokio::test]
async fn a_client_that_cannot_ask_runs_a_confirmed_call_as_before() {
    let (server, calls) = confirming_server();
    let (mut client, _) = spawn_unica_server(server);
    initialize_with(&mut client, json!({})).await;

    client.send(call_force_push(1)).await;
    let response = client.receive().await;

    assert_ne!(response["result"]["isError"], true, "{response}");
    assert_eq!(response["result"]["structuredContent"]["summary"], LOADED);
    assert!(!texts(&response).contains("Confirmed"), "{response}");
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], push_call(true));
    assert!(HumanChoice::is_confirmed(
        CONFIRM_QUESTION,
        "unica.run",
        &calls[1]
    ));
    client.shutdown().await;
}

/// A client that can ask runs a destructive call only on the person's
/// confirmation; every other answer cancels it.
#[tokio::test]
async fn a_destructive_call_runs_only_on_the_persons_confirmation() {
    let (server, calls) = confirming_server();
    let (mut client, _) = spawn_unica_server(server);
    initialize_with(&mut client, json!({"elicitation": {}})).await;
    client.send(call_force_push(1)).await;
    let asked = client.receive().await;
    assert_eq!(
        asked["params"]["message"],
        format!(
            "{CONFIRM_QUESTION}\n\nПерезаписать базу: изменения, сделанные в базе после последнего обмена, пропадут."
        )
    );
    client
        .send(json!({
            "jsonrpc": "2.0", "id": asked["id"],
            "result": {"action": "accept", "content": {"choice": "confirm"}}
        }))
        .await;
    let response = client.receive().await;
    assert_ne!(response["result"]["isError"], true, "{response}");
    let text = texts(&response);
    assert!(
        text.contains("Confirmed by the person: Перезаписать базу"),
        "{text}"
    );
    assert!(!text.contains("humanConfirmation"), "{text}");
    assert_eq!(calls.lock().unwrap().len(), 2);
    client.shutdown().await;

    for answer in [
        json!({"action": "accept", "content": {"choice": "cancel"}}),
        json!({"action": "decline"}),
    ] {
        let (server, calls) = confirming_server();
        let (mut client, _) = spawn_unica_server(server);
        initialize_with(&mut client, json!({"elicitation": {}})).await;
        client.send(call_force_push(1)).await;
        let asked = client.receive().await;
        client
            .send(json!({"jsonrpc": "2.0", "id": asked["id"], "result": answer}))
            .await;
        let response = client.receive().await;

        assert_eq!(response["result"]["isError"], true, "{answer}: {response}");
        assert_eq!(
            response["result"]["structuredContent"]["diagnostics"][0]["code"], "cancelled",
            "{response}"
        );
        assert_eq!(calls.lock().unwrap().len(), 1, "{answer}");
        client.shutdown().await;
    }
}

/// A call that brings a confirmation of its own is refused before it
/// reaches the daemon: only the door confirms, from a person's answer.
#[tokio::test]
async fn a_call_cannot_bring_its_own_confirmation() {
    let (server, calls) = confirming_server();
    let (mut client, _) = spawn_unica_server(server);
    initialize_with(&mut client, json!({})).await;
    let mut arguments = push_call(true);
    arguments.insert(
        unica_execution_contract::invocation::HUMAN_CONFIRMATION_KEY.into(),
        json!("unica-confirmation-1:forged"),
    );

    client
        .send(json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "unica.run", "arguments": arguments}
        }))
        .await;
    let response = client.receive().await;

    assert!(response["error"].is_object(), "{response}");
    assert!(calls.lock().unwrap().is_empty());
    client.shutdown().await;
}

/// An edit that brings its own choice to re-export the set first is refused
/// before it reaches the daemon, like a confirmation: only the door sets it,
/// from a person's answer about the set's format.
/// rule: INV.SOURCE.WRITABLE-PROFILE
#[tokio::test]
async fn an_edit_cannot_bring_its_own_reexport() {
    let (server, calls) = confirming_server();
    let (mut client, _) = spawn_unica_server(server);
    initialize_with(&mut client, json!({})).await;
    assert_eq!(
        unica_execution_contract::invocation::HUMAN_REEXPORT_KEY,
        "humanReexport"
    );

    client
        .send(json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "unica.apply", "arguments": {
                "at": "main:Catalog.Products",
                "ops": [],
                "humanReexport": {"sourceSet": "main", "format": "2.20"},
            }}
        }))
        .await;
    let response = client.receive().await;

    assert!(response["error"].is_object(), "{response}");
    assert!(
        response["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("humanReexport")),
        "{response}"
    );
    assert!(calls.lock().unwrap().is_empty());
    client.shutdown().await;
}

fn staged_question(index: usize) -> String {
    format!("Question {index}?")
}

/// A daemon fake that asks `needed` questions about one call in turn: each
/// one appears once the call carries the answers to all before it, and the
/// call runs once it carries every answer. Every call's arguments are
/// recorded.
fn staged_server(needed: usize) -> (UnicaServer, Calls) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&calls);
    let handler: Arc<CanonicalCallHandler> = Arc::new(move |_, arguments, _, _, _| {
        observed.lock().unwrap().push(arguments.clone());
        let unanswered = (1..=needed).find(|index| {
            !HumanChoice::is_confirmed(&staged_question(*index), "unica.run", arguments)
        });
        let Some(index) = unanswered else {
            return loaded();
        };
        let mut asked = HumanChoice::confirmation(
            format!("test.question_{index}"),
            staged_question(index),
            format!("Answer {index}"),
            "nothing is lost",
            "unica.run",
            arguments,
        );
        asked.proceeds_unasked = false;
        Ok(CanonicalCallOutcome::Choice {
            refusal: refusal_result(unica_refusal::RefusalCode::InvalidState, REFUSAL),
            choice: Box::new(asked),
        })
    });
    (UnicaServer::with_canonical_v13(handler), calls)
}

fn ran(calls: &Calls, needed: usize) -> bool {
    calls.lock().unwrap().iter().any(|arguments| {
        (1..=needed)
            .all(|index| HumanChoice::is_confirmed(&staged_question(index), "unica.run", arguments))
    })
}

/// Answers each `elicitation/create` of a legacy session with `answers`
/// in turn and returns the response of the call.
async fn answer_legacy(client: &mut McpClient, answers: &[Value]) -> Value {
    client.send(call_push(1)).await;
    for answer in answers {
        let asked = client.receive().await;
        assert_eq!(asked["method"], "elicitation/create", "{asked}");
        client
            .send(json!({"jsonrpc": "2.0", "id": asked["id"], "result": answer}))
            .await;
    }
    client.receive().await
}

fn accept(_question: usize) -> Value {
    json!({"action": "accept", "content": {"choice": "confirm"}})
}

/// An answer that runs into a new question about the same call asks it in
/// the same `tools/call`; the answers accumulate and the call runs once,
/// and the response names both answers.
/// rule: INV.MCP.HUMAN-CHOICE
#[tokio::test]
async fn a_legacy_session_is_asked_a_second_question_in_the_same_call() {
    let (server, calls) = staged_server(2);
    let (mut client, _) = spawn_unica_server(server);
    initialize_with(&mut client, json!({"elicitation": {}})).await;

    let response = answer_legacy(&mut client, &[accept(1), accept(2)]).await;

    assert_eq!(response["id"], 1, "{response}");
    assert_ne!(response["result"]["isError"], true, "{response}");
    assert_eq!(response["result"]["structuredContent"]["summary"], LOADED);
    let text = texts(&response);
    let first = text.find("Answer 1").expect("the first answer is named");
    let second = text.find("Answer 2").expect("the second answer is named");
    assert!(first < second, "{text}");
    assert_eq!(calls.lock().unwrap().len(), 3);
    client.shutdown().await;
}

/// Refusing the second question runs nothing: the call keeps its refusal.
/// rule: INV.MCP.HUMAN-CHOICE
#[tokio::test]
async fn refusing_the_second_question_runs_nothing() {
    for refused in [
        json!({"action": "decline"}),
        json!({"action": "accept", "content": {"choice": "cancel"}}),
    ] {
        let (server, calls) = staged_server(2);
        let (mut client, _) = spawn_unica_server(server);
        initialize_with(&mut client, json!({"elicitation": {}})).await;

        let response = answer_legacy(&mut client, &[accept(1), refused.clone()]).await;

        assert_eq!(response["result"]["isError"], true, "{refused}: {response}");
        assert!(texts(&response).contains(REFUSAL), "{response}");
        assert!(!ran(&calls, 2), "{refused}");
        assert_eq!(calls.lock().unwrap().len(), 2, "{refused}");
        client.shutdown().await;
    }
}

/// A call asks at most three questions: an answer that runs into a fourth
/// keeps the refusal, and the call does not run.
/// rule: INV.MCP.HUMAN-CHOICE
#[tokio::test]
async fn a_fourth_question_keeps_the_refusal() {
    let (server, calls) = staged_server(4);
    let (mut client, _) = spawn_unica_server(server);
    initialize_with(&mut client, json!({"elicitation": {}})).await;

    let response = answer_legacy(&mut client, &[accept(1), accept(2), accept(3)]).await;

    assert_eq!(response["result"]["isError"], true, "{response}");
    assert!(texts(&response).contains(REFUSAL), "{response}");
    assert!(!ran(&calls, 4));
    assert_eq!(calls.lock().unwrap().len(), 4);
    client.shutdown().await;
}

/// A `2026-07-28` client: each retry answers the current question, and its
/// `requestState` carries the answers before it, so the call runs once all
/// are given; the fourth question keeps the refusal there too.
/// rule: INV.MCP.HUMAN-CHOICE
#[tokio::test]
async fn a_modern_client_answers_questions_in_turn_by_retrying() {
    for (needed, runs) in [(2, true), (4, false)] {
        let (server, calls) = staged_server(needed);
        let (mut client, _) = spawn_unica_server(server);
        let params = json!({
            "name": "unica.run",
            "arguments": push_call(false),
            "_meta": modern_elicitation_meta()
        });
        client
            .send(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params}))
            .await;
        let mut response = client.receive().await;
        let mut asked = 0;
        while response["result"]["resultType"] == "input_required" {
            asked += 1;
            let request = &response["result"]["inputRequests"][human_choice::CHOICE_INPUT_KEY];
            assert!(
                request["params"]["message"]
                    .as_str()
                    .unwrap()
                    .starts_with(&staged_question(asked)),
                "{response}"
            );
            let mut retry = params.clone();
            retry["requestState"] = response["result"]["requestState"].clone();
            retry["inputResponses"] = json!({
                human_choice::CHOICE_INPUT_KEY: {"action": "accept", "content": {"choice": "confirm"}}
            });
            client
                .send(json!({"jsonrpc": "2.0", "id": 1 + asked, "method": "tools/call", "params": retry}))
                .await;
            response = client.receive().await;
        }

        if runs {
            assert_eq!(asked, 2, "{response}");
            assert_ne!(response["result"]["isError"], true, "{response}");
            assert_eq!(response["result"]["structuredContent"]["summary"], LOADED);
            assert!(ran(&calls, needed));
        } else {
            assert_eq!(asked, 3, "{response}");
            assert_eq!(response["result"]["isError"], true, "{response}");
            assert!(texts(&response).contains(REFUSAL), "{response}");
            assert!(!ran(&calls, needed));
        }
        client.shutdown().await;
    }
}

/// The first accepted call may still be working when its receipt arrives.
#[tokio::test]
async fn a_receipt_stops_the_chosen_chain_until_its_predecessor_finishes() {
    use unica_execution_contract::invocation::{InvocationStatus, TaskId};
    let id = TaskId::new();
    let (server, calls) = scripted_server(move |arguments| {
        if arguments == &push_call(false) {
            return Ok(CanonicalCallOutcome::Choice {
                refusal: refusal_result(unica_refusal::RefusalCode::InvalidState, REFUSAL),
                choice: Box::new(chain_choice()),
            });
        }
        assert_eq!(
            arguments,
            &push_call(true),
            "the dependent pull must not run"
        );
        Ok(CanonicalCallOutcome::Task(canonical_snapshot(
            id,
            InvocationStatus::Working,
            None,
        )))
    });
    let (mut client, _) = spawn_unica_server(server);
    initialize_with(&mut client, json!({"elicitation":{}})).await;
    let answer = ask_and_answer(
        &mut client,
        json!({"action":"accept","content":{"choice":"both"}}),
    )
    .await;
    assert_eq!(
        answer["result"]["structuredContent"]["data"]["task"]["taskId"],
        id.to_string()
    );
    assert!(texts(&answer).contains("1/2 pending"), "{answer}");
    assert_eq!(calls.lock().unwrap().len(), 2);
    client.shutdown().await;
}

/// A new frontend uses only the daemon receipt and the consuming request's
/// workspace, including when the reader answers a question after reconnect.
#[tokio::test]
async fn a_receipt_question_requires_the_same_workspace_and_exact_task_on_reconnect() {
    use unica_execution::receipt_ledger::{
        receipt_key_digest, request_scope_hash, CoreIdentityDigest, ReceiptKey, RequestIdentity,
    };
    use unica_execution_contract::invocation::{InvocationStatus, TaskId};
    let origin = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let origin_path = origin.path().to_str().unwrap();
    let core: CoreIdentityDigest = "15".repeat(32).parse().unwrap();
    let make_task = |id| {
        let mut refusal = DomainResult::canonical_rejection(
            None,
            unica_refusal::RefusalCode::InvalidState,
            REFUSAL,
        );
        refusal.human_choice = Some(Box::new(choice()));
        let mut snapshot = canonical_snapshot(id, InvocationStatus::Completed, Some(refusal));
        let arguments = unica_execution::invocation::normalized_arguments_hash(&push_call(false));
        let key = ReceiptKey::new(
            snapshot.invocation_id(),
            id,
            RequestIdentity::new(
                core.clone(),
                V5ToolIdentity::Run,
                arguments.clone(),
                request_scope_hash(origin_path).unwrap(),
            ),
        );
        if let V5DaemonTaskSnapshot::Completed {
            choice_request,
            receipt_key_digest: digest,
            ..
        } = &mut snapshot
        {
            *choice_request = Some((V5ToolIdentity::Run, arguments));
            *digest = receipt_key_digest(&key);
        }
        snapshot
    };
    let first = TaskId::new();
    let second = TaskId::new();
    let tasks = [make_task(first), make_task(second)];
    let choices = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let connect = |workspace: &str, handoff: Option<TaskId>| {
        let choices = Arc::clone(&choices);
        let saved = tasks.clone();
        let get: Arc<CanonicalTaskHandler> = Arc::new(move |id, _| {
            Ok(saved
                .iter()
                .find(|item| item.task_id() == id)
                .unwrap()
                .clone())
        });
        let call: Arc<CanonicalCallHandler> = Arc::new(move |tool, args, _, _, _| {
            assert_eq!(tool, V5ToolIdentity::Run);
            assert_eq!(args["op"], "pull");
            choices.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(next) = handoff {
                return Ok(CanonicalCallOutcome::Task(canonical_snapshot(
                    next,
                    InvocationStatus::Completed,
                    Some(DomainResult::success(LOADED)),
                )));
            }
            loaded()
        });
        let mut server = UnicaServer::with_canonical_v13_tasks(call, Arc::clone(&get), get);
        let SurfaceToolRouter::CanonicalV13(router) = &mut server.router else {
            unreachable!()
        };
        router.choice_scope =
            crate::daemon_router::choice_scope_verifier(workspace.to_owned().into(), core.clone());
        spawn_unica_server(server).0
    };
    let read = |id| json!({"name":"unica.task.result","arguments":{"taskId":id,"waitMs":0},"_meta":modern_elicitation_meta()});
    let mut origin_reader = connect(origin_path, None);
    origin_reader
        .send(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":read(first)}))
        .await;
    let asked = origin_reader.receive().await;
    assert_eq!(asked["result"]["resultType"], "input_required", "{asked}");
    origin_reader.shutdown().await;
    let reply_to = |id| {
        let mut params = read(id);
        params["requestState"] = asked["result"]["requestState"].clone();
        params["inputResponses"] =
            json!({human_choice::CHOICE_INPUT_KEY:{"action":"accept","content":{"choice":"pull"}}});
        params
    };
    let mut foreign = connect(other.path().to_str().unwrap(), None);
    foreign
        .send(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":reply_to(first)}))
        .await;
    let refused = foreign.receive().await;
    assert_eq!(
        refused["result"]["structuredContent"]["summary"], REFUSAL,
        "{refused}"
    );
    foreign.shutdown().await;
    let mut reconnected = connect(origin_path, None);
    reconnected
        .send(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":reply_to(second)}))
        .await;
    let fresh = reconnected.receive().await;
    assert_eq!(fresh["result"]["resultType"], "input_required", "{fresh}");
    assert_ne!(
        fresh["result"]["requestState"],
        asked["result"]["requestState"]
    );
    assert_eq!(choices.load(std::sync::atomic::Ordering::SeqCst), 0);
    reconnected
        .send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":reply_to(first)}))
        .await;
    let answer = reconnected.receive().await;
    assert_eq!(
        answer["result"]["structuredContent"]["summary"], LOADED,
        "{answer}"
    );
    assert_eq!(choices.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(answer["result"]["structuredContent"]["data"]
        .get("continuation")
        .is_none());
    reconnected.shutdown().await;

    let next = TaskId::new();
    let mut pending = connect(origin_path, Some(next));
    pending
        .send(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":reply_to(first)}))
        .await;
    let receipt = pending.receive().await;
    let public = &receipt["result"]["structuredContent"];
    assert_eq!(
        public["data"]["continuation"],
        json!({"fromTaskId":first, "toTaskId":next})
    );
    assert_eq!(public["data"]["task"]["taskId"], next.to_string());
    assert_eq!(
        public["next"],
        json!([{"tool":"unica.task.result","args":{"taskId":next,"waitMs":0}}])
    );
    assert_eq!(choices.load(std::sync::atomic::Ordering::SeqCst), 2);
    pending.shutdown().await;
}

// rule: INV.MCP.HUMAN-CHOICE
// rule: INV.WIRE.LOST-SUBMIT-TASK-ID
#[tokio::test]
async fn only_a_confirmed_choice_task_links_its_receipt_to_the_observed_result() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use unica_execution_contract::invocation::{InvocationStatus, TaskId};

    for (status, confirmed, oversized) in [
        (InvocationStatus::Queued, false, false),
        (InvocationStatus::Queued, true, false),
        (InvocationStatus::Completed, true, false),
        (InvocationStatus::Queued, true, true),
    ] {
        let first = TaskId::new();
        let second = TaskId::new();
        let mut refusal = DomainResult::canonical_rejection(
            None,
            unica_refusal::RefusalCode::InvalidState,
            REFUSAL,
        );
        let mut question = choice();
        if oversized {
            // Escaping the arguments in the human-readable choice can exceed the wire budget.
            let n = unica_execution_contract::result_size::MAX_CANONICAL_RESULT_BYTES / 6;
            question.options[0]
                .arguments
                .insert("note".into(), json!("\u{1}".repeat(n)));
        }
        refusal.human_choice = Some(Box::new(question));
        let saved = canonical_snapshot(first, InvocationStatus::Completed, Some(refusal));
        let get: Arc<CanonicalTaskHandler> = Arc::new(move |id, _| {
            assert_eq!(id, first);
            Ok(saved.clone())
        });
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let call: Arc<CanonicalCallHandler> = Arc::new(move |_, args, _, _, _| {
            assert_eq!(args["args"]["force"], true);
            observed.fetch_add(1, Ordering::SeqCst);
            let result =
                (status == InvocationStatus::Completed).then(|| DomainResult::success(LOADED));
            let next = canonical_snapshot(second, status, result);
            Ok(if confirmed {
                CanonicalCallOutcome::Task(next)
            } else {
                CanonicalCallOutcome::ReservedTask(next)
            })
        });
        let (mut client, _) = spawn_unica_server(UnicaServer::with_canonical_v13_tasks(
            call,
            Arc::clone(&get),
            get,
        ));
        initialize_with(&mut client, json!({"elicitation":{}})).await;
        client
            .send(json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"unica.task.result","arguments":{"taskId":first,"waitMs":0}}
            }))
            .await;
        let asked = client.receive().await;
        assert_eq!(asked["method"], "elicitation/create");
        client
            .send(json!({"jsonrpc":"2.0","id":asked["id"],
            "result":{"action":"accept","content":{"choice":"overwrite"}}}))
            .await;
        let answer = client.receive().await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        if oversized {
            assert_eq!(answer["error"]["data"]["code"], "result_too_large");
        } else {
            let public = &answer["result"]["structuredContent"];
            assert_eq!(public["data"]["task"]["taskId"], second.to_string());
            assert_eq!(public["next"][0]["args"]["taskId"], second.to_string());
            if status == InvocationStatus::Completed {
                assert_eq!(public["next"][0]["args"]["waitMs"], 0);
            }
            assert_eq!(
                public["data"].get("continuation").cloned(),
                confirmed.then(|| json!({"fromTaskId":first,"toTaskId":second}))
            );
        }
        client.shutdown().await;
    }
}

/// InputRequired starts by replaying the original call. Even when the new
/// destination would allow a fresh write without a question, that replay
/// must carry the restriction before it reaches the daemon.
#[tokio::test]
async fn confirmation_target_retry_cannot_become_a_new_call() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use unica_refusal::RefusalCode;
    for arguments in [
        json!(pull_call()),
        json!({"op":"infobase.create","args":{},"dryRun":false}),
    ] {
        let writes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&writes);
        let current = Arc::new(Mutex::new(Some("first")));
        let selected = Arc::clone(&current);
        let (server, _) = scripted_server(move |args| {
            let target = *selected.lock().unwrap();
            if let Some(target) = target {
                let key = Some(target.as_bytes());
                if !HumanChoice::is_confirmed_for_target("Replace?", "unica.run", args, key) {
                    return Ok(CanonicalCallOutcome::Choice {
                        refusal: refusal_result(RefusalCode::Cancelled, REFUSAL),
                        choice: Box::new(HumanChoice::confirmation_for_target(
                            "test.replace",
                            "Replace?",
                            "Replace",
                            "loss",
                            "unica.run",
                            args,
                            key,
                        )),
                    });
                }
            } else if HumanChoice::has_target_confirmation(args) {
                return direct_outcome(DomainResult::canonical_rejection(
                    None,
                    RefusalCode::ConcurrentChange,
                    "target changed",
                ));
            }
            counter.fetch_add(1, Ordering::Relaxed);
            loaded()
        });
        let (mut client, _) = spawn_unica_server(server);
        let mut params =
            json!({"name":"unica.run","arguments":arguments,"_meta":modern_elicitation_meta()});
        client
            .send(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params}))
            .await;
        let question = client.receive().await;
        assert_eq!(question["result"]["resultType"], "input_required");
        params["requestState"] = question["result"]["requestState"].clone();
        params["inputResponses"] = json!({human_choice::CHOICE_INPUT_KEY:{"action":"accept","content":{"choice":"confirm"}}});

        *current.lock().unwrap() = None;
        client
            .send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":params}))
            .await;
        let stopped = client.receive().await;
        assert_eq!(writes.load(Ordering::Relaxed), 0);
        assert_eq!(
            stopped["result"]["structuredContent"]["diagnostics"][0]["code"],
            "concurrent_change"
        );
        *current.lock().unwrap() = Some("second");
        client
            .send(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":params}))
            .await;
        let changed = client.receive().await;
        assert_eq!(changed["result"]["resultType"], "input_required");
        assert_ne!(changed["result"]["requestState"], params["requestState"]);
        assert_eq!(writes.load(Ordering::Relaxed), 0);
        *current.lock().unwrap() = Some("first");
        client
            .send(json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":params}))
            .await;
        let confirmed = client.receive().await;
        assert_ne!(confirmed["result"]["isError"], true);
        assert_eq!(writes.load(Ordering::Relaxed), 1);
        client.shutdown().await;
    }
}

/// A retry hint is a restriction, never permission. The normal first call,
/// previews, explicit creation modes and tools other than run remain intact.
#[test]
fn confirmation_target_retry_requires_a_direct_interactive_replay() {
    use human_choice::{
        guard_target_retry,
        ChoiceChannel::{InputRequired, None as NoForms, Request},
    };
    let empty = serde_json::from_value(json!({})).unwrap();
    let decline =
        serde_json::from_value(json!({human_choice::CHOICE_INPUT_KEY:{"action":"decline"}}))
            .unwrap();
    for (channel, name, args, state, responses) in [
        (
            NoForms,
            "unica.run",
            pull_call(),
            Some("stale"),
            Some(&decline),
        ),
        (
            Request,
            "unica.run",
            pull_call(),
            Some("stale"),
            Some(&decline),
        ),
        (InputRequired, "unica.run", pull_call(), None, Some(&empty)),
        (
            InputRequired,
            "unica.task.result",
            pull_call(),
            Some("stale"),
            Some(&decline),
        ),
        (
            InputRequired,
            "unica.run",
            push_call(true),
            Some("stale"),
            None,
        ),
    ] {
        let mut actual = args.clone();
        guard_target_retry(channel, name, &mut actual, state, responses);
        assert_eq!(actual, args);
    }
    for call in [
        json!({"op":"pull","args":{"force":true},"dryRun":true}),
        json!({"op":"pull","args":{},"dryRun":false}),
        json!({"op":"infobase.create","args":{"empty":true},"dryRun":false}),
        json!({"op":"infobase.create","args":{"input":"copy.dt"},"dryRun":false}),
    ] {
        let mut actual = call.as_object().unwrap().clone();
        guard_target_retry(
            InputRequired,
            "unica.run",
            &mut actual,
            Some("stale"),
            Some(&decline),
        );
        assert_eq!(Value::Object(actual), call);
    }
    for (state, responses) in [(Some("foreign"), None), (None, Some(&decline))] {
        let mut actual = pull_call();
        guard_target_retry(InputRequired, "unica.run", &mut actual, state, responses);
        assert!(HumanChoice::has_target_confirmation(&actual));
        assert!(!HumanChoice::is_confirmed_for_target(
            "Replace?",
            "unica.run",
            &actual,
            Some(b"first")
        ));
    }
}
