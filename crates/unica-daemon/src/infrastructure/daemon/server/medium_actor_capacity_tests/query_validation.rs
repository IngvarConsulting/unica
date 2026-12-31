use super::*;
use serde_json::json;
use std::fs;

const MODULE: &str = "main:CommonModule.Handlers";
const BODY: &str = "main:CommonModule.Handlers.Body";
const SOURCE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/analyzer/query-validation/Module.bsl"
));

#[test]
fn text_edits_name_only_syntax_on_preview_publish_and_replay() {
    let workspace = scheduled_handler_workspace("CONFIGURATION", "");
    let root = workspace.path();
    let module = root.join("src/CommonModules/Handlers/Ext/Module.bsl");
    let runtime = V5CanonicalInvocationRuntime::new(canonical_v13_service(), Arc::new(TokioClock));
    let apply = |args| submit_canonical(&runtime, root, ToolIdentity::Apply, args);
    let insert = SOURCE.trim_start_matches('\u{feff}');
    let replacement = "Procedure Run() Export\nEndProcedure\n";

    // A parseable query can still fail static diagnostics. The second plan
    // also edits a property, so the qualifier must apply to BSL text alone.
    for (ops, expected) in [
        (json!([{"op":"code.insert","args":{"text":insert}}]), insert),
        (
            json!([
                {"op":"props.set","args":{"values":{"ClientOrdinaryApplication":true}}},
                {"op":"code.replace","args":{"at":BODY,"text":replacement}}
            ]),
            replacement,
        ),
    ] {
        let before = fs::read(&module).unwrap();
        let preview = apply(json!({"at":MODULE,"ops":ops}));
        assert!(preview.ok, "the plan must admit parseable text");
        assert_eq!(fs::read(&module).unwrap(), before);
        let data = preview.data.unwrap();
        assert_eq!(data["mode"], "preview");
        let token = json!({"executionToken":data["executionToken"]});
        let published = apply(token.clone());
        assert!(published.ok, "the text must be published");
        assert_eq!(published.data.as_ref().unwrap()["mode"], "published");
        let replay = apply(token);
        assert!(replay.ok && replay.summary == published.summary);
        let saved = fs::read_to_string(&module).unwrap();
        assert_eq!(
            saved
                .trim_start_matches('\u{feff}')
                .trim()
                .replace("\r\n", "\n"),
            expected.trim().replace("\r\n", "\n")
        );
        assert!(preview.summary.contains("without publication"));
        assert!(published.summary.contains("published atomically"));
        for result in [preview.summary, published.summary] {
            assert!(
                result.contains("BSL syntax only"),
                "state the limit of the text check"
            );
        }
    }
}

/// rule: INV.SOURCE.CODE-TEXT-SYNTAX-ERRORS
#[test]
fn unrelated_plans_and_rejected_text_do_not_claim_a_successful_bsl_check() {
    let workspace = scheduled_handler_workspace("CONFIGURATION", "Procedure Run()\nEndProcedure\n");
    let root = workspace.path();
    let module = root.join("src/CommonModules/Handlers/Ext/Module.bsl");
    let before = fs::read(&module).unwrap();
    let runtime = V5CanonicalInvocationRuntime::new(canonical_v13_service(), Arc::new(TokioClock));
    let apply = |args| submit_canonical(&runtime, root, ToolIdentity::Apply, args);

    let invalid = apply(
        json!({"at":MODULE,"ops":[{"op":"code.insert","args":{"text":"Procedure Broken("}}]}),
    );
    assert!(!invalid.ok);
    assert_eq!(invalid.diagnostics[0]["code"], "bad_value");
    assert!(!invalid.summary.contains("BSL syntax only"));

    let plan = apply(
        json!({"at":MODULE,"ops":[{"op":"props.set","args":{"values":{"ClientOrdinaryApplication":true}}}]}),
    );
    assert!(plan.ok && !plan.summary.contains("BSL"));
    let published = apply(json!({"executionToken":plan.data.unwrap()["executionToken"]}));
    assert!(published.ok && !published.summary.contains("BSL"));
    assert_eq!(fs::read(&module).unwrap(), before);

    let method = submit_canonical(
        &runtime,
        root,
        ToolIdentity::Check,
        json!({"at":"main:CommonModule.Handlers.Method.Run"}),
    );
    assert!(method.ok && !method.summary.contains("BSL"));
    assert_eq!(method.data.unwrap()["status"], "readable");
}
