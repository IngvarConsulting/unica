"""Прямые вызовы std::process::Command::new со статически известной программой."""

from __future__ import annotations

from collections.abc import Iterator
from typing import NamedTuple

from tree_sitter import Language, Node, Parser
import tree_sitter_rust


RUST = Language(tree_sitter_rust.language())
COMMAND = b"std::process::Command"
COMMENTS = {"line_comment", "block_comment"}


class Call(NamedTuple):
    offset: int
    program: str


def _tokens(node: Node) -> bytes:
    if not node.child_count:
        return node.text
    return b"".join(_tokens(child) for child in node.children if child.type not in COMMENTS)


def _productive_children(scope: Node) -> Iterator[Node]:
    test_only = False
    for child in scope.named_children:
        if child.type in COMMENTS:
            continue
        if child.type in {"attribute_item", "inner_attribute_item"}:
            attribute = _tokens(child)
            if attribute == b"#![cfg(test)]":
                return
            if attribute in {b"#[cfg(test)]", b"#[test]"}:
                test_only = True
            continue
        if not test_only:
            yield child
        test_only = False


def _path(node: Node) -> bytes:
    return _tokens(node).removeprefix(b"::")


def _imports(node: Node, prefix: bytes = b"") -> Iterator[tuple[bytes, bytes]]:
    if node.type == "scoped_use_list":
        path = node.child_by_field_name("path")
        if path is not None:
            prefix += _path(path) + b"::"
        node = node.child_by_field_name("list")

    if node.type == "use_list":
        for child in node.named_children:
            yield from _imports(child, prefix)
        return

    alias = node.child_by_field_name("alias")
    if node.type == "use_as_clause":
        node = node.child_by_field_name("path")
    if node.type in {"identifier", "scoped_identifier", "self"}:
        path = prefix.removesuffix(b"::") if node.type == "self" else prefix + _path(node)
        yield alias.text if alias else path.split(b"::")[-1], path


def _program(value: Node | None, bindings: dict[bytes, str | None]) -> str | None:
    if value is None:
        return None
    if value.type == "reference_expression":
        return _program(value.child_by_field_name("value"), bindings)
    if value.type == "parenthesized_expression":
        inner = next((child for child in value.named_children if child.type not in COMMENTS), None)
        return _program(inner, bindings)
    if value.type == "identifier":
        return bindings.get(value.text)
    if value.type in {"string_literal", "raw_string_literal"}:
        text = value.text
        return text[text.index(b'"') + 1 : text.rindex(b'"')].decode()
    return None


def _constructor(call: Node, imports: dict[bytes, bytes]) -> bool:
    function = call.child_by_field_name("function")
    if function.type != "scoped_identifier" or function.child_by_field_name("name").text != b"new":
        return False

    owner = function.child_by_field_name("path")
    if owner is None:
        return False
    first, separator, rest = _path(owner).partition(b"::")
    return imports.get(first, first) + separator + rest == COMMAND


def _shadow(pattern: Node, bindings: dict[bytes, str | None]) -> None:
    """Составной шаблон скрывает внешние значения, свои значения не вычисляем."""
    if pattern.type in {"identifier", "shorthand_field_identifier"}:
        bindings.pop(pattern.text, None)
    elif pattern.type.endswith("_pattern"):
        constructor = pattern.child_by_field_name("type")
        for child in pattern.named_children:
            if child != constructor:
                _shadow(child, bindings)


def command_calls(source: bytes) -> list[Call]:
    """Учитываем use, прямой type и простые привязки в пределах одного исходника."""
    if b"Command" not in source:
        return []
    calls = []

    def visit(node: Node, imports: dict[bytes, bytes], bindings: dict[bytes, str | None]) -> None:
        if node.type == "mod_item":
            imports, bindings = {b"Command": COMMAND}, {}
        elif node.type == "match_arm":
            bindings = bindings.copy()
            _shadow(node.child_by_field_name("pattern"), bindings)
        elif node.type in {"function_item", "closure_expression"}:
            bindings = bindings.copy()
            for parameter in node.child_by_field_name("parameters").named_children:
                _shadow(parameter.child_by_field_name("pattern") or parameter, bindings)

        if node.type in {"source_file", "declaration_list", "block"}:
            children = list(_productive_children(node))
            imports = imports.copy()
            bindings = bindings.copy()
            # Область use, type и const охватывает весь блок, в том числе до объявления.
            for child in children:
                if child.type == "use_declaration":
                    imports.update(_imports(child.child_by_field_name("argument")))
                elif child.type == "type_item":
                    imports[child.child_by_field_name("name").text] = _path(child.child_by_field_name("type"))
                elif child.type in {"struct_item", "enum_item", "mod_item"}:
                    imports.pop(child.child_by_field_name("name").text, None)
                elif child.type == "const_item":
                    bindings[child.child_by_field_name("name").text] = _program(
                        child.child_by_field_name("value"), bindings
                    )
        else:
            children = node.named_children

        if node.type == "call_expression" and _constructor(node, imports):
            args = [arg for arg in node.child_by_field_name("arguments").named_children if arg.type not in COMMENTS]
            if len(args) == 1 and (program := _program(args[0], bindings)) is not None:
                calls.append(Call(node.start_byte, program))

        # В for и if/while let шаблон не затеняет имена в источнике значения и else.
        pattern = body = None
        if node.type == "for_expression":
            pattern = node.child_by_field_name("pattern")
            body = node.child_by_field_name("body")
        elif node.type in {"if_expression", "while_expression"}:
            condition = node.child_by_field_name("condition")
            if condition.type == "let_condition":
                pattern = condition.child_by_field_name("pattern")
                body = node.child_by_field_name("consequence" if node.type == "if_expression" else "body")

        for child in children:
            visible = bindings
            if pattern is not None and child == body:
                visible = bindings.copy()
                _shadow(pattern, visible)
            visit(child, imports, visible)

            # let скрывает предыдущее значение только после своего инициализатора.
            if child.type == "let_declaration":
                name = child.child_by_field_name("pattern")
                if name.type == "identifier":
                    mutable = any(part.type == "mutable_specifier" for part in child.named_children)
                    value = child.child_by_field_name("value")
                    bindings[name.text] = None if mutable else _program(value, bindings)
                else:
                    _shadow(name, bindings)

    visit(Parser(RUST).parse(source).root_node, {b"Command": COMMAND}, {})
    return calls
