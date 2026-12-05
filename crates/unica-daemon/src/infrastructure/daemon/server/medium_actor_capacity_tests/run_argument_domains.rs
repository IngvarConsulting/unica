use super::*;
use serde_json::{json, Value};

/// rule: INV.WIRE.ARGUMENT-DOMAIN-REFUSAL
#[test]
fn required_run_enumerations_name_their_values_on_missing_or_invalid_input() {
    let workspace = tempfile::tempdir().unwrap();
    let runtime = bootstrap_runtime();
    for (op, argument, base_args, expected_message) in [
        (
            "launch",
            "clientMode",
            json!({}),
            "launch clientMode must be one of designer, thin, thick, ordinary, web",
        ),
        (
            "download",
            "state",
            json!({"output": "probe.cf"}),
            "download state must be `working` or `database`",
        ),
        (
            "infobase.restore",
            "mode",
            json!({"input": "probe.dt"}),
            "infobase.restore mode must be `create` for an absent infobase or `replace` to discard the data of an existing one",
        ),
        (
            "source.reexport",
            "format",
            json!({"sourceSet": "main"}),
            "source.reexport format must be one of the writable export formats: 2.20, 2.21, 2.22",
        ),
    ] {
        let mut invalid_args = base_args.clone();
        invalid_args[argument] = Value::String("unknown".into());
        for args in [base_args, invalid_args] {
            let result = submit_canonical(
                &runtime,
                workspace.path(),
                ToolIdentity::Run,
                json!({"op": op, "args": args, "dryRun": true}),
            );
            assert!(!result.ok, "{op} {args}: {result:?}");
            assert!(result.data.is_none(), "{op} {args}: {result:?}");
            assert_eq!(result.diagnostics.len(), 1, "{op} {args}: {result:?}");
            let diagnostic = &result.diagnostics[0];
            assert_eq!(diagnostic["code"], "bad_value", "{op} {args}: {result:?}");
            assert_eq!(diagnostic["outcome"], "fixCall", "{op} {args}: {result:?}");
            assert_eq!(diagnostic["message"], expected_message, "{op} {args}: {result:?}");
        }
    }
}
