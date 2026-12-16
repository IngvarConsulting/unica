use super::*;
use serde_json::json;
use unica_execution_contract::invocation::DomainResult;

const GROUP: &str = r#"<UsualGroup name="Target" id="1"><ExtendedTooltip name="GroupTip" id="2"/><ChildItems><InputField name="Field" id="3"><ContextMenu name="FieldMenu" id="4"/><ExtendedTooltip name="FieldTip" id="5"/></InputField></ChildItems></UsualGroup>"#;
const NEIGHBOR: &str = r#"<InputField name="Target2" id="6"><ContextMenu name="NeighborMenu" id="7"/><ExtendedTooltip name="NeighborTip" id="8"/></InputField>"#;

struct Form {
    workspace: tempfile::TempDir,
    source: PathBuf,
    runtime: V5CanonicalInvocationRuntime,
}

impl Form {
    fn new(extra: &str, base: &str) -> Self {
        let workspace = order_workspace();
        let form = Self {
            source: workspace.path().join("src"),
            workspace,
            runtime: V5CanonicalInvocationRuntime::new(
                Arc::new(
                    crate::infrastructure::daemon::v13_service::CanonicalV13ReadService::default(),
                ),
                Arc::new(TokioClock),
            ),
        };
        let plan = form.apply(json!({"at":"main:Document.Order","ops":[{"op":"form.add","args":{"items":[{"name":"Main","type":"ObjectForm"}]}}]}));
        form.publish(plan);
        let xml = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" version="2.20">
    <AutoCommandBar name="FormCommandBar" id="-1"/>
    <ChildItems>{NEIGHBOR}<!-- граница -->{GROUP}{extra}</ChildItems>
    <Attributes/><Commands/>{base}
</Form>
"#
        );
        std::fs::write(form.path(), format!("\u{feff}{xml}").replace('\n', "\r\n")).unwrap();
        form
    }

    fn path(&self) -> PathBuf {
        self.source.join("Documents/Order/Forms/Main/Ext/Form.xml")
    }

    fn apply(&self, args: serde_json::Value) -> DomainResult {
        let root = self.workspace.path().canonicalize().unwrap();
        let request =
            InvocationRequest::new(ToolIdentity::Apply, args, root.to_string_lossy(), 7_000)
                .unwrap();
        direct_v5(&self.runtime, request).unwrap()
    }

    fn publish(&self, plan: DomainResult) {
        assert!(plan.ok, "{plan:?}");
        let data = plan.data.unwrap();
        assert!(data["executionToken"].is_string());
        let result = self.apply(json!({"executionToken":data["executionToken"]}));
        assert!(result.ok, "{result:?}");
        assert_eq!(result.data.unwrap()["planHash"], data["planHash"]);
    }

    fn preview(&self, name: &str) -> DomainResult {
        let before = unica_workspace::test_support::tree_snapshot(&self.source);
        let result = self.apply(json!({"at":format!("main:Document.Order.Form.Main.Item.{name}"),"ops":[{"op":"item.remove"}]}));
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&self.source),
            before
        );
        result
    }

    fn refuses(&self, name: &str, reasons: &[&str]) {
        let result = self.preview(name);
        assert!(!result.ok, "{result:?}");
        assert!(result
            .data
            .as_ref()
            .is_none_or(|data| data.get("executionToken").is_none()));
        for reason in reasons {
            assert!(
                result.summary.contains(reason) || result.diagnostics[0]["code"] == *reason,
                "{reason}: {result:?}"
            );
        }
    }
}

/// rule: INV.SOURCE.FORM-ELEMENT-REMOVAL-TARGET
#[test]
fn removal_preserves_bytes_around_the_subtree_and_rejects_a_repeat() {
    let form = Form::new("", "");
    let before = std::fs::read_to_string(form.path()).unwrap();
    form.refuses(
        " Target",
        &["bad_value", "invalid application name", " Target"],
    );
    form.publish(form.preview("Target"));
    assert_eq!(
        std::fs::read(form.path()).unwrap(),
        before.replace(GROUP, "").as_bytes()
    );
    form.refuses("Target", &["not_found"]);
}

/// rule: INV.SOURCE.FORM-ELEMENT-REMOVAL-TARGET
#[test]
fn removal_excludes_base_items_and_companions() {
    let form = Form::new(
        "",
        r#"<BaseForm version="2.20"><ChildItems><InputField name="Inherited" id="10"/></ChildItems></BaseForm>"#,
    );
    form.refuses("Inherited", &["not_found"]);
    form.refuses("FieldMenu", &["bad_value", "does not apply", "FieldMenu"]);
    form.refuses("FieldTip", &["not_found"]);
}

/// rule: INV.SOURCE.FORM-ELEMENT-REMOVAL-REFERENCES
#[test]
fn removal_refuses_surviving_references_to_a_child() {
    for reference in [
        "<DataPath>Items.Field.CurrentData.Value</DataPath>",
        "<CommandName>Form.Item.Field.StandardCommand.Add</CommandName>",
        "<AdditionSource><Item>Field</Item></AdditionSource>",
    ] {
        let form = Form::new(
            &format!(r#"<Button name="Keep" id="9">{reference}</Button>"#),
            "",
        );
        form.refuses(
            "Target",
            &["FORM_EDIT_REMOVE_SURVIVING_REFERENCE", "Field", "Keep"],
        );
    }
}

/// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
#[test]
fn removal_preview_validates_the_remaining_form() {
    let form = Form::new(r#"<InputField name="AlreadyInvalid" id="9"/>"#, "");
    form.refuses("Target", &["AlreadyInvalid", "missing companion"]);
}
