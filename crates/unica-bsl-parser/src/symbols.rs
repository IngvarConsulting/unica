//! Symbols a module's own text proves: what name stands under a position, where
//! a module-local name is declared and used, and which calls a method makes.
//!
//! These answers need no index and no saved file, so they hold for an unsaved
//! buffer as well. A name the module does not declare is left to the caller.

use bsl_syntax::{SyntaxKind, SyntaxNode, SyntaxToken, TextSize, TokenAtOffset};
use std::ops::Range;

use crate::{byte_range, ParsedModule};

/// Byte offsets and (line, UTF-16 column) positions of one text, both 0-based.
pub struct LineIndex<'a> {
    text: &'a str,
    line_starts: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    pub fn new(text: &'a str) -> Self {
        let line_starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(index, _)| index + 1))
            .collect();
        Self { text, line_starts }
    }

    /// The byte offset of a position; a column past the end of its line, or a
    /// line past the end of the text, is clamped to that end.
    pub fn offset(&self, line: usize, column: usize) -> usize {
        let Some(&start) = self.line_starts.get(line) else {
            return self.text.len();
        };
        let end = self
            .line_starts
            .get(line + 1)
            .map_or(self.text.len(), |next| next - 1);
        let mut units = 0;
        for (index, character) in self.text[start..end].char_indices() {
            if units >= column {
                return start + index;
            }
            units += character.len_utf16();
        }
        end
    }

    /// The (line, UTF-16 column) of a byte offset that lies on a character
    /// boundary.
    pub fn position(&self, offset: usize) -> (usize, usize) {
        let line = self.line_starts.partition_point(|start| *start <= offset) - 1;
        let start = self.line_starts[line];
        let column = self.text[start..offset.min(self.text.len())]
            .chars()
            .map(char::len_utf16)
            .sum();
        (line, column)
    }
}

/// A dotted name in code: `Справочники.Валюты.ПустаяСсылка` with the segment
/// under the position. `is_call` tells whether the whole path is called.
/// A name inside a path that is not plain names alone (`Запрос.Выполнить().
/// Выбрать`, `Массив[0].Поле`) is reported as its own segment with `plain`
/// unset: the module's text cannot tell what it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamePath {
    pub segments: Vec<(String, Range<usize>)>,
    pub cursor: usize,
    pub is_call: bool,
    pub plain: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalSymbolKind {
    Method,
    Parameter,
    Variable,
    ModuleVariable,
}

/// A name the module itself declares, with the range of its declaring name
/// and, for a parameter or local variable, the method that owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSymbol {
    pub name: String,
    pub kind: LocalSymbolKind,
    pub range: Range<usize>,
    pub method: Option<Range<usize>>,
}

/// A method of the module: its name, the range of that name and the whole
/// declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalMethod {
    pub name: String,
    pub name_range: Range<usize>,
    pub range: Range<usize>,
    pub is_export: bool,
}

/// A call written in a method: the called path and the range of the last name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalCall {
    pub path: Vec<String>,
    pub range: Range<usize>,
    /// Decoded first argument only when it is one complete string literal.
    /// Expressions, omitted arguments and non-string literals remain unknown.
    pub first_string_argument: Option<String>,
    pub second_argument: Option<crate::ExpressionFact>,
}

pub(crate) fn first_string_argument(call: &SyntaxNode) -> Option<String> {
    let arguments = call
        .children()
        .find(|node| node.kind() == SyntaxKind::ARG_LIST)?;
    let mut first = arguments
        .children_with_tokens()
        .find(|element| {
            element.kind() != SyntaxKind::L_PAREN
                && element.kind() != SyntaxKind::WHITESPACE
                && element.kind() != SyntaxKind::COMMENT
                && element.kind() != SyntaxKind::NEWLINE
        })?
        .into_node()?;
    while first.kind() == SyntaxKind::EXPR {
        let children = first.children().collect::<Vec<_>>();
        let [child] = children.as_slice() else {
            return None;
        };
        first = child.clone();
    }
    if first.kind() != SyntaxKind::LITERAL {
        return None;
    }
    let tokens = first
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| !matches!(token.kind(), SyntaxKind::WHITESPACE | SyntaxKind::NEWLINE))
        .collect::<Vec<_>>();
    if let [token] = tokens.as_slice() {
        if token.kind() == SyntaxKind::STRING {
            return Some(
                token
                    .text()
                    .strip_prefix('"')?
                    .strip_suffix('"')?
                    .replace("\"\"", "\""),
            );
        }
    }
    let (start, rest) = tokens.split_first()?;
    let (end, middle) = rest.split_last()?;
    if start.kind() != SyntaxKind::STRING_START
        || end.kind() != SyntaxKind::STRING_TAIL
        || middle
            .iter()
            .any(|token| token.kind() != SyntaxKind::STRING_PART)
    {
        return None;
    }
    let mut lines = vec![start.text().strip_prefix('"')?.to_string()];
    for token in middle {
        lines.push(token.text().trim_start().strip_prefix('|')?.to_string());
    }
    lines.push(
        end.text()
            .trim_start()
            .strip_prefix('|')?
            .strip_suffix('"')?
            .to_string(),
    );
    Some(lines.join("\n").replace("\"\"", "\""))
}

/// BSL names are case-insensitive.
pub fn same_name(left: &str, right: &str) -> bool {
    left.chars()
        .flat_map(char::to_lowercase)
        .eq(right.chars().flat_map(char::to_lowercase))
}

/// The key a name is compared by: BSL does not tell letter case apart.
pub fn name_key(name: &str) -> String {
    name.chars().flat_map(char::to_lowercase).collect()
}

/// A token that names something: an identifier, or a keyword spelled as a
/// member after a dot (`Запрос.Выполнить`).
pub(crate) fn is_name(token: &SyntaxToken) -> bool {
    token.kind() == SyntaxKind::IDENT
        || (token.kind().is_keyword()
            && token
                .parent()
                .is_some_and(|parent| parent.kind() == SyntaxKind::FIELD_EXPR))
}

fn is_method(node: &SyntaxNode) -> bool {
    matches!(
        node.kind(),
        SyntaxKind::PROCEDURE_DEF | SyntaxKind::FUNCTION_DEF
    )
}

/// The methods of a module: a method may sit inside a region or a
/// preprocessor branch, never inside another method.
fn module_methods(root: &SyntaxNode) -> impl Iterator<Item = SyntaxNode> {
    root.descendants().filter(is_method)
}

/// The names a module-level `Перем` declares, outside every method.
fn module_variables(root: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> {
    root.descendants()
        .filter(|node| node.kind() == SyntaxKind::VAR_DEF)
        .filter(|node| !node.ancestors().any(|ancestor| is_method(&ancestor)))
        .flat_map(|node| {
            node.children_with_tokens()
                .filter_map(|element| element.into_token())
                .filter(|token| token.kind() == SyntaxKind::IDENT)
                .collect::<Vec<_>>()
        })
}

/// The direct IDENT name token of a declaration node.
fn declared_name(node: &SyntaxNode) -> Option<SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == SyntaxKind::IDENT)
}

/// The plain segments of a dotted path node, or `None` when the path contains
/// a call, an index or anything but names.
fn flatten(node: &SyntaxNode) -> Option<Vec<SyntaxToken>> {
    match node.kind() {
        SyntaxKind::IDENT => declared_name(node).map(|token| vec![token]),
        SyntaxKind::FIELD_EXPR => {
            let mut segments = flatten(&node.first_child()?)?;
            segments.push(
                node.children_with_tokens()
                    .filter_map(|element| element.into_token())
                    .filter(is_name)
                    .last()?,
            );
            Some(segments)
        }
        _ => None,
    }
}

/// The topmost dotted path node that `token` belongs to.
fn path_root(token: &SyntaxToken) -> Option<SyntaxNode> {
    let mut node = token.parent()?;
    if node.kind() == SyntaxKind::IDENT {
        if let Some(parent) = node
            .parent()
            .filter(|parent| parent.kind() == SyntaxKind::FIELD_EXPR)
        {
            node = parent;
        }
    }
    if !matches!(node.kind(), SyntaxKind::IDENT | SyntaxKind::FIELD_EXPR) {
        return None;
    }
    while let Some(parent) = node
        .parent()
        .filter(|parent| parent.kind() == SyntaxKind::FIELD_EXPR)
    {
        node = parent;
    }
    Some(node)
}

impl ParsedModule<'_> {
    /// The keys of every name the module's code spells, comments and string
    /// literals aside: what a module must contain to refer to a name.
    pub fn name_keys(&self) -> std::collections::HashSet<String> {
        self.parsed
            .syntax_node()
            .descendants_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(is_name)
            .map(|token| name_key(token.text()))
            .collect()
    }

    /// The path of every place the module's code spells the name `key` (a
    /// [`name_key`]) at, each with its cursor on that name.
    pub fn paths_naming(&self, key: &str) -> Vec<NamePath> {
        self.parsed
            .syntax_node()
            .descendants_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| is_name(token) && same_name(token.text(), key))
            .filter_map(|token| self.name_path_at(usize::from(token.text_range().start())))
            .collect()
    }

    /// Whether a method or module variable is declared `Экспорт`.
    pub fn is_exported(&self, symbol: &LocalSymbol) -> bool {
        let Some(token) = self.ident_at(symbol.range.start) else {
            return false;
        };
        token.parent().is_some_and(|declaration| {
            declaration
                .children_with_tokens()
                .any(|element| element.kind() == SyntaxKind::KW_EXPORT)
        })
    }

    /// The metadata table name under the cursor inside a query literal.
    pub fn query_table_at(&self, offset: usize) -> Option<(String, String)> {
        use bsl_syntax::sdbl_query::{extract_concatenated_text, ConcatPiece};

        let token = self
            .parsed
            .syntax_node()
            .token_at_offset(TextSize::try_from(offset).ok()?)
            .right_biased()?;
        if !matches!(
            token.kind(),
            SyntaxKind::STRING
                | SyntaxKind::STRING_START
                | SyntaxKind::STRING_PART
                | SyntaxKind::STRING_TAIL
        ) {
            return None;
        }
        let literal = token
            .parent_ancestors()
            .find(|node| node.kind() == SyntaxKind::LITERAL)?;
        let literal_bytes = byte_range(literal.text_range());
        let literal_offset = TextSize::try_from(offset.checked_sub(literal_bytes.start)?).ok()?;
        let (text, map) = extract_concatenated_text(&[ConcatPiece::Literal(literal)])?;
        let query_offset = map.map_offset_to_text(literal_offset)?;
        let query = bsl_parser::parse_sdbl(&text).syntax_node();
        for table in query
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::SDBL_TABLE_REF)
        {
            let mut tokens = table
                .children_with_tokens()
                .filter_map(|element| element.into_token())
                .filter(|token| !token.kind().is_trivia());
            let (Some(kind), Some(dot), Some(name)) = (tokens.next(), tokens.next(), tokens.next())
            else {
                continue;
            };
            if dot.kind() == SyntaxKind::DOT && name.text_range().contains(query_offset) {
                return Some((kind.text().to_owned(), name.text().to_owned()));
            }
        }
        None
    }

    fn ident_at(&self, offset: usize) -> Option<SyntaxToken> {
        let offset = TextSize::try_from(offset).ok()?;
        let root = self.parsed.syntax_node();
        if offset > root.text_range().end() {
            return None;
        }
        let pick = is_name;
        match root.token_at_offset(offset) {
            TokenAtOffset::None => None,
            TokenAtOffset::Single(token) => pick(&token).then_some(token),
            TokenAtOffset::Between(left, right) => {
                if pick(&right) {
                    Some(right)
                } else {
                    pick(&left).then_some(left)
                }
            }
        }
    }

    /// The end of the assignment whose simple target is under the cursor.
    pub fn assignment_target_end(&self, offset: usize) -> Option<usize> {
        let token = self.ident_at(offset)?;
        let target = token.parent()?;
        let assignment = target.parent()?;
        (target.kind() == SyntaxKind::IDENT
            && assignment.kind() == SyntaxKind::ASSIGN_STMT
            && assignment.first_child().as_ref() == Some(&target))
        .then(|| usize::from(assignment.text_range().end()))
    }

    /// The dotted name under `offset`, if the position is on a name.
    pub fn name_path_at(&self, offset: usize) -> Option<NamePath> {
        let token = self.ident_at(offset)?;
        // A declaration's own name is a path of one segment.
        let parent = token.parent()?;
        if matches!(
            parent.kind(),
            SyntaxKind::PROCEDURE_DEF
                | SyntaxKind::FUNCTION_DEF
                | SyntaxKind::VAR_DEF
                | SyntaxKind::PARAM
                | SyntaxKind::FOR_STMT
                | SyntaxKind::FOR_EACH_STMT
        ) {
            return Some(NamePath {
                segments: vec![(token.text().to_string(), byte_range(token.text_range()))],
                cursor: 0,
                is_call: false,
                plain: true,
            });
        }
        let lone = |is_call| NamePath {
            segments: vec![(token.text().to_string(), byte_range(token.text_range()))],
            cursor: 0,
            is_call,
            plain: false,
        };
        let Some(root) = path_root(&token) else {
            return Some(lone(false));
        };
        let Some(segments) = flatten(&root) else {
            let is_call = token
                .parent()
                .and_then(|parent| parent.parent())
                .is_some_and(|grand| grand.kind() == SyntaxKind::CALL_EXPR);
            return Some(lone(is_call));
        };
        let cursor = segments.iter().position(|segment| *segment == token)?;
        let is_call = root.parent().is_some_and(|parent| {
            parent.kind() == SyntaxKind::CALL_EXPR && parent.first_child().as_ref() == Some(&root)
        });
        Some(NamePath {
            segments: segments
                .iter()
                .map(|segment| (segment.text().to_string(), byte_range(segment.text_range())))
                .collect(),
            cursor,
            is_call,
            plain: true,
        })
    }

    /// Every method of the module in text order.
    pub fn local_methods(&self) -> Vec<LocalMethod> {
        module_methods(&self.parsed.syntax_node())
            .filter_map(|node| {
                let name = declared_name(&node)?;
                Some(LocalMethod {
                    name: name.text().to_string(),
                    name_range: byte_range(name.text_range()),
                    range: byte_range(node.text_range()),
                    is_export: node
                        .children_with_tokens()
                        .any(|element| element.kind() == SyntaxKind::KW_EXPORT),
                })
            })
            .collect()
    }

    /// The method whose declaration contains `offset`.
    pub fn method_at(&self, offset: usize) -> Option<LocalMethod> {
        self.local_methods()
            .into_iter()
            .find(|method| method.range.contains(&offset))
    }

    /// Where the module declares `name` as seen from `offset`: a parameter or
    /// a variable of the enclosing method first, then a module variable, then
    /// a method of the module; a name first assigned in the enclosing method
    /// is that method's implicit variable. `is_call` skips the variables.
    pub fn local_definition(
        &self,
        name: &str,
        offset: usize,
        is_call: bool,
    ) -> Option<LocalSymbol> {
        let root = self.parsed.syntax_node();
        let method =
            module_methods(&root).find(|node| byte_range(node.text_range()).contains(&offset));
        let symbol = |token: SyntaxToken, kind, method: Option<&SyntaxNode>| LocalSymbol {
            name: token.text().to_string(),
            kind,
            range: byte_range(token.text_range()),
            method: method.map(|node| byte_range(node.text_range())),
        };
        if !is_call {
            if let Some(method) = &method {
                let params = method
                    .descendants()
                    .filter(|node| node.kind() == SyntaxKind::PARAM)
                    .filter_map(|node| declared_name(&node));
                let vars = method
                    .descendants()
                    .filter(|node| node.kind() == SyntaxKind::VAR_DEF)
                    .flat_map(|node| {
                        node.children_with_tokens()
                            .filter_map(|element| element.into_token())
                            .filter(|token| token.kind() == SyntaxKind::IDENT)
                            .collect::<Vec<_>>()
                    });
                if let Some(token) = params
                    .into_iter()
                    .find(|token| same_name(token.text(), name))
                {
                    return Some(symbol(token, LocalSymbolKind::Parameter, Some(method)));
                }
                if let Some(token) = vars.into_iter().find(|token| same_name(token.text(), name)) {
                    return Some(symbol(token, LocalSymbolKind::Variable, Some(method)));
                }
            }
            if let Some(token) = module_variables(&root).find(|token| same_name(token.text(), name))
            {
                return Some(symbol(token, LocalSymbolKind::ModuleVariable, None));
            }
        }
        if let Some(found) = module_methods(&root)
            .filter_map(|node| declared_name(&node))
            .find(|token| same_name(token.text(), name))
        {
            return Some(symbol(found, LocalSymbolKind::Method, None));
        }
        if is_call {
            return None;
        }
        let method = method?;
        // A loop variable is declared by its `Для` or `Для Каждого`.
        if let Some(token) = method
            .descendants()
            .filter(|node| {
                matches!(
                    node.kind(),
                    SyntaxKind::FOR_STMT | SyntaxKind::FOR_EACH_STMT
                )
            })
            .filter_map(|node| declared_name(&node))
            .find(|token| same_name(token.text(), name))
        {
            return Some(symbol(token, LocalSymbolKind::Variable, Some(&method)));
        }
        let assigned = method
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::ASSIGN_STMT)
            .filter_map(|node| node.first_child())
            .filter(|target| target.kind() == SyntaxKind::IDENT)
            .filter_map(|target| declared_name(&target))
            .find(|token| same_name(token.text(), name))?;
        Some(symbol(assigned, LocalSymbolKind::Variable, Some(&method)))
    }

    /// Every place in the module that names `symbol` as a plain name: its
    /// declaration included. A parameter or variable is looked for inside its
    /// method; a module variable and a method across the module, except in a
    /// method that declares the same name as its own parameter or variable.
    pub fn local_references(&self, symbol: &LocalSymbol) -> Vec<Range<usize>> {
        let root = self.parsed.syntax_node();
        // Methods that shadow a module variable, found once for the module.
        let shadowing: Vec<Range<usize>> = if symbol.kind == LocalSymbolKind::ModuleVariable {
            module_methods(&root)
                .filter(|method| {
                    method
                        .descendants()
                        .filter(|node| {
                            matches!(node.kind(), SyntaxKind::PARAM | SyntaxKind::VAR_DEF)
                        })
                        .flat_map(|node| {
                            node.children_with_tokens()
                                .filter_map(|element| element.into_token())
                                .filter(|token| token.kind() == SyntaxKind::IDENT)
                                .collect::<Vec<_>>()
                        })
                        .any(|token| same_name(token.text(), &symbol.name))
                })
                .map(|method| byte_range(method.text_range()))
                .collect()
        } else {
            Vec::new()
        };
        root.descendants_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| {
                token.kind() == SyntaxKind::IDENT && same_name(token.text(), &symbol.name)
            })
            .map(|token| byte_range(token.text_range()))
            .filter(|range| {
                if *range == symbol.range {
                    return true;
                }
                if let Some(method) = &symbol.method {
                    if !method.contains(&range.start) {
                        return false;
                    }
                }
                // Only the head of a dotted path is a plain name.
                let Some(path) = self.name_path_at(range.start) else {
                    return false;
                };
                if path.cursor != 0 || !path.plain {
                    return false;
                }
                let called = path.is_call && path.segments.len() == 1;
                match symbol.kind {
                    LocalSymbolKind::Method => called,
                    LocalSymbolKind::Parameter | LocalSymbolKind::Variable => !called,
                    LocalSymbolKind::ModuleVariable => {
                        !called && !shadowing.iter().any(|method| method.contains(&range.start))
                    }
                }
            })
            .collect()
    }

    /// Every call written in the module, in text order.
    pub fn calls(&self) -> Vec<LocalCall> {
        self.parsed
            .syntax_node()
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::CALL_EXPR)
            .filter_map(local_call)
            .collect()
    }

    /// Calls completed before the cursor in the same method and in a
    /// statement list enclosing it. A sibling branch cannot add definite fields.
    pub fn preceding_calls(&self, offset: usize, after: usize) -> Vec<LocalCall> {
        self.scope_statements(offset)
            .filter(|node| node.kind() == SyntaxKind::CALL_EXPR)
            .filter(|node| {
                let range = byte_range(node.text_range());
                range.start >= after && range.end <= offset && statement_list_visible(node, offset)
            })
            .filter_map(local_call)
            .collect()
    }

    /// Direct writes to a member of this value since its assignment.
    pub fn written_field_positions(
        &self,
        offset: usize,
        after: usize,
        receiver: &str,
    ) -> Vec<(usize, String)> {
        self.scope_statements(offset)
            .filter(|node| node.kind() == SyntaxKind::ASSIGN_STMT)
            .filter(|node| {
                let range = byte_range(node.text_range());
                range.start > after && range.end <= offset && statement_list_visible(node, offset)
            })
            .filter_map(|node| {
                let path = flatten(&node.first_child()?)?;
                let [owner, field] = path.as_slice() else {
                    return None;
                };
                same_name(owner.text(), receiver).then(|| {
                    (
                        usize::from(node.text_range().start()),
                        field.text().to_owned(),
                    )
                })
            })
            .collect()
    }

    /// Writes to a direct index of a collection, in the current visible block.
    pub fn written_indices(
        &self,
        offset: usize,
        after: usize,
        receiver: &str,
    ) -> Vec<(usize, crate::ReceiverIndex, Option<crate::ExpressionFact>)> {
        self.scope_statements(offset)
            .filter(|node| node.kind() == SyntaxKind::ASSIGN_STMT)
            .filter(|node| {
                let range = byte_range(node.text_range());
                range.start > after && range.end <= offset && statement_list_visible(node, offset)
            })
            .filter_map(|node| {
                let lhs = node.first_child()?;
                let last = lhs.last_token()?;
                let (_, chain) = crate::editor::chain_ending_at(last)?;
                let [segment] = chain.as_slice() else {
                    return None;
                };
                let [index] = segment.indices.as_slice() else {
                    return None;
                };
                if segment.call || !same_name(&segment.name, receiver) {
                    return None;
                }
                let value = node
                    .children()
                    .find(|n| n.kind() == SyntaxKind::EXPR)
                    .map(crate::expression_facts::expression);
                Some((usize::from(node.text_range().start()), index.clone(), value))
            })
            .collect()
    }

    /// The calls written inside `method`, in text order.
    pub fn calls_in(&self, method: &LocalMethod) -> Vec<LocalCall> {
        self.calls()
            .into_iter()
            .filter(|call| method.range.contains(&call.range.start))
            .collect()
    }

    pub(crate) fn scope_statements(&self, offset: usize) -> impl Iterator<Item = SyntaxNode> {
        let method = self.enclosing_method(offset);
        let module_level = method.is_none();
        method
            .unwrap_or_else(|| self.parsed.syntax_node())
            .descendants()
            .filter(move |node| {
                !module_level || !node.ancestors().any(|ancestor| is_method(&ancestor))
            })
    }
}

pub(crate) fn statement_list_visible(node: &SyntaxNode, offset: usize) -> bool {
    node.ancestors()
        .filter(|node| node.kind() == SyntaxKind::STMT_LIST)
        .all(|list| offset <= usize::from(list.text_range().end()))
}

fn local_call(node: SyntaxNode) -> Option<LocalCall> {
    let segments = flatten(&node.first_child()?)?;
    let last = segments.last()?;
    let first_string_argument = first_string_argument(&node);
    let second_argument = node
        .children()
        .find(|n| n.kind() == SyntaxKind::ARG_LIST)
        .and_then(|arguments| {
            arguments
                .children_with_tokens()
                .skip_while(|el| el.kind() != SyntaxKind::COMMA)
                .skip(1)
                .take_while(|el| el.kind() != SyntaxKind::COMMA)
                .find_map(|el| el.into_node().filter(|n| n.kind() == SyntaxKind::EXPR))
                .map(crate::expression_facts::expression)
        });
    Some(LocalCall {
        first_string_argument,
        second_argument,
        path: segments
            .iter()
            .map(|segment| segment.text().to_string())
            .collect(),
        range: byte_range(last.text_range()),
    })
}

#[cfg(test)]
mod tests {
    use super::{LineIndex, LocalSymbolKind};
    use crate::parse;

    const MODULE: &str = "Перем МодульнаяПеременная;\n\nПроцедура Вызов(Параметр) Экспорт\n\tПерем Локальная;\n\tРезультат = Ф(Параметр);\n\tСсылка = Справочники.Валюты.ПустаяСсылка();\n\tОбщийМодуль.Сделать(Ссылка.Код, МодульнаяПеременная);\n\tРезультат = Результат + 1;\nКонецПроцедуры\n\nФункция Ф(А)\n\tВозврат А;\nКонецФункции\n";

    fn at(text: &str, needle: &str) -> usize {
        text.find(needle).unwrap_or_else(|| panic!("{needle}"))
    }

    #[test]
    fn calls_observe_only_complete_first_string_arguments() {
        let text = "Procedure Run()\n A = NStr(\"ru='a'; en='b'\");\n B = НСтр(\"ru='a'\n|; de='b'\");\n C = NStr(Value);\n D = NStr(\"ru='a'\" + Value);\n E = F(, \"second\");\n F(\"a\"\"b\");\n // NStr(\"en='comment'\");\nEndProcedure";
        let parsed = parse(text);
        assert!(parsed.errors().is_empty(), "{:?}", parsed.errors());
        let calls = parsed.calls();
        assert_eq!(calls.len(), 6);
        assert_eq!(
            calls[0].first_string_argument.as_deref(),
            Some("ru='a'; en='b'")
        );
        assert_eq!(
            calls[1].first_string_argument.as_deref(),
            Some("ru='a'\n; de='b'")
        );
        assert!(calls[2].first_string_argument.is_none());
        assert!(calls[3].first_string_argument.is_none());
        assert!(calls[4].first_string_argument.is_none());
        assert_eq!(calls[5].first_string_argument.as_deref(), Some("a\"b"));
    }

    #[test]
    fn module_scope_calls_and_writes_exclude_method_locals() {
        let text = "Procedure P()\nS.Insert(\"Hidden\", 2);\nS.Wrong = 0;\nEndProcedure\nS.Insert(\"Visible\", 1);\nS.Field = 0;\nPrint(S);";
        let parsed = parse(text);
        let at = text.find("Print").unwrap();
        let calls = parsed.preceding_calls(at, 0);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].first_string_argument.as_deref(), Some("Visible"));
        assert_eq!(
            calls[0].second_argument.as_ref().unwrap().value,
            crate::ExpressionValue::Literal(crate::LiteralKind::Number)
        );
        assert_eq!(
            parsed.written_field_positions(at, 0, "s"),
            [(text.find("S.Field").unwrap(), "Field".to_owned())]
        );
    }

    #[test]
    fn a_position_names_the_dotted_path_and_its_segment() {
        let module = parse(MODULE);
        let path = module.name_path_at(at(MODULE, "Валюты") + 2).unwrap();
        let names: Vec<_> = path
            .segments
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(names, ["Справочники", "Валюты", "ПустаяСсылка"]);
        assert_eq!(path.cursor, 1);
        assert!(path.is_call);
        let path = module.name_path_at(at(MODULE, "Ф(Параметр)")).unwrap();
        assert_eq!(path.segments.len(), 1);
        assert!(path.is_call);
        assert!(module.name_path_at(at(MODULE, "КонецПроцедуры")).is_none());
    }

    #[test]
    fn local_names_resolve_to_their_declarations_and_uses() {
        let module = parse(MODULE);
        let parameter = module
            .local_definition("параметр", at(MODULE, "Ф(Параметр)") + 2, false)
            .unwrap();
        assert_eq!(parameter.kind, LocalSymbolKind::Parameter);
        assert_eq!(&MODULE[parameter.range.clone()], "Параметр");
        assert_eq!(module.local_references(&parameter).len(), 2);

        let implicit = module
            .local_definition("Результат", at(MODULE, "Результат + 1"), false)
            .unwrap();
        assert_eq!(implicit.kind, LocalSymbolKind::Variable);
        assert_eq!(implicit.range.start, at(MODULE, "Результат = Ф"));
        assert_eq!(module.local_references(&implicit).len(), 3);

        let method = module.local_definition("Ф", 0, true).unwrap();
        assert_eq!(method.kind, LocalSymbolKind::Method);
        assert_eq!(method.range.start, at(MODULE, "Ф(А)"));
        assert_eq!(module.local_references(&method).len(), 2);

        let module_variable = module
            .local_definition(
                "МодульнаяПеременная",
                at(MODULE, "МодульнаяПеременная)"),
                false,
            )
            .unwrap();
        assert_eq!(module_variable.kind, LocalSymbolKind::ModuleVariable);
        assert!(module.local_definition("Сделать", 0, true).is_none());
    }

    #[test]
    fn a_method_lists_its_calls() {
        let module = parse(MODULE);
        let method = module.method_at(at(MODULE, "Результат = Ф")).unwrap();
        assert_eq!(method.name, "Вызов");
        let calls: Vec<_> = module
            .calls_in(&method)
            .into_iter()
            .map(|call| call.path.join("."))
            .collect();
        assert_eq!(
            calls,
            [
                "Ф",
                "Справочники.Валюты.ПустаяСсылка",
                "ОбщийМодуль.Сделать"
            ]
        );
    }

    #[test]
    fn a_name_inside_a_call_chain_is_not_plain_and_loop_variables_are_declared() {
        let text = "Процедура А(Таблица)\n\tДля Каждого Строка Из Таблица Цикл\n\t\tСтрока.Поле = 1;\n\tКонецЦикла;\n\tЗапрос.Выполнить().Выбрать();\nКонецПроцедуры\n";
        let module = parse(text);
        let chained = module.name_path_at(at(text, "Выбрать")).unwrap();
        assert!(!chained.plain);
        assert!(chained.is_call);
        let member = module.name_path_at(at(text, "Выполнить")).unwrap();
        assert!(member.plain, "a keyword member of a plain path is a name");
        let variable = module
            .local_definition("Строка", at(text, "Строка.Поле"), false)
            .unwrap();
        assert_eq!(variable.kind, LocalSymbolKind::Variable);
        assert_eq!(variable.range.start, at(text, "Строка Из"));
        let declared = module.name_path_at(at(text, "Строка Из")).unwrap();
        assert!(declared.plain);
        assert_eq!(declared.segments[0].0, "Строка");
        assert_eq!(module.local_references(&variable).len(), 2);
        assert!(!module.local_methods()[0].is_export);
    }

    /// A real module keeps its methods and variables inside regions.
    #[test]
    fn methods_and_variables_inside_regions_are_the_module_s_own() {
        let text = "#Область Переменные\nПерем Кэш;\n#КонецОбласти\n\n#Область ПрограммныйИнтерфейс\nПроцедура А() Экспорт\n\tБ(Кэш);\nКонецПроцедуры\n#КонецОбласти\n\n#Область Служебные\nПроцедура Б(Значение)\nКонецПроцедуры\n#КонецОбласти\n";
        let module = parse(text);
        let names: Vec<_> = module
            .local_methods()
            .into_iter()
            .map(|method| method.name)
            .collect();
        assert_eq!(names, ["А", "Б"]);
        let call = at(text, "Б(Кэш)");
        let method = module.local_definition("Б", call, true).unwrap();
        assert_eq!(method.range.start, at(text, "Б(Значение)"));
        let variable = module
            .local_definition("Кэш", at(text, "Кэш);"), false)
            .unwrap();
        assert_eq!(variable.kind, LocalSymbolKind::ModuleVariable);
        assert_eq!(module.local_references(&variable).len(), 2);
    }

    #[test]
    fn query_table_names_use_bsl_literal_offsets() {
        let text = r#"Запрос = "ВЫБРАТЬ ""Справочник.Текст""
            // Продолжение запроса
            |ИЗ Справочник.Номенклатура КАК Н
            |ЛЕВОЕ СОЕДИНЕНИЕ Справочник.Валюты КАК В ПО Н.Валюта = В.Ссылка";"#;
        let module = crate::parse(text);
        let at = |name| module.query_table_at(text.find(name).unwrap());
        assert_eq!(
            at("Номенклатура"),
            Some(("Справочник".into(), "Номенклатура".into()))
        );
        assert_eq!(at("Валюты"), Some(("Справочник".into(), "Валюты".into())));
        assert_eq!(at("Текст"), None);
        assert_eq!(at("Валюта"), None);
    }

    #[test]
    fn name_keys_ignore_case_comments_and_strings() {
        let module = parse(
            "// Скрытое\nПроцедура А()\n\tСПРАВОЧНИКИ.Валюты.Найти(\"Строка\");\nКонецПроцедуры\n",
        );
        let keys = module.name_keys();
        for key in ["а", "справочники", "валюты", "найти"] {
            assert!(keys.contains(key), "{key}: {keys:?}");
        }
        assert!(!keys.contains("скрытое"));
        assert!(!keys.contains("строка"));
        assert_eq!(super::name_key("ОбщийМОДУЛЬ"), "общиймодуль");
    }

    #[test]
    fn paths_naming_a_name_and_exports_are_found() {
        let text = "Перем Кэш Экспорт;\nПерем Свой;\nПроцедура А() Экспорт\n\tобщий.СДЕЛАТЬ(1);\n\tСделать();\nКонецПроцедуры\n";
        let module = parse(text);
        let paths = module.paths_naming(&super::name_key("Сделать"));
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0].segments.len(), 2);
        assert_eq!(paths[0].cursor, 1);
        assert_eq!(paths[1].cursor, 0);
        let exported = |name: &str| {
            let symbol = module
                .local_definition(name, text.len() - 1, false)
                .unwrap();
            module.is_exported(&symbol)
        };
        assert!(exported("Кэш"));
        assert!(!exported("Свой"));
        assert!(exported("А"));
    }

    #[test]
    fn positions_count_utf16_units_and_round_trip() {
        let text = "А😀Б\nВ";
        let index = LineIndex::new(text);
        let b = text.find('Б').unwrap();
        assert_eq!(index.position(b), (0, 3));
        assert_eq!(index.offset(0, 3), b);
        assert_eq!(index.offset(1, 0), text.find('В').unwrap());
        assert_eq!(index.offset(0, 99), text.find('\n').unwrap());
        assert_eq!(index.offset(9, 0), text.len());
    }
}
