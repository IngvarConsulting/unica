//! Contextual BSL argument shapes.
use crate::operations::CodeOperation;
use serde_json::{json, Value};
use unica_address::address::{NodeKind, QualifiedAddress};
use unica_operation_contract::{object, text, OperationContract};

fn contract(
    schema: Value,
    target: &'static str,
    effect: &'static str,
    notes: &'static str,
    example_args: Value,
    help: &'static str,
) -> OperationContract {
    OperationContract {
        schema,
        target,
        effect,
        notes,
        example_args,
        help,
        format_validators: &[],
    }
}

impl CodeOperation {
    pub fn contract(self, at: Option<&QualifiedAddress>) -> OperationContract {
        self.contextual_contract(at, false)
    }
    pub(crate) fn contextual_contract(
        self,
        at: Option<&QualifiedAddress>,
        extension: bool,
    ) -> OperationContract {
        let terminal = at.and_then(|at| at.segments().last()).map(|s| s.kind());
        let method = terminal == Some(NodeKind::Method);
        let addressed = method || terminal == Some(NodeKind::Body);
        // The code parser accepts whitespace as source text and as an exact anchor.
        let source = json!({"type":"string","pattern":r"[\s\S]"});
        let mut fields = vec![("at", text(true)), ("text", source.clone())];
        let mut required = vec!["text"];
        if !addressed {
            fields.push((
                "selector",
                object(&[("anchor", source.clone())], &["anchor"]),
            ));
        }
        if self == Self::Insert && (method || !addressed) {
            fields.push((
                "position",
                json!({"type":"string","enum":["before","after"]}),
            ));
        }
        if self == Self::Insert && method {
            required.push("position");
        }
        if self == Self::Replace {
            fields.push(("ifRev", json!({
                "type":"string",
                "pattern":crate::input::MODULE_TEXT_REVISION_PATTERN,
                "minLength":crate::input::MODULE_TEXT_REVISION_HEX_LEN,
                "maxLength":crate::input::MODULE_TEXT_REVISION_HEX_LEN,
                "description":"Revision of the full module text from view or workspace/textDocumentContent. A changed module refuses the plan with conflict."
            })));
            if !addressed {
                required.push("selector");
            }
        }
        let mut schema = object(&fields, &required);
        if self == Self::Insert && !addressed {
            schema["anyOf"] = json!([
                {"required":["selector","position"]},
                {"not":{"anyOf":[{"required":["selector"]},{"required":["position"]}]}}
            ]);
        }
        if self == Self::Replace && extension && terminal == Some(NodeKind::Body) {
            let rev = schema["properties"]["ifRev"].clone();
            if at.is_some_and(|address|matches!(address.segments(),[..,method,_] if method.kind()==NodeKind::Method && method.name().is_some())) {
                schema["properties"]["control"]=object(&[
                    ("from",text(true)),("ifBaseRev",rev.clone()),("ifControlRev",rev),("resolve",json!({"type":"boolean"}))
                ],&["from","ifBaseRev","ifControlRev"]);
                schema["properties"]["text"]=json!({"type":"string"});
            } else {
                let mut document_revision=rev;
                document_revision["description"]=json!("Revision of module ChangeControl for this exact extension draft and the saved base.");
                schema["properties"]["control"]=object(&[("ifControlRev",document_revision)],&["ifControlRev"]);
            }
            schema["anyOf"] = json!([
                {"required":["control","ifRev"]},
                {"not":{"required":["control"]},"properties":{"text":source}}
            ]);
        }
        let example = match (self, method, addressed) {
            (Self::Insert, true, _) => json!({"text":"// inserted\n","position":"after"}),
            (Self::Replace, _, false) => {
                json!({"text":"// replacement\n","selector":{"anchor":"// existing anchor"}})
            }
            _ => json!({"text":"// sample\n"}),
        };
        contract(schema, self.applicability().shape(), "Insert or replace BSL source at the addressed module or projection.", "Module insertion without selector appends at the tail; an exact unique anchor inside one existing method requires before/after. Method insertion requires before/after. Addressed Body/Method replacement has no selector. Send the full text read from Method.Body, including any closing comment, to that same Body address. Method.Body does not support insertion. Example anchors are templates: read the existing text before use. An args.at override changes the target; read Can at that target to obtain its contextual schema.", example, "skills/code-patch/SKILL.md")
    }
}
