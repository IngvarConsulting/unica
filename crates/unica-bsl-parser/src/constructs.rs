use crate::ParsedModule;
use bsl_syntax::{SyntaxKind as K, SyntaxNode, SyntaxToken};
use std::ops::Range;

#[derive(Default)]
pub struct ConstructPosition {
    pub expected: Vec<&'static str>,
    pub blocks: Vec<(&'static str, String)>,
    pub directive: bool,
    pub labels: Vec<String>,
    pub expression: bool,
    pub conditional_header: Option<ConditionalHeader>,
    /// The collection name at the start of the source expression in a For Each header.
    pub iteration_source: bool,
}

pub struct ConditionalHeader {
    pub indent: String,
    pub insert_closer: bool,
}

/// Syntax facts for signs inserted at the cursor without replacing a token.
#[derive(Debug, Default)]
pub struct SignPosition {
    pub terminates_statement: bool,
    pub compares_condition: bool,
    /// Receiver and its start offset, before any new index.
    pub index_receiver: Option<(usize, Vec<crate::ReceiverSegment>)>,
}

fn is_comparison(kind: K) -> bool {
    matches!(kind, K::EQ | K::NEQ | K::LT | K::GT | K::LE | K::GE)
}

fn ends_statement(node: &SyntaxNode, last: &SyntaxToken) -> bool {
    let Some(end) = node.last_token() else {
        return false;
    };
    if &end != last {
        return false;
    }
    match node.kind() {
        K::ASSIGN_STMT | K::EXECUTE_STMT | K::ADD_HANDLER_STMT | K::REMOVE_HANDLER_STMT => {
            ends_expression(last.kind())
        }
        K::CALL_STMT => last.kind() == K::R_PAREN,
        K::VAR_DEF => matches!(last.kind(), K::IDENT | K::KW_EXPORT),
        K::RETURN_STMT => last.kind() == K::KW_RETURN || ends_expression(last.kind()),
        K::RAISE_STMT => last.kind() == K::KW_RAISE || ends_expression(last.kind()),
        K::BREAK_STMT | K::CONTINUE_STMT | K::GOTO_STMT => true,
        K::IF_STMT => last.kind() == K::KW_END_IF,
        K::WHILE_STMT | K::FOR_STMT | K::FOR_EACH_STMT => last.kind() == K::KW_END_DO,
        K::TRY_STMT => last.kind() == K::KW_END_TRY,
        _ => false,
    }
}

fn closes_operand(node: &SyntaxNode, last: &SyntaxToken) -> bool {
    let closing = match node.kind() {
        K::ARG_LIST | K::PAREN_EXPR => K::R_PAREN,
        K::INDEX_EXPR => K::R_BRACKET,
        _ => return true,
    };
    node.children_with_tokens()
        .any(|child| child.kind() == closing && child.into_token().as_ref() == Some(last))
}

fn condition_operand(last: &SyntaxToken) -> bool {
    let Some(parent) = last.parent() else {
        return false;
    };
    let mut inside_parentheses = false;
    for node in parent.ancestors() {
        match node.kind() {
            K::ARG_LIST | K::INDEX_EXPR if !closes_operand(&node, last) => {
                return false;
            }
            K::BINARY_EXPR if !inside_parentheses => {
                if node
                    .children_with_tokens()
                    .any(|child| is_comparison(child.kind()))
                {
                    return false;
                }
            }
            K::PAREN_EXPR if !closes_operand(&node, last) => {
                inside_parentheses = true;
            }
            K::EXPR
                if node.parent().is_some_and(|n| {
                    matches!(n.kind(), K::IF_STMT | K::ELSIF_CLAUSE | K::WHILE_STMT)
                }) =>
            {
                return true
            }
            _ => {}
        }
    }
    false
}

fn ends_expression(kind: K) -> bool {
    matches!(
        kind,
        K::IDENT
            | K::FLOAT
            | K::DECIMAL
            | K::STRING
            | K::STRING_TAIL
            | K::DATE
            | K::KW_TRUE
            | K::KW_FALSE
            | K::KW_NULL
            | K::KW_UNDEFINED
            | K::R_PAREN
            | K::R_BRACKET
    )
}

fn if_closer(node: &SyntaxNode) -> Option<SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|part| part.into_token())
        .find(|token| token.kind() == K::KW_END_IF)
}

fn conditional_header(source: &str, node: &SyntaxNode, start: usize) -> ConditionalHeader {
    let indent = opener_indent(source, node);
    // Recovery can bind an outer branch or closer to an unfinished inner header.
    let belongs_to_outer = |part_indent: &str| {
        part_indent != indent
            && indent.starts_with(part_indent)
            && node.ancestors().skip(1).any(|outer| {
                outer.kind() == K::IF_STMT
                    && opener_indent(source, &outer) == part_indent
                    && if_closer(&outer).is_none()
            })
    };
    let has_closer = if_closer(node).is_some_and(|closer| {
        !belongs_to_outer(line_indent(
            source,
            usize::from(closer.text_range().start()),
        ))
    });
    let has_following_branch = node.children().any(|branch| {
        matches!(branch.kind(), K::ELSIF_CLAUSE | K::ELSE_CLAUSE)
            && usize::from(branch.text_range().start()) > start
            && !belongs_to_outer(opener_indent(source, &branch))
    });
    ConditionalHeader {
        indent: indent.to_owned(),
        insert_closer: !has_closer && !has_following_branch,
    }
}

fn opener_indent<'a>(source: &'a str, node: &SyntaxNode) -> &'a str {
    line_indent(source, usize::from(node.text_range().start()))
}

fn line_indent(source: &str, at: usize) -> &str {
    let line = source[..at].rsplit('\n').next().unwrap_or("");
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

impl ParsedModule<'_> {
    /// Finds valid sign continuations using tokens on both sides of the cursor.
    /// The caller has already excluded positions in comments and strings.
    pub fn sign_position(&self, offset: usize) -> SignPosition {
        let mut result = SignPosition::default();
        let Some(byte) = u32::try_from(offset).ok().and_then(|at| at.checked_sub(1)) else {
            return result;
        };
        let root = self.parsed.syntax_node();
        let Some(token) = root
            .token_at_offset(byte.into())
            .find(|t| t.text_range().end() > byte.into())
        else {
            return result;
        };
        let Some(last) = std::iter::successors(Some(token), SyntaxToken::prev_token)
            .find(|t| !t.kind().is_trivia())
        else {
            return result;
        };
        let end = usize::from(last.text_range().end());
        if end > offset
            || !self.source[end..offset]
                .chars()
                .all(|c| matches!(c, ' ' | '\t'))
        {
            return result;
        }
        let next = std::iter::successors(last.next_token(), SyntaxToken::next_token)
            .find(|t| !t.kind().is_trivia())
            .map(|t| t.kind());
        let Some(parent) = last.parent() else {
            return result;
        };
        result.terminates_statement = next != Some(K::SEMICOLON)
            && parent
                .ancestors()
                .take_while(|node| closes_operand(node, &last))
                .any(|node| {
                    ends_statement(&node, &last)
                        && !node.descendants().any(|child| child.kind() == K::ERROR)
                });
        if ends_expression(last.kind()) {
            result.compares_condition = !next.is_some_and(|kind| {
                is_comparison(kind)
                    || matches!(
                        kind,
                        K::DOT
                            | K::L_PAREN
                            | K::L_BRACKET
                            | K::PLUS
                            | K::MINUS
                            | K::STAR
                            | K::SLASH
                            | K::PERCENT
                    )
            }) && condition_operand(&last);
            if next != Some(K::L_BRACKET) && parent.ancestors().any(|node| node.kind() == K::EXPR) {
                result.index_receiver = crate::editor::chain_ending_at(last);
            }
        }
        result
    }

    /// Range of a language keyword at the cursor, excluding names used after a dot.
    pub fn keyword_at(&self, offset: usize) -> Option<Range<usize>> {
        let root = self.parsed.syntax_node();
        let offset = u32::try_from(offset).ok()?.into();
        let token = root.token_at_offset(offset).find(|token| {
            token.kind().is_keyword()
                && !token
                    .parent()
                    .is_some_and(|parent| parent.kind() == K::FIELD_EXPR)
        })?;
        Some(crate::byte_range(token.text_range()))
    }

    /// Grammar continuations before the identifier being replaced. Uses the original
    /// tokens so an incomplete identifier need not parse as its intended keyword.
    pub fn construct_position(&self, prefix: Range<usize>) -> ConstructPosition {
        let mut result = ConstructPosition::default();
        let before = &self.source[..prefix.start];
        let line = before.rsplit('\n').next().unwrap_or("");
        if line.trim() == "#" {
            result.directive = true;
            result.expected.extend(["#If", "#Region"]);
            return result;
        }
        let root = self.parsed.syntax_node();
        let Ok(at) = u32::try_from(prefix.start) else {
            return result;
        };
        // A recovered expression can contain an empty error node. Walking by byte
        // boundary crosses it even when the tree has no previous token there.
        let token_before = |end: u32| {
            end.checked_sub(1).and_then(|byte| {
                root.token_at_offset(byte.into())
                    .find(|t| t.text_range().end() > byte.into())
            })
        };
        let mut backwards = std::iter::successors(token_before(at), |token| {
            token_before(u32::from(token.text_range().start()))
        })
        .filter(|token| !token.kind().is_trivia() && token.text_range().end() <= at.into());
        let previous = backwards.next();
        let prev = previous.as_ref().map(SyntaxToken::kind);
        let method = self.enclosing_method(prefix.start).filter(|m| {
            m.children_with_tokens().any(|t| {
                matches!(t.kind(), K::KW_PROCEDURE | K::KW_FUNCTION)
                    && usize::from(t.text_range().start()) < prefix.start
            })
        });
        let asynchronous = method
            .as_ref()
            .is_some_and(|m| m.children_with_tokens().any(|t| t.kind() == K::KW_ASYNC));
        if prev == Some(K::KW_GOTO)
            || (prev == Some(K::TILDE)
                && backwards
                    .clone()
                    .next()
                    .is_some_and(|t| t.kind() == K::KW_GOTO))
        {
            if let Some(method) = method {
                for label in method.descendants().filter(|n| n.kind() == K::LABEL_STMT) {
                    if let Some(name) = label
                        .children_with_tokens()
                        .filter_map(|n| n.into_token())
                        .find(|t| !t.kind().is_trivia() && !matches!(t.kind(), K::TILDE | K::COLON))
                    {
                        result.labels.push(name.text().to_owned());
                    }
                }
            }
            return result;
        }
        let body = method.is_some();
        // Delimit the unfinished header, including expressions split across lines.
        let mut header = Vec::new();
        let mut header_start = None;
        let mut nesting = 0i32;
        for token in previous.clone().into_iter().chain(backwards) {
            let k = token.kind();
            if matches!(
                k,
                K::SEMICOLON
                    | K::KW_DO
                    | K::KW_THEN
                    | K::KW_ELSE
                    | K::KW_TRY
                    | K::KW_EXCEPT
                    | K::KW_END_DO
                    | K::KW_END_IF
                    | K::KW_END_TRY
                    | K::KW_END_PROCEDURE
                    | K::KW_END_FUNCTION
            ) {
                break;
            }
            if matches!(k, K::R_PAREN | K::R_BRACKET) {
                nesting += 1;
            }
            if matches!(k, K::L_PAREN | K::L_BRACKET) {
                nesting -= 1;
            }
            header.push(k);
            if matches!(
                k,
                K::KW_IF
                    | K::KW_ELSIF
                    | K::KW_WHILE
                    | K::KW_FOR
                    | K::KW_PROCEDURE
                    | K::KW_FUNCTION
                    | K::KW_VAR
            ) {
                header_start = matches!(k, K::KW_IF | K::KW_ELSIF).then_some(token);
                break;
            }
        }
        let first = header.last().copied();
        let end = prev.is_some_and(ends_expression) && nesting == 0;
        let mut operand = false;
        match first {
            Some(K::KW_IF | K::KW_ELSIF | K::KW_WHILE) => {
                if end {
                    result.conditional_header = header_start.and_then(|token| {
                        let owner = token
                            .parent()?
                            .ancestors()
                            .find(|node| node.kind() == K::IF_STMT)?;
                        Some(conditional_header(
                            self.source,
                            &owner,
                            usize::from(token.text_range().start()),
                        ))
                    });
                    result.expected.extend([
                        if first == Some(K::KW_WHILE) {
                            "Do"
                        } else {
                            "Then"
                        },
                        "And",
                        "Or",
                    ]);
                } else if prev.is_some_and(ends_expression) {
                    result.expected.extend(["And", "Or"]);
                } else {
                    operand = true;
                }
            }
            Some(K::KW_FOR) => {
                result.iteration_source = matches!(
                    header.as_slice(),
                    [K::KW_IN, K::IDENT, K::KW_EACH, K::KW_FOR]
                );
                if prev == Some(K::KW_FOR) {
                    result.expected.push("Each");
                } else if header.contains(&K::KW_EACH) && !header.contains(&K::KW_IN) {
                    if prev == Some(K::IDENT) {
                        result.expected.push("In");
                    }
                } else if header.contains(&K::KW_IN) || header.contains(&K::KW_TO) {
                    if end {
                        result.expected.push("Do");
                    } else {
                        operand = true;
                    }
                } else if header.contains(&K::EQ) {
                    if end {
                        result.expected.push("To");
                    } else {
                        operand = true;
                    }
                }
            }
            Some(K::KW_FUNCTION | K::KW_PROCEDURE) if nesting < 0 => {
                if matches!(prev, Some(K::L_PAREN | K::COMMA)) {
                    result.expected.push("Val");
                } else if prev == Some(K::EQ) {
                    operand = true;
                }
            }
            _ if prev == Some(K::KW_ASYNC) => result.expected.extend(["Procedure", "Function"]),
            _ if prev == Some(K::R_PAREN)
                && !line.trim().is_empty()
                && matches!(first, Some(K::KW_FUNCTION | K::KW_PROCEDURE))
                && previous
                    .as_ref()
                    .and_then(|t| t.parent())
                    .is_some_and(|n| n.kind() == K::PARAM_LIST) =>
            {
                result.expected.push("Export")
            }
            _ if first == Some(K::KW_VAR) && prev == Some(K::IDENT) && !body => {
                result.expected.push("Export")
            }
            _ if matches!(
                prev,
                Some(
                    K::EQ
                        | K::PLUS
                        | K::MINUS
                        | K::STAR
                        | K::SLASH
                        | K::PERCENT
                        | K::LT
                        | K::GT
                        | K::LE
                        | K::GE
                        | K::NEQ
                        | K::KW_AND
                        | K::KW_OR
                        | K::KW_NOT
                        | K::L_PAREN
                        | K::L_BRACKET
                        | K::COMMA
                        | K::KW_RETURN
                        | K::KW_RAISE
                        | K::KW_AWAIT
                )
            ) =>
            {
                operand = true
            }
            _ if line.trim().is_empty()
                || matches!(
                    prev,
                    Some(
                        K::SEMICOLON
                            | K::KW_THEN
                            | K::KW_DO
                            | K::KW_ELSE
                            | K::KW_TRY
                            | K::KW_EXCEPT
                            | K::COLON
                    )
                ) =>
            {
                if !body {
                    result.expected.extend(["Procedure", "Function", "Async"]);
                }
                result.expected.extend([
                    "If",
                    "For",
                    "While",
                    "Try",
                    "Raise",
                    "Execute",
                    "AddHandler",
                    "RemoveHandler",
                    "Goto",
                ]);
                if crate::outline::variable_declaration_allowed(&root, prefix.start, method.clone())
                {
                    result.expected.push("Var");
                }
                if body {
                    result.expected.push("Return");
                }
                if asynchronous {
                    result.expected.push("Await");
                }
                let mut in_loop = false;
                if let Some(token) = previous {
                    for node in token.parent().into_iter().flat_map(|n| n.ancestors()) {
                        let (close, end_kind) = match node.kind() {
                            K::IF_STMT => ("EndIf", K::KW_END_IF),
                            K::FOR_STMT | K::FOR_EACH_STMT | K::WHILE_STMT => {
                                ("EndDo", K::KW_END_DO)
                            }
                            K::TRY_STMT => ("EndTry", K::KW_END_TRY),
                            K::FUNCTION_DEF => ("EndFunction", K::KW_END_FUNCTION),
                            K::PROCEDURE_DEF => ("EndProcedure", K::KW_END_PROCEDURE),
                            _ => continue,
                        };
                        let started = |kind| {
                            node.children_with_tokens().any(|t| {
                                t.kind() == kind
                                    && usize::from(t.text_range().start()) < prefix.start
                            })
                        };
                        if started(end_kind) {
                            continue;
                        }
                        in_loop |= close == "EndDo" && started(K::KW_DO);
                        if !result.blocks.is_empty() {
                            continue;
                        }
                        let indent = opener_indent(self.source, &node);
                        if close == "EndIf" && !started(K::ELSE_CLAUSE) {
                            result.blocks.extend([
                                ("ElsIf", indent.to_owned()),
                                ("Else", indent.to_owned()),
                            ]);
                        }
                        if close == "EndTry" && !started(K::KW_EXCEPT) {
                            result.blocks.push(("Except", indent.to_owned()));
                        } else {
                            result.blocks.push((close, indent.to_owned()));
                        }
                    }
                }
                if in_loop {
                    result.expected.extend(["Continue", "Break"]);
                }
            }
            _ if end => result.expected.extend(["And", "Or"]),
            _ => {}
        }
        if operand {
            result.expression = true;
            result
                .expected
                .extend(["Not", "New", "True", "False", "Undefined", "Null"]);
            if asynchronous {
                result.expected.push("Await");
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use crate::parse;

    #[test]
    fn keyword_at_recognizes_code_but_not_strings_comments_or_member_names() {
        let text = "Функция Тест()\n    Запрос.Выполнить(); // Возврат\n    Возврат \"Возврат\";\nКонецФункции";
        let parsed = parse(text);
        let mut returns = text.match_indices("Возврат").map(|(start, _)| start);
        let comment = returns.next().unwrap();
        let statement = returns.next().unwrap();
        let string = returns.next().unwrap();
        let member = text.find("Выполнить").unwrap();

        assert_eq!(parsed.keyword_at(comment + 2), None);
        assert_eq!(parsed.keyword_at(member + 2), None);
        assert_eq!(parsed.keyword_at(string + 2), None);
        assert_eq!(
            parsed.keyword_at(statement + 2),
            Some(statement..statement + "Возврат".len())
        );
    }
    #[test]
    fn keywords_depend_on_the_slot_being_edited() {
        for (source, expected, unwanted) in [
            ("Procedure P(Val X = 1) ¦\nEndProcedure", "Export", "Return"),
            ("Функция Ф(¦)\nКонецФункции", "Val", "Export"),
            (
                "Async Procedure P()\n A = ¦;\nEndProcedure",
                "Await",
                "Then",
            ),
            ("Procedure P()\n A = ¦;\nEndProcedure", "Not", "Await"),
            (
                "Процедура П()\n Если А И ¦ Тогда\n КонецЕсли;\nКонецПроцедуры",
                "Not",
                "Then",
            ),
            (
                "Procedure P()\n For Index = 1 ¦\nEndProcedure",
                "To",
                "Each",
            ),
            ("Procedure P()\n For Each Item ¦\nEndProcedure", "In", "Do"),
            (
                "Procedure P()\n While F(\n X) ¦\nEndProcedure",
                "Do",
                "Then",
            ),
            (
                "Procedure P()\n If True Then\n Else\n ¦\n EndIf;\nEndProcedure",
                "EndIf",
                "Else",
            ),
            (
                "Процедура П()\n Попытка\n ¦\n Исключение\n КонецПопытки;\nКонецПроцедуры",
                "Except",
                "EndTry",
            ),
        ] {
            let offset = source.find('¦').unwrap();
            let text = source.replace('¦', "");
            let site = parse(&text).construct_position(offset..offset);
            let mut words = site.expected;
            words.extend(site.blocks.iter().map(|(word, _)| *word));
            assert!(
                words.contains(&expected) && !words.contains(&unwanted),
                "{source}: {words:?}"
            );
        }
    }
}
