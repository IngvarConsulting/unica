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
        let terminal = at.and_then(|at| at.segments().last()).map(|s| s.kind());
        let method = terminal == Some(NodeKind::Method);
        let addressed = method || terminal == Some(NodeKind::Body);
        // The code parser accepts whitespace as source text and as an exact anchor.
        let source = json!({"type":"string","pattern":r"[\s\S]"});
        let mut fields = vec![("at", text(true)), ("text", source.clone())];
        let mut required = vec!["text"];
        let module_insert = self == Self::Insert && !addressed;
        if !addressed {
            let anchor = object(&[("anchor", source)], &["anchor"]);
            let selector = if module_insert {
                let region = object(
                    &[
                        ("at", text(true)),
                        ("edge", json!({"type":"string","enum":["start","end"]})),
                    ],
                    &["at", "edge"],
                );
                json!({"type":"object","anyOf":[anchor, object(&[("region", region)], &["region"])]})
            } else {
                anchor
            };
            fields.push(("selector", selector));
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
        if module_insert {
            schema["anyOf"] = json!([
                {"required":["selector","position"], "properties":{"selector":{"required":["anchor"]}}},
                {"required":["selector"], "properties":{"selector":{"required":["region"]}}, "not":{"required":["position"]}},
                {"not":{"anyOf":[{"required":["selector"]},{"required":["position"]}]}}
            ]);
        }
        let example = match (self, method, addressed) {
            (Self::Insert, true, _) => json!({"text":"// inserted\n","position":"after"}),
            (Self::Replace, _, false) => {
                json!({"text":"// replacement\n","selector":{"anchor":"// existing anchor"}})
            }
            _ => json!({"text":"// sample\n"}),
        };
        contract(schema, self.applicability().shape(), "Insert or replace BSL source at the addressed module or projection.", "Module insertion without selector appends at the tail. An exact unique anchor inside one method requires before/after. To insert inside a named region, pass its full logical address in selector.region.at and use selector.region.edge: start or end. Method insertion requires before/after. Addressed Body/Method replacement has no selector. Method.Body does not support insertion. Example anchors are templates: read the existing text before use. An args.at override changes the target; read Can at that target to obtain its contextual schema.", example, "skills/code-patch/SKILL.md")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_module_insert_publishes_the_region_selector() {
        let module = QualifiedAddress::parse("main:CommonModule.Sample").unwrap();
        let body = QualifiedAddress::parse("main:CommonModule.Sample.Body").unwrap();
        let insert = CodeOperation::Insert.contract(Some(&module));
        let region = json!({"at":"main:CommonModule.Sample.Region.Api","edge":"start"});

        for args in [
            json!({"text":"// add"}),
            json!({"text":"// add","selector":{"anchor":"// existing"},"position":"after"}),
            json!({"text":"// add","selector":{"region":region}}),
        ] {
            assert!(insert.normalize(&args, "args").is_ok(), "{args}");
        }
        for args in [
            json!({"text":"// add","selector":{"anchor":"// existing"}}),
            json!({"text":"// add","selector":{"region":region},"position":"before"}),
            json!({"text":"// add","selector":{"anchor":"// existing","region":region}}),
            json!({"text":"// add","selector":{"region":{"at":region["at"]}}}),
            json!({"text":"// add","selector":{"region":{"at":region["at"],"edge":"before"}}}),
            json!({"text":"// add","selector":{"region":{"at":region["at"],"edge":"end","extra":true}}}),
        ] {
            assert!(insert.normalize(&args, "args").is_err(), "{args}");
        }
        let region_args = json!({"text":"// add","selector":{"region":region}});
        for contract in [
            CodeOperation::Insert.contract(Some(&body)),
            CodeOperation::Replace.contract(Some(&module)),
        ] {
            assert!(contract.normalize(&region_args, "args").is_err());
        }
    }
}
