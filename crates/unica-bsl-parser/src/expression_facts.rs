//! Expression shapes and control-flow alternatives from the module's syntax.
use crate::{
    byte_range, editor::chain_ending_at, symbols::same_name, EditorSymbol, LiteralKind,
    ParsedModule, ReceiverSegment,
};
use bsl_syntax::{SyntaxKind as K, SyntaxNode};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpressionFact {
    pub offset: usize,
    pub value: ExpressionValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExpressionValue {
    Literal(LiteralKind),
    Undefined,
    Null,
    Constructor(String),
    Receiver(Vec<ReceiverSegment>),
    Alternatives(Vec<ExpressionFact>),
    Unknown,
}

/// A positional operand with its statically written string, if any.
#[derive(Debug)]
pub struct CallArgument {
    pub expression: ExpressionFact,
    pub string: Option<String>,
}

fn call_argument(node: SyntaxNode) -> CallArgument {
    let mut tokens = node
        .descendants_with_tokens()
        .filter_map(|part| part.into_token())
        .filter(|token| !token.kind().is_trivia());
    let string = match (tokens.next(), tokens.next()) {
        (Some(token), None) if token.kind() == K::STRING => token
            .text()
            .strip_prefix('"')
            .and_then(|text| text.strip_suffix('"'))
            .map(|text| text.replace("\"\"", "\"")),
        _ => None,
    };
    CallArgument {
        expression: expression(node),
        string,
    }
}

fn child(node: &SyntaxNode, kind: K) -> Option<SyntaxNode> {
    node.children().find(|n| n.kind() == kind)
}

pub(crate) fn expression(mut node: SyntaxNode) -> ExpressionFact {
    while matches!(node.kind(), K::EXPR | K::PAREN_EXPR) {
        let Some(inner) = node.first_child() else {
            break;
        };
        node = inner;
    }
    let offset = usize::from(node.text_range().start());
    ExpressionFact {
        offset,
        value: classify(node),
    }
}

fn classify(node: SyntaxNode) -> ExpressionValue {
    use ExpressionValue::*;
    let direct = node
        .children_with_tokens()
        .filter_map(|el| el.into_token())
        .filter(|t| !t.kind().is_trivia());
    match node.kind() {
        K::LITERAL => match node.first_token().map(|t| t.kind()) {
            Some(K::KW_NULL) => Null,
            Some(K::KW_UNDEFINED) => Undefined,
            Some(K::DATE) => Literal(LiteralKind::Date),
            Some(k) if k.is_boolean_literal() => Literal(LiteralKind::Boolean),
            Some(k) if k.is_number_literal() => Literal(LiteralKind::Number),
            Some(k) if k.is_string_literal() => Literal(LiteralKind::String),
            _ => Unknown,
        },
        K::NEW_EXPR => bsl_syntax::ast_utils::new_expr_type_name_token(&node)
            .map_or(Unknown, |t| Constructor(t.text().to_owned())),
        K::TERNARY_EXPR => {
            let arms: Vec<_> = node
                .children()
                .filter(|n| n.kind() == K::EXPR)
                .skip(1)
                .map(expression)
                .collect();
            if arms.len() == 2 {
                Alternatives(arms)
            } else {
                Unknown
            }
        }
        K::UNARY_EXPR | K::BINARY_EXPR => {
            let Some(op) = direct.map(|t| t.kind()).next() else {
                return Unknown;
            };
            match op {
                K::EQ
                | K::NEQ
                | K::LT
                | K::LE
                | K::GT
                | K::GE
                | K::KW_NOT
                | K::KW_AND
                | K::KW_OR => Literal(LiteralKind::Boolean),
                K::STAR | K::SLASH | K::PERCENT => Literal(LiteralKind::Number),
                K::PLUS | K::MINUS if node.kind() == K::UNARY_EXPR => Literal(LiteralKind::Number),
                K::PLUS | K::MINUS => {
                    let values: Vec<_> = node.children().map(|n| expression(n).value).collect();
                    match values.as_slice() {
                        [Literal(LiteralKind::Number), Literal(LiteralKind::Number)] => {
                            Literal(LiteralKind::Number)
                        }
                        [Literal(LiteralKind::String), _] if op == K::PLUS => {
                            Literal(LiteralKind::String)
                        }
                        [Literal(LiteralKind::Date), Literal(LiteralKind::Number)] => {
                            Literal(LiteralKind::Date)
                        }
                        [Literal(LiteralKind::Date), Literal(LiteralKind::Date)]
                            if op == K::MINUS =>
                        {
                            Literal(LiteralKind::Number)
                        }
                        _ => Unknown,
                    }
                }
                _ => Unknown,
            }
        }
        K::IDENT | K::CALL_EXPR | K::INDEX_EXPR | K::FIELD_EXPR => {
            let last = node
                .descendants_with_tokens()
                .filter_map(|x| x.into_token())
                .filter(|t| !t.kind().is_trivia())
                .last();
            last.and_then(chain_ending_at)
                .filter(|(start, _)| *start == usize::from(node.text_range().start()))
                .map_or(Unknown, |(_, chain)| Receiver(chain))
        }
        _ => Unknown,
    }
}

// None denotes the incoming value. A list with no paths is unreachable.
type Paths = Vec<Option<ExpressionFact>>;

fn merge(paths: &mut Paths, additional: Paths) {
    for value in additional {
        if !paths.contains(&value) {
            paths.push(value);
        }
    }
}

struct Flow<'a> {
    variable: &'a str,
    cursor: usize,
    returns: Paths,
}

impl Flow<'_> {
    fn block(&mut self, block: SyntaxNode, mut paths: Paths) -> Paths {
        for statement in block.children() {
            let range = byte_range(statement.text_range());
            if paths.is_empty() || range.start >= self.cursor {
                break;
            }
            match statement.kind() {
                K::ASSIGN_STMT
                    if range.end <= self.cursor
                        && statement.first_child().is_some_and(|n| {
                            n.kind() == K::IDENT
                                && same_name(n.text().to_string().trim(), self.variable)
                        }) =>
                {
                    paths = vec![Some(child(&statement, K::EXPR).map(expression).unwrap_or(
                        ExpressionFact {
                            offset: range.start,
                            value: ExpressionValue::Unknown,
                        },
                    ))];
                }
                K::RETURN_STMT if range.end <= self.cursor => {
                    self.returns
                        .push(Some(child(&statement, K::EXPR).map(expression).unwrap_or(
                            ExpressionFact {
                                offset: range.start,
                                value: ExpressionValue::Undefined,
                            },
                        )));
                    paths.clear();
                }
                K::RAISE_STMT if range.end <= self.cursor => paths.clear(),
                K::IF_STMT | K::PRE_IF_DIR => {
                    let mut arms = Vec::new();
                    let mut has_else = false;
                    let preprocessor = statement.kind() == K::PRE_IF_DIR;
                    let body_of = |node: &SyntaxNode| {
                        if preprocessor {
                            Some(node.clone())
                        } else {
                            child(node, K::STMT_LIST)
                        }
                    };
                    if let Some(body) = body_of(&statement) {
                        arms.push((range.start, body));
                    }
                    for clause in statement.children().filter(|n| {
                        matches!(
                            n.kind(),
                            K::ELSIF_CLAUSE
                                | K::ELSE_CLAUSE
                                | K::PRE_ELSIF_CLAUSE
                                | K::PRE_ELSE_CLAUSE
                        )
                    }) {
                        has_else |= matches!(clause.kind(), K::ELSE_CLAUSE | K::PRE_ELSE_CLAUSE);
                        if let Some(body) = body_of(&clause) {
                            arms.push((usize::from(clause.text_range().start()), body));
                        }
                    }
                    if range.end > self.cursor {
                        if let Some((_, body)) =
                            arms.into_iter().rev().find(|(at, _)| *at <= self.cursor)
                        {
                            paths = self.block(body, paths);
                        }
                    } else {
                        let mut joined = if has_else { Vec::new() } else { paths.clone() };
                        for (_, body) in arms {
                            merge(&mut joined, self.block(body, paths.clone()));
                        }
                        paths = joined;
                    }
                }
                K::TRY_STMT => {
                    let Some(body) = child(&statement, K::STMT_LIST) else {
                        continue;
                    };
                    let Some(handler) =
                        child(&statement, K::EXCEPT_CLAUSE).and_then(|n| child(&n, K::STMT_LIST))
                    else {
                        paths = self.block(body, paths);
                        continue;
                    };
                    if self.cursor < usize::from(handler.text_range().start()) {
                        paths = self.block(body, paths);
                        continue;
                    }
                    // A call can raise before or after any assignment in the protected body.
                    let mut exceptional = paths.clone();
                    for assignment in body.descendants().filter(|n| n.kind() == K::ASSIGN_STMT) {
                        if assignment.first_child().is_some_and(|n| {
                            n.kind() == K::IDENT
                                && same_name(n.text().to_string().trim(), self.variable)
                        }) {
                            exceptional.push(Some(ExpressionFact {
                                offset: range.start,
                                value: ExpressionValue::Unknown,
                            }));
                            break;
                        }
                    }
                    let mut normal = self.block(body, paths);
                    let handled = self.block(handler, exceptional);
                    if range.end > self.cursor {
                        paths = handled;
                    } else {
                        merge(&mut normal, handled);
                        paths = normal;
                    }
                }
                K::FOR_EACH_STMT | K::FOR_STMT | K::WHILE_STMT => {
                    if let Some(body) = child(&statement, K::STMT_LIST) {
                        let entered = self.block(body, paths.clone());
                        if range.end > self.cursor {
                            paths = entered
                        } else {
                            merge(&mut paths, entered)
                        }
                    }
                }
                _ => {}
            }
        }
        paths
    }
}

impl ParsedModule<'_> {
    /// Arguments of a qualified call beginning at the exact receiver offset.
    pub fn qualified_call_arguments(
        &self,
        offset: usize,
        qualifier: &str,
        method: &str,
    ) -> Option<Vec<CallArgument>> {
        let root = self.parsed.syntax_node();
        let start = u32::try_from(offset).ok()?.into();
        let token = root
            .token_at_offset(start)
            .find(|t| t.text_range().start() == start)?;
        let call = token
            .parent()?
            .ancestors()
            .take_while(|node| node.text_range().start() == start)
            .filter(|node| node.kind() == K::CALL_EXPR)
            .find(|node| {
                node.first_child()
                    .and_then(|callee| crate::editor::callee(&callee))
                    .is_some_and(|(owner, name)| {
                        owner.is_some_and(|owner| same_name(&owner, qualifier))
                            && same_name(name.text(), method)
                    })
            })?;
        let args = child(&call, K::ARG_LIST)?;
        if args
            .last_token()
            .is_none_or(|token| token.kind() != K::R_PAREN)
        {
            return None;
        }
        let values: Vec<_> = args
            .children()
            .filter(|n| n.kind() == K::EXPR)
            .map(call_argument)
            .collect();
        let commas = args
            .children_with_tokens()
            .filter(|part| part.kind() == K::COMMA)
            .count();
        (values.len() == commas + 1).then_some(values)
    }

    /// Alternatives before the cursor, stopping at the containing method's boundary.
    pub fn reaching_values(&self, offset: usize, variable: &str) -> Vec<Option<ExpressionFact>> {
        let root = self
            .enclosing_method(offset)
            .unwrap_or_else(|| self.parsed.syntax_node());
        let mut flow = Flow {
            variable,
            cursor: offset,
            returns: Vec::new(),
        };
        if let Some(body) = child(&root, K::STMT_LIST) {
            flow.block(body, vec![None])
        } else {
            flow.block(root, vec![None])
        }
    }

    /// Reachable explicit returns plus the implicit empty result on fallthrough.
    pub fn return_values(&self, function: &EditorSymbol) -> Vec<Option<ExpressionFact>> {
        let Some(method) = self
            .method_nodes()
            .find(|m| byte_range(m.text_range()) == function.range)
        else {
            return vec![None];
        };
        let Some(body) = child(&method, K::STMT_LIST) else {
            return vec![None];
        };
        let mut flow = Flow {
            variable: "",
            cursor: usize::MAX,
            returns: Vec::new(),
        };
        if !flow.block(body, vec![None]).is_empty() {
            let offset = method
                .children_with_tokens()
                .filter_map(|el| el.into_token())
                .find(|t| t.kind() == K::KW_END_FUNCTION)
                .map(|t| usize::from(t.text_range().start()));
            flow.returns.push(offset.map(|offset| ExpressionFact {
                offset,
                value: ExpressionValue::Undefined,
            }));
        }
        flow.returns
    }

    /// Collection expression for the innermost enclosing loop that binds this name.
    pub fn loop_value(&self, offset: usize, variable: &str) -> Option<ExpressionFact> {
        self.enclosing_method(offset)?
            .descendants()
            .filter(|n| n.kind() == K::FOR_EACH_STMT)
            .filter(|n| {
                n.children_with_tokens()
                    .filter_map(|el| el.into_token())
                    .any(|t| t.kind() == K::IDENT && same_name(t.text(), variable))
            })
            .filter(|n| {
                let token_at = |kind| {
                    n.children_with_tokens()
                        .filter_map(|el| el.into_token())
                        .find(|t| t.kind() == kind)
                };
                token_at(K::KW_DO).is_some_and(|t| usize::from(t.text_range().end()) <= offset)
                    && offset
                        <= token_at(K::KW_END_DO).map_or_else(
                            || usize::from(n.text_range().end()),
                            |t| usize::from(t.text_range().start()),
                        )
            })
            .last()
            .and_then(|n| child(&n, K::EXPR))
            .map(expression)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse;

    #[test]
    fn bare_return_and_reachable_function_end_produce_undefined() {
        let text = "Function F(C)\nIf C Then\nReturn;\nEndIf;\nEndFunction";
        let parsed = parse(text);
        let returned = parsed.return_values(&parsed.editor_symbols()[0]);
        let expected = |marker| {
            Some(ExpressionFact {
                offset: text.find(marker).unwrap(),
                value: ExpressionValue::Undefined,
            })
        };
        assert_eq!(returned, [expected("Return;"), expected("EndFunction")]);
    }

    #[test]
    fn try_and_preprocessor_branches_keep_the_assignment_at_the_cursor() {
        for (open, alternative, close) in [
            ("Try", "Except", "EndTry;"),
            ("#If Client Then", "#Else", "#EndIf"),
        ] {
            let text = format!("Procedure P()\nX = True;\n{open}\nX = 1;\nFirst(X);\n{alternative}\nX = \"s\";\nSecond(X);\n{close}\nBoth(X);\nEndProcedure");
            let parsed = parse(&text);
            let values = |marker| {
                parsed
                    .reaching_values(text.find(marker).unwrap(), "x")
                    .into_iter()
                    .map(|fact| fact.unwrap().value)
                    .collect::<Vec<_>>()
            };
            let number = ExpressionValue::Literal(LiteralKind::Number);
            let string = ExpressionValue::Literal(LiteralKind::String);
            assert_eq!(values("First(").as_slice(), std::slice::from_ref(&number));
            assert_eq!(values("Second(").as_slice(), std::slice::from_ref(&string));
            assert_eq!(values("Both("), [number, string]);
        }
    }

    #[test]
    fn exception_handler_sees_uncertainty_before_it_reassigns_the_value() {
        let text = "Procedure P()\nX = 1;\nTry\nX = Factory();\nWork();\nExcept\nLog(X);\nEndTry;\nEndProcedure";
        let parsed = parse(text);
        let reached = parsed.reaching_values(text.find("Log(").unwrap(), "x");
        assert!(reached
            .iter()
            .flatten()
            .any(|fact| fact.value == ExpressionValue::Unknown));
    }

    #[test]
    fn lookup_of_constructor_arguments_accepts_the_assignment_and_the_rhs() {
        let text = "Procedure P()\nX = New Structure(\"Key\", 10);\nPrint(X);\nEndProcedure";
        let parsed = parse(text);
        let values = parsed.reaching_values(text.find("Print").unwrap(), "x");
        let rhs = values[0].as_ref().unwrap();
        let expected = Some(("Key".to_owned(), vec![Some(LiteralKind::Number)]));
        assert_eq!(parsed.constructor_field_arguments(rhs.offset), expected);
        assert_eq!(
            parsed.constructor_field_arguments(text.find("X =").unwrap()),
            expected
        );
    }

    #[test]
    fn reaching_branches_and_function_returns_preserve_only_live_paths() {
        let text = "Function F(C)\nX = 1;\nIf C Then\nX = New Array;\nElsIf B Then\nReturn 0;\nElse\nX = Factory();\nEndIf;\nReturn X;\nEndFunction";
        let parsed = parse(text);
        let at = text.find("Return X").unwrap();
        let values = parsed.reaching_values(at, "x");
        assert_eq!(values.len(), 2);
        assert!(
            matches!(&values[0].as_ref().unwrap().value, ExpressionValue::Constructor(n) if n == "Array")
        );
        assert!(
            matches!(&values[1].as_ref().unwrap().value, ExpressionValue::Receiver(r) if r.len() == 1 && r[0].call)
        );
        let returned = parsed.return_values(&parsed.editor_symbols()[0]);
        assert_eq!(returned.len(), 2);
        assert!(returned.iter().all(Option::is_some));
    }

    #[test]
    fn missing_else_preserves_incoming_value_and_foreach_keeps_its_collection() {
        let text = "Procedure P(C)\nIf C Then\nX = ?(C, 1 + 2, Null);\nEndIf;\nFor Each V In Factory().Rows Do\nPrint(V);\nEndDo;\nEndProcedure";
        let parsed = parse(text);
        let at = text.find("Print(V)").unwrap();
        let values = parsed.reaching_values(at, "X");
        assert!(values.contains(&None));
        let ExpressionValue::Alternatives(arms) = &values.iter().flatten().next().unwrap().value
        else {
            panic!("expected both ternary arms")
        };
        assert_eq!(arms[0].value, ExpressionValue::Literal(LiteralKind::Number));
        assert_eq!(arms[1].value, ExpressionValue::Null);
        assert!(
            matches!(parsed.loop_value(at, "v").unwrap().value, ExpressionValue::Receiver(r) if r.len()==2 && r[0].call)
        );
        assert!(parsed
            .loop_value(text.find("EndProcedure").unwrap(), "V")
            .is_none());
    }
}
