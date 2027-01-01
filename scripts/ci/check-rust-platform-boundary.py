#!/usr/bin/env python3
"""Enforce ADR-0009's platform and dependency boundaries and ADR-0014's host boundary."""

from __future__ import annotations

import argparse
import functools
import re
import subprocess
import sys
import tomllib
from collections.abc import Mapping
from pathlib import Path, PurePosixPath

sys.path.insert(0, str(Path(__file__).resolve().parent))
import crate_declarations  # noqa: E402


OS_CFG_TERM = re.compile(
    r"\b(?:windows|unix|target_(?:os|arch|family|env|vendor))\b"
)
CFG_INVOCATION = re.compile(r"\bcfg(?:_attr)?!?\s*\(")
OS_MODULE = re.compile(r"\bos\b")
WINDOWS_SYS_PATH = re.compile(
    r"(?<![\w:])(?:::)?(?P<crate>windows_sys)\s*::"
)
WINDOWS_SYS_ROOT_IMPORT = re.compile(
    r"\b(?:use|extern\s+crate)\s+(?:::)?(?P<crate>windows_sys)\b"
)
HOST_FACADE_ROOTS = ("crates/unica-bootstrap/src/host/",)
PLATFORM_FACADE_ROOTS = (
    "crates/unica-bootstrap/src/platform/",
    "crates/unica-coder/src/infrastructure/platform/",
    "crates/unica-process/src/platform/",
    "crates/unica-workspace/src/platform/",
    "crates/unica-artifact-delivery/src/platform/",
)
HOST_ENVIRONMENT_VARIABLES = (
    "CODEX_HOME", "CLAUDE_PLUGIN_DATA", "CLAUDE_PLUGIN_ROOT", "CLAUDE_PROJECT_DIR",
    "ZCODE_PROJECT_DIR", "ZCODE_PLUGIN_ROOT", "ZCODE_PLUGIN_DATA",
)
HOST_MANIFEST_DIRECTORIES = (".codex-plugin", ".claude-plugin", ".zcode-plugin")
# Every variable and directory above contains one of these names: a source
# without any of them has no marker to look for.
HOST_NAMES = ("codex", "claude", "zcode")
# Host knowledge travels as names: environment variables, manifest directories
# and the host names themselves. In Rust those names live almost only inside
# string literals and prose, so this marker is matched against the raw source.
# Masking literals the way the platform rules do would leave the guard blind to
# `env::var_os("CODEX_HOME")` and `join(".codex-plugin")` — the very call sites
# the host facade exists to absorb.
#
# A host name counts only when it opens an identifier segment. Without the left
# boundary `mycodex` and `preclaude` were diagnosed as host knowledge, which is
# a false CI failure on an ordinary identifier; without the right one
# `codexample` was. `CodexHost` and `codex_home_root` still match, because there
# the name does start a segment.
#
# A host name ends where its case segment ends. Without that trailing rule the
# names match as bare substrings and unrelated words that merely contain them
# (`claudetite`, `codexes`) are reported as host knowledge, which the guard has
# no path exemption to silence (INV-PLATFORM-NO-PATH-EXEMPTIONS). Only a
# following lowercase letter ends the match: `CodexHost`, `claude_plugin_data`,
# `codex-plugin` and `Claude Code` all still have to be caught, and a word
# boundary would miss the camel-case one.
#
# Inside a camel-case identifier the name opens a segment without opening the
# word, and that is the idiomatic way to name a Rust type. Reading the left
# boundary as "start of word" let `LegacyClaudeConfig` and `resolveCodexRoot`
# carry host knowledge past the guard, so a capitalised name is host knowledge
# wherever its segment begins. The exact capitalisation is what keeps this
# narrow: `mycodex` and `preclaude` are still ordinary identifiers, because a
# lower-case name has to open the word to count.
CAPITALISED_HOST_NAMES = tuple(name.capitalize() for name in HOST_NAMES)
HOST_MARKER = re.compile(
    rf"(?P<environment>{'|'.join(HOST_ENVIRONMENT_VARIABLES)})"
    rf"|(?P<manifest>{'|'.join(re.escape(name) for name in HOST_MANIFEST_DIRECTORIES)})"
    rf"|(?P<name>(?<![A-Za-z0-9])(?i:{'|'.join(HOST_NAMES)})(?![a-z])"
    rf"|(?<=[A-Za-z0-9])(?:{'|'.join(CAPITALISED_HOST_NAMES)})(?![a-z]))"
)
HOST_MARKER_KINDS = {
    "environment": "host environment variable",
    "manifest": "host manifest directory",
    "name": "host name",
}
# What a package may do with files is its `[package.metadata.unica] file-io`:
# "domain" (no `std::fs`, `std::env`, `std::process`), "none" (no `std::fs`)
# or "owned". A declaration may only tighten a package: the floors below hold
# the packages restricted today, and a package leaves one only by an edit of
# this guard, never by its own declaration.
FILE_IO_LEVELS = {"owned": 0, "none": 1, "domain": 2}
# Semantic packages retain the former domain boundary after physical relocation.
DOMAIN_FLOOR = frozenset({
    "unica-domain", "unica-address", "unica-source-contract", "unica-operation-contract",
    "unica-metadata", "unica-forms", "unica-roles", "unica-dcs", "unica-xdto",
    "unica-templates", "unica-bsl", "unica-bsl-applied", "unica-bindings", "unica-documentation",
})


# Designer codecs and the engines around them read and propose source changes
# through workspace ports; a direct `std::fs` call would bypass the publication
# authority that workspace owns (INV.APP.COMPONENT-DEPENDENCIES). The owners are
# named by package, never by file: every `unica-*-designer` package is a codec.
FILE_IO_FLOOR = frozenset({
    "unica-operations", "unica-navigation", "unica-diagnostics",
    "unica-code-intelligence", "unica-code-model", "unica-xml-format", "unica-work-control",
    # Editor protocol doors receive source data through their injected ports.
    "unica-lsp", "unica-dap",
})
DESIGNER_CODEC_PACKAGE = re.compile(r"unica-[a-z0-9-]+-designer")
DOMAIN_COMPONENTS = DOMAIN_FLOOR | crate_declarations.packages(crate_declarations.repository(), file_io="domain")
FILE_IO_COMPONENTS = FILE_IO_FLOOR | crate_declarations.packages(crate_declarations.repository(), file_io="none")


def use_declarations(repo_root: Path) -> None:
    """Derive the file-IO sets from the crates under `repo_root`, the tree checked."""
    global DOMAIN_COMPONENTS, FILE_IO_COMPONENTS
    declarations = crate_declarations.read(repo_root)
    DOMAIN_COMPONENTS = DOMAIN_FLOOR | crate_declarations.packages(declarations, file_io="domain")
    FILE_IO_COMPONENTS = FILE_IO_FLOOR | crate_declarations.packages(declarations, file_io="none")


def required_file_io(name: str) -> str:
    """The least restriction a package keeps whatever it declares."""
    if name in DOMAIN_FLOOR:
        return "domain"
    if name in FILE_IO_FLOOR or DESIGNER_CODEC_PACKAGE.fullmatch(name) is not None:
        return "none"
    return "owned"


# Third-party file crates would bypass the same boundary without naming
# `std::fs` (#1894). Their dependency is refused in the package manifest and
# their paths in `src/`, where a dev-dependency still reaches `#[cfg(test)]`.
FILE_IO_CRATES = frozenset({
    "walkdir", "fs-err", "fs_err", "ignore", "glob", "globwalk", "jwalk", "notify",
    "tempfile", "tempdir", "remove_dir_all", "fs_extra", "async-fs", "async-std",
    "cap-std", "same-file", "smol", "filetime", "fs2", "fs4", "memmap2", "camino",
})
# These crates are file-free unless a feature opens their file module.
FILE_IO_FEATURES = {"tokio": frozenset({"fs", "full"})}
FILE_IO_CRATE_PATH = re.compile(
    r"(?<![\w:])(?:::)?(?P<crate>"
    + "|".join(sorted({name.replace("-", "_") for name in FILE_IO_CRATES}))
    + r")\s*::|(?<![\w:])(?:::)?(?P<module>tokio\s*::\s*fs\b)"
)
TOKIO_GROUP = re.compile(r"(?<![\w:])(?:::)?tokio\s*::\s*\{")
FILE_IO_CRATE_IMPORT = re.compile(
    r"\b(?:use|extern\s+crate)\s+(?:::)?(?P<crate>"
    + "|".join(sorted({name.replace("-", "_") for name in FILE_IO_CRATES}))
    + r")\b"
)


def is_file_io_free_package(name: str) -> bool:
    """Packages whose `src/` reads files only through workspace ports."""
    return (name in DOMAIN_COMPONENTS or name in FILE_IO_COMPONENTS
            or DESIGNER_CODEC_PACKAGE.fullmatch(name) is not None)


def _is_file_io_free_source(path: PurePosixPath) -> bool:
    parts = path.parts
    return (
        len(parts) >= 4 and parts[0] == "crates" and parts[2] == "src"
        and (parts[1] in FILE_IO_COMPONENTS
             or DESIGNER_CODEC_PACKAGE.fullmatch(parts[1]) is not None)
    )


def _is_domain_source(path: PurePosixPath) -> bool:
    parts = path.parts
    return (
        len(parts) >= 4 and parts[0] == "crates"
        and parts[2] == "src" and (parts[1] in DOMAIN_COMPONENTS or parts[3] == "model")
    )


FORBIDDEN_DOMAIN_IMPORTS = ("application", "infrastructure", "interfaces")
FORBIDDEN_APPLICATION_IMPORTS = ("infrastructure", "interfaces")
# An adapter that reached into `interfaces` could render an MCP response itself
# and bypass application cache reporting and event handling (INV-APP-NO-ADAPTER-BYPASS).
FORBIDDEN_INFRASTRUCTURE_IMPORTS = ("interfaces",)
RUST_IDENTIFIER_PATTERN = r"[A-Za-z_][A-Za-z0-9_]*"
DOMAIN_STD_IO_MODULES = frozenset({"fs", "env", "process"})
DOMAIN_PATH_IO_METHODS = (
    "canonicalize",
    "exists",
    "try_exists",
    "is_file",
    "is_dir",
    "metadata",
    "symlink_metadata",
    "read_dir",
    "read_link",
    "is_symlink",
)
DOMAIN_PATH_IO_METHOD_PATTERN = "|".join(DOMAIN_PATH_IO_METHODS)


def _repository_path(path: str) -> PurePosixPath:
    candidate = PurePosixPath(path)
    if candidate.is_absolute() or ".." in candidate.parts or not candidate.parts:
        raise ValueError(f"path must be repository-relative: {path}")
    return candidate


def _is_platform_test(path: PurePosixPath) -> bool:
    parts = path.parts
    return (
        len(parts) >= 5
        and parts[0] == "crates"
        and parts[2] == "tests"
        and parts[3] == "platform"
    )


def _is_platform_facade(path: PurePosixPath) -> bool:
    normalized = path.as_posix()
    return any(normalized.startswith(root) for root in PLATFORM_FACADE_ROOTS)


def _is_host_test(path: PurePosixPath) -> bool:
    parts = path.parts
    return (
        len(parts) >= 5
        and parts[0] == "crates"
        and parts[2] == "tests"
        and parts[3] == "host"
    )


def _is_host_facade(path: PurePosixPath) -> bool:
    normalized = path.as_posix()
    return any(normalized.startswith(root) for root in HOST_FACADE_ROOTS)


def _line_number(source: str, index: int) -> int:
    return source.count("\n", 0, index) + 1


def _cfg_expression_end(source: str, opening_parenthesis: int) -> int:
    depth = 0
    for index in range(opening_parenthesis, len(source)):
        char = source[index]
        if char == "(":
            depth += 1
        elif char == ")":
            depth -= 1
            if depth == 0:
                return index + 1
    return len(source)


def _mask_range(masked: list[str], start: int, end: int) -> None:
    masked[start:end] = [" " if char != "\n" else char for char in masked[start:end]]


def _raw_string_end(source: str, start: int) -> int | None:
    raw_start = start
    if source.startswith("br", start):
        raw_start += 1
    elif source[start] != "r":
        return None

    if start and (source[start - 1].isalnum() or source[start - 1] == "_"):
        return None

    delimiter_end = raw_start + 1
    while delimiter_end < len(source) and source[delimiter_end] == "#":
        delimiter_end += 1
    if delimiter_end == len(source) or source[delimiter_end] != '"':
        return None

    terminator = '"' + source[raw_start + 1 : delimiter_end]
    end = source.find(terminator, delimiter_end + 1)
    return len(source) if end == -1 else end + len(terminator)


def _double_quoted_end(source: str, start: int) -> int:
    index = start + 1
    while index < len(source):
        if source[index] == "\n":
            index += 1
            continue
        if source[index] == "\\":
            index += 2
            continue
        if source[index] == '"':
            return index + 1
        index += 1
    return len(source)


def _char_literal_end(source: str, start: int) -> int | None:
    """Return a Rust char literal end without mistaking lifetimes or labels for chars."""
    index = start + 1
    if index >= len(source) or source[index] in {"'", "\n", "\r"}:
        return None

    if source[index] != "\\":
        index += 1
    else:
        index += 1
        if index >= len(source):
            return None
        escape = source[index]
        if escape in {"n", "r", "t", "\\", "0", "'", '"'}:
            index += 1
        elif escape == "x":
            digits = source[index + 1 : index + 3]
            if len(digits) != 2 or any(char not in "0123456789abcdefABCDEF" for char in digits):
                return None
            index += 3
        elif escape == "u" and index + 1 < len(source) and source[index + 1] == "{":
            closing_brace = source.find("}", index + 2)
            if closing_brace == -1:
                return None
            digits = source[index + 2 : closing_brace]
            hexadecimal_digits = digits.replace("_", "")
            if not 1 <= len(hexadecimal_digits) <= 6 or any(
                char not in "0123456789abcdefABCDEF" for char in hexadecimal_digits
            ):
                return None
            index = closing_brace + 1
        else:
            return None

    return index + 1 if index < len(source) and source[index] == "'" else None


_MASK_START = re.compile(r"""[/"'rb]""")


def _mask_non_code(source: str) -> str:
    """Replace comments and literals with spaces while keeping source offsets stable."""
    masked = list(source)
    index = 0
    while index < len(source):
        if source.startswith("//", index):
            end = source.find("\n", index)
            end = len(source) if end == -1 else end
            _mask_range(masked, index, end)
            index = end
            continue

        if source.startswith("/*", index):
            end = index + 2
            depth = 1
            while end < len(source) and depth:
                if source.startswith("/*", end):
                    depth += 1
                    end += 2
                elif source.startswith("*/", end):
                    depth -= 1
                    end += 2
                else:
                    end += 1
            _mask_range(masked, index, end)
            index = end
            continue

        raw_end = _raw_string_end(source, index)
        if raw_end is not None:
            _mask_range(masked, index, raw_end)
            index = raw_end
            continue

        if source[index] == '"':
            end = _double_quoted_end(source, index)
            _mask_range(masked, index, end)
            index = end
            continue

        if source[index] == "'":
            end = _char_literal_end(source, index)
            if end is not None:
                _mask_range(masked, index, end)
                index = end
                continue

        # Only these characters start a comment or a literal: every other
        # position falls through all branches above, so skip to the next one.
        found = _MASK_START.search(source, index + 1)
        index = found.start() if found else len(source)
    return "".join(masked)


def _diagnostic(path: PurePosixPath, line: int, reason: str) -> str:
    return f"{path.as_posix()}:{line}: {reason}"


def _platform_diagnostics(path: PurePosixPath, source: str, masked: str) -> list[str]:
    if _is_platform_test(path) or _is_platform_facade(path):
        return []

    diagnostics: list[str] = []
    for match in re.finditer(r"\bpub\s+mod\s+platform\b", masked):
        diagnostics.append(
            _diagnostic(path, _line_number(source, match.start()),
                        "platform implementation module must be private")
        )
    for match in CFG_INVOCATION.finditer(masked):
        expression_end = _cfg_expression_end(masked, match.end() - 1)
        if OS_CFG_TERM.search(masked[match.start() : expression_end]):
            diagnostics.append(
                _diagnostic(
                    path,
                    _line_number(source, match.start()),
                    "OS-specific cfg condition is outside a platform facade",
                )
            )

    for index in _std_os_references(masked):
        diagnostics.append(
            _diagnostic(
                path,
                _line_number(source, index),
                "std::os platform module is outside a platform facade",
            )
        )

    for index in _windows_sys_references(masked):
        diagnostics.append(
            _diagnostic(
                path,
                _line_number(source, index),
                "windows_sys is outside a platform facade",
            )
        )
    return diagnostics


def _host_diagnostics(path: PurePosixPath, source: str) -> list[str]:
    """Report host names outside the host facade, literals and comments included."""
    if _is_host_test(path) or _is_host_facade(path):
        return []
    lowered = source.lower()
    if not any(name in lowered for name in HOST_NAMES):
        return []

    diagnostics: list[str] = []
    for match in HOST_MARKER.finditer(source):
        kind = HOST_MARKER_KINDS[match.lastgroup]
        diagnostics.append(
            _diagnostic(
                path,
                _line_number(source, match.start()),
                f"{kind} {match.group()} is outside the host facade",
            )
        )
    return diagnostics


def _forbidden_imports(path: PurePosixPath) -> tuple[str, ...]:
    normalized = path.as_posix()
    if _is_domain_source(path):
        return FORBIDDEN_DOMAIN_IMPORTS
    if normalized.startswith("crates/unica-application/src/application/"):
        return FORBIDDEN_APPLICATION_IMPORTS
    if normalized.startswith(("crates/unica-coder/src/infrastructure/", "crates/unica-daemon/src/infrastructure/")):
        return FORBIDDEN_INFRASTRUCTURE_IMPORTS
    return ()


def _layer_name(path: PurePosixPath) -> str:
    normalized = path.as_posix()
    if _is_domain_source(path):
        return "domain"
    for layer in ("domain", "application", "infrastructure"):
        if f"/src/{layer}/" in normalized:
            return layer
    return "application"


def _dependency_diagnostics(path: PurePosixPath, source: str, masked: str) -> list[str]:
    forbidden_imports = _forbidden_imports(path)
    if not forbidden_imports:
        return []

    layer = _layer_name(path)
    diagnostics: list[str] = []
    for index, prefix, module in _direct_layer_references(masked):
        if module in forbidden_imports:
            diagnostics.append(
                _diagnostic(
                    path,
                    _line_number(source, index),
                    f"{layer} must not reference {prefix}::{module}",
                )
            )
    for index, prefix, module in _grouped_layer_references(masked):
        if module in forbidden_imports:
            diagnostics.append(
                _diagnostic(
                    path,
                    _line_number(source, index),
                    f"{layer} must not reference {prefix}::{module}",
                )
            )
    return diagnostics


def _std_root_pattern(root: str) -> str:
    return rf"(?<!\w)(?:::)?{re.escape(root)}(?!\w)"


def _grouped_use_pattern(roots: tuple[str, ...], suffix: str = "") -> re.Pattern[str]:
    root_options = "|".join(_std_root_pattern(root) for root in roots)
    return re.compile(rf"(?:{root_options})\s*::{suffix}\s*\{{")


def _grouped_use_entries(
    masked: str, grouped_use_pattern: re.Pattern[str]
) -> list[tuple[int, str]]:
    entries: list[tuple[int, str]] = []
    for grouped_use in grouped_use_pattern.finditer(masked):
        opening_brace = grouped_use.end() - 1
        entries.extend(_grouped_entries_at(masked, opening_brace))
    return entries


_GROUP_DELIMITER = re.compile(r"[{},]")


def _grouped_entries_at(masked: str, opening_brace: int) -> list[tuple[int, str]]:
    entries: list[tuple[int, str]] = []
    entry_start = opening_brace + 1
    depth = 1
    index = entry_start
    while index < len(masked) and depth:
        # Only braces and commas change the walk: jump straight to the next one.
        found = _GROUP_DELIMITER.search(masked, index)
        if found is None:
            break
        index = found.start()
        char = masked[index]
        if char == "{":
            depth += 1
        elif char == "}":
            depth -= 1
            if depth == 0:
                entries.append((entry_start, masked[entry_start:index]))
                break
        elif char == "," and depth == 1:
            entries.append((entry_start, masked[entry_start:index]))
            entry_start = index + 1
        index += 1
    return entries


def _grouped_layer_references(masked: str) -> list[tuple[int, str, str]]:
    references: list[tuple[int, str, str]] = []
    for prefix in ("crate", "super"):
        roots = (prefix, *_root_aliases(masked, prefix))
        for entry_start, entry in _grouped_use_entries(
            masked, _grouped_use_pattern(roots)
        ):
            module = re.match(
                r"\s*(?P<module>application|infrastructure|interfaces)\b", entry
            )
            if module is not None:
                references.append(
                    (
                        entry_start + module.start("module"),
                        prefix,
                        module.group("module"),
                    )
                )
    return references


def _direct_layer_references(masked: str) -> list[tuple[int, str, str]]:
    references: list[tuple[int, str, str]] = []
    for prefix in ("crate", "super"):
        roots = (prefix, *_root_aliases(masked, prefix))
        root_options = "|".join(_std_root_pattern(root) for root in roots)
        reference = re.compile(
            rf"(?:{root_options})\s*::\s*"
            r"(?P<module>application|infrastructure|interfaces)\b"
        )
        references.extend(
            (match.start(), prefix, match.group("module"))
            for match in reference.finditer(masked)
        )
    return references


def _std_os_references(masked: str) -> list[int]:
    # Every form below names the module as a whole word.
    if OS_MODULE.search(masked) is None:
        return []
    roots = ("std", *_std_root_aliases(masked))
    root_options = "|".join(_std_root_pattern(root) for root in roots)
    direct_reference = re.compile(rf"(?:{root_options})\s*::\s*os\b")
    references = {match.start() for match in direct_reference.finditer(masked)}
    for entry_start, entry in _grouped_use_entries(
        masked, _grouped_use_pattern(roots)
    ):
        os_entry = re.match(r"\s*(?P<module>os)\b", entry)
        if os_entry is None:
            continue

        direct_module = re.match(
            rf"\s*os\s*::\s*(?P<module>{RUST_IDENTIFIER_PATTERN})\b", entry
        )
        if direct_module is not None:
            references.add(entry_start + direct_module.start("module"))
            continue

        nested_entries = _grouped_use_entries(entry, re.compile(r"\bos\s*::\s*\{"))
        if nested_entries:
            for nested_start, nested_entry in nested_entries:
                module = re.match(
                    rf"\s*(?P<module>{RUST_IDENTIFIER_PATTERN})\b", nested_entry
                )
                if module is not None:
                    references.add(entry_start + nested_start + module.start("module"))
            continue

        references.add(entry_start + os_entry.start("module"))

    return sorted(references)


def _root_aliases(masked: str, root: str) -> tuple[str, ...]:
    """Return unambiguous one-hop aliases without guessing across Rust scopes."""
    return tuple(
        sorted(
            alias
            for alias, sources in _alias_sources(masked).items()
            if sources == {root}
        )
    )


@functools.lru_cache(maxsize=4)
def _alias_sources(masked: str) -> dict[str, set[str]]:
    """Aliases of one masked file; cached, since every root asks for them. Read-only."""
    aliases: dict[str, set[str]] = {}

    def record(source: str, alias: str) -> None:
        aliases.setdefault(alias, set()).add(_unqualified_root(source))

    use_path = (
        rf"(?:::)?{RUST_IDENTIFIER_PATTERN}"
        rf"(?:\s*::\s*{RUST_IDENTIFIER_PATTERN})*"
    )
    direct_alias = re.compile(
        rf"\buse\s+(?P<source>{use_path})\s+as\s+"
        rf"(?P<alias>{RUST_IDENTIFIER_PATTERN})\s*;"
    )
    for match in direct_alias.finditer(masked):
        record(match.group("source"), match.group("alias"))

    extern_alias = re.compile(
        rf"\bextern\s+crate\s+(?P<source>{RUST_IDENTIFIER_PATTERN})\s+as\s+"
        rf"(?P<alias>{RUST_IDENTIFIER_PATTERN})\s*;"
    )
    for match in extern_alias.finditer(masked):
        record(match.group("source"), match.group("alias"))

    grouped_root = re.compile(rf"\buse\s+(?P<source>{use_path})\s*::\s*\{{")
    for grouped_use in grouped_root.finditer(masked):
        for _, entry in _grouped_entries_at(masked, grouped_use.end() - 1):
            alias = re.match(
                rf"\s*self\s+as\s+(?P<alias>{RUST_IDENTIFIER_PATTERN})\s*$",
                entry,
            )
            if alias is not None:
                record(grouped_use.group("source"), alias.group("alias"))

    for _, entry in _grouped_use_entries(masked, re.compile(r"\buse\s*\{")):
        alias = re.match(
            rf"\s*(?P<source>{use_path})\s+as\s+"
            rf"(?P<alias>{RUST_IDENTIFIER_PATTERN})\s*$",
            entry,
        )
        if alias is not None:
            record(alias.group("source"), alias.group("alias"))

    return aliases


def _unqualified_root(root: str) -> str:
    root = re.sub(r"\s+", "", root)
    if root.startswith("::"):
        root = root[2:]
    return root


def _std_root_aliases(masked: str) -> tuple[str, ...]:
    return _root_aliases(masked, "std")


def _windows_sys_references(masked: str) -> list[int]:
    if "windows_sys" not in masked:
        return []
    references = {
        match.start("crate") for match in WINDOWS_SYS_PATH.finditer(masked)
    }
    references.update(
        match.start("crate") for match in WINDOWS_SYS_ROOT_IMPORT.finditer(masked)
    )
    for entry_start, entry in _grouped_use_entries(masked, re.compile(r"\buse\s*\{")):
        root_import = re.match(
            r"\s*(?:::)?(?P<crate>windows_sys)\b",
            entry,
        )
        if root_import is not None:
            references.add(entry_start + root_import.start("crate"))
    return sorted(references)


def _direct_std_io_roots(masked: str, roots: tuple[str, ...]) -> list[tuple[int, str]]:
    references: list[tuple[int, str]] = []
    for root in roots:
        root_reference = re.compile(
            rf"{_std_root_pattern(root)}\s*::\s*(?P<module>fs|env|process)\b"
        )
        references.extend(
            (match.start(), match.group("module")) for match in root_reference.finditer(masked)
        )
    return references


def _grouped_std_io_roots(masked: str, roots: tuple[str, ...]) -> list[tuple[int, str]]:
    """Return top-level fs/env/process entries from grouped std use statements."""
    references: list[tuple[int, str]] = []
    for entry_start, entry in _grouped_use_entries(masked, _grouped_use_pattern(roots)):
        module = re.match(r"\s*(?P<module>[A-Za-z_][A-Za-z0-9_]*)\b", entry)
        if module is not None and module.group("module") in DOMAIN_STD_IO_MODULES:
            references.append((entry_start + module.start("module"), module.group("module")))
    return references


def _path_type_aliases(masked: str, roots: tuple[str, ...]) -> tuple[str, ...]:
    aliases: set[str] = set()
    root_options = "|".join(_std_root_pattern(root) for root in roots)
    direct_alias = re.compile(
        rf"(?:{root_options})\s*::\s*path\s*::\s*"
        rf"(?:PathBuf|Path)\s+as\s+(?P<alias>{RUST_IDENTIFIER_PATTERN})"
        r"(?=\s*[,};])"
    )
    aliases.update(match.group("alias") for match in direct_alias.finditer(masked))

    grouped_path_use = _grouped_use_pattern(roots, r"\s*path\s*::")
    for _, entry in _grouped_use_entries(masked, grouped_path_use):
        alias = re.match(
            rf"\s*(?:PathBuf|Path)\s+as\s+(?P<alias>{RUST_IDENTIFIER_PATTERN})\s*$",
            entry,
        )
        if alias is not None:
            aliases.add(alias.group("alias"))

    for _, entry in _grouped_use_entries(masked, _grouped_use_pattern(roots)):
        alias = re.match(
            r"\s*path\s*::\s*(?:PathBuf|Path)\s+as\s+"
            rf"(?P<alias>{RUST_IDENTIFIER_PATTERN})\s*$",
            entry,
        )
        if alias is not None:
            aliases.add(alias.group("alias"))
            continue

        nested_path_group = re.match(r"\s*path\s*::\s*\{(?P<body>.*)\}\s*$", entry, re.DOTALL)
        if nested_path_group is not None:
            aliases.update(
                match.group("alias")
                for match in re.finditer(
                    r"\b(?:PathBuf|Path)\s+as\s+"
                    rf"(?P<alias>{RUST_IDENTIFIER_PATTERN})(?!\w)",
                    nested_path_group.group("body"),
                )
            )
    return tuple(sorted(aliases))


def _path_io_ufcs_method_pattern(
    type_names: tuple[str, ...], roots: tuple[str, ...]
) -> re.Pattern[str]:
    type_options = "|".join(re.escape(type_name) for type_name in type_names)
    root_options = "|".join(_std_root_pattern(root) for root in roots)
    qualified_std_path = (
        rf"(?:{root_options})\s*::\s*path\s*::\s*(?:PathBuf|Path)"
    )
    return re.compile(
        rf"(?<!\w)(?:"
        rf"<\s*(?:(?:{type_options})(?!\w)|{qualified_std_path})\s*>|"
        rf"(?:{type_options})(?!\w)"
        rf")\s*::\s*"
        rf"(?P<method>{DOMAIN_PATH_IO_METHOD_PATTERN})(?!\w)"
    )


def _domain_io_diagnostics(path: PurePosixPath, source: str, masked: str) -> list[str]:
    if _is_domain_source(path):
        return (_std_io_diagnostics(path, source, masked, "domain", DOMAIN_STD_IO_MODULES)
                + _file_crate_diagnostics(path, source, masked, "domain"))
    if _is_file_io_free_source(path):
        return (_std_io_diagnostics(path, source, masked, "component", frozenset({"fs"}))
                + _file_crate_diagnostics(path, source, masked, "component"))
    return []


def _file_crate_diagnostics(path: PurePosixPath, source: str, masked: str, layer: str) -> list[str]:
    # A module of the package that happens to share a crate name is its own code.
    local = set(re.findall(r"\bmod\s+(" + RUST_IDENTIFIER_PATTERN + r")", masked))
    # `use walkdir::WalkDir` is both an import and a path: report the line once.
    found = {(_line_number(source, match.start()), "tokio::fs" if match.group("module") else match.group("crate"))
             for match in FILE_IO_CRATE_PATH.finditer(masked)}
    found |= {(_line_number(source, match.start()), match.group("crate")) for match in FILE_IO_CRATE_IMPORT.finditer(masked)}
    # `use tokio::{io::{AsyncReadExt}, fs}`: only a top-level entry names the module.
    for match in TOKIO_GROUP.finditer(masked):
        depth, entry = 0, ""
        for character in masked[match.end() - 1:]:
            depth += {"{": 1, "}": -1}.get(character, 0)
            if depth == 1 and character not in "{,":
                entry += character
            if depth == 1 and character == "," or depth == 0:
                if re.fullmatch(r"\s*fs\b.*", entry, re.DOTALL):
                    found.add((_line_number(source, match.start()), "tokio::fs"))
                entry = ""
            if depth == 0:
                break
    return [_diagnostic(path, line, f"{layer} must not use file crate {crate}")
            for line, crate in sorted(found) if crate not in local]


def _dependency_tables(manifest: dict) -> list[tuple[str, dict]]:
    """Normal and build dependency tables; tests in `tests/` may use dev-dependencies."""
    tables = [(kind, manifest.get(kind, {})) for kind in ("dependencies", "build-dependencies")]
    for target, section in manifest.get("target", {}).items():
        tables += [(f"target.{target}.{kind}", section.get(kind, {})) for kind in ("dependencies", "build-dependencies")]
    return tables


def check_manifest(path: str, text: str, workspace_dependencies: Mapping[str, object]) -> list[str]:
    """Refuse third-party file crates in a file-IO-free package manifest."""
    manifest = tomllib.loads(text)
    name = manifest.get("package", {}).get("name", "")
    if not isinstance(name, str) or not is_file_io_free_package(name):
        return []
    diagnostics = []
    # A renamed dev-dependency would hide a file crate from the `src/` text guard.
    for kind, table in [(kind, manifest.get(kind, {})) for kind in ("dev-dependencies",)] + [
            (f"target.{target}.dev-dependencies", section.get("dev-dependencies", {}))
            for target, section in manifest.get("target", {}).items()]:
        for key, specification in sorted(table.items()):
            specification = specification if isinstance(specification, dict) else {}
            inherited = workspace_dependencies.get(key, {}) if specification.get("workspace") else {}
            inherited = inherited if isinstance(inherited, dict) else {}
            crate = specification.get("package") or inherited.get("package") or key
            if crate != key and crate in FILE_IO_CRATES:
                diagnostics.append(f"{path}:0: {name} must not rename file crate {crate} as {key} in [{kind}]")
    # `[features]` may open a dependency's file module: `tokio/fs`, `tokio?/fs`.
    enabled: dict[str, set[str]] = {}
    for entries in manifest.get("features", {}).values():
        for entry in entries if isinstance(entries, list) else []:
            dependency, separator, feature = str(entry).partition("/")
            if separator:
                enabled.setdefault(dependency.rstrip("?"), set()).add(feature)
    for kind, table in _dependency_tables(manifest):
        for key, specification in sorted(table.items()):
            specification = specification if isinstance(specification, dict) else {}
            inherited = workspace_dependencies.get(key, {}) if specification.get("workspace") else {}
            inherited = inherited if isinstance(inherited, dict) else {}
            crate = specification.get("package") or inherited.get("package") or key
            features = set(specification.get("features", [])) | set(inherited.get("features", [])) | enabled.get(key, set())
            opened = FILE_IO_FEATURES.get(crate, frozenset()) & features
            if crate in FILE_IO_CRATES or opened:
                detail = f" with feature {', '.join(sorted(opened))}" if opened else ""
                diagnostics.append(f"{path}:0: {name} must not depend on file crate {crate}{detail} in [{kind}]")
    return diagnostics


def _std_io_diagnostics(
    path: PurePosixPath, source: str, masked: str, layer: str, modules: frozenset[str]
) -> list[str]:
    diagnostics: list[str] = []
    std_roots = ("std", *_std_root_aliases(masked))
    for index, module in _direct_std_io_roots(masked, std_roots):
        if module in modules:
            diagnostics.append(
                _diagnostic(
                    path,
                    _line_number(source, index),
                    f"{layer} must not access std::{module} directly",
                )
            )

    for index, module in _grouped_std_io_roots(masked, std_roots):
        if module in modules:
            diagnostics.append(
                _diagnostic(
                    path,
                    _line_number(source, index),
                    f"{layer} must not access std::{module} directly",
                )
            )

    path_type_names = ("Path", "PathBuf", *_path_type_aliases(masked, std_roots))
    for method_call in _path_io_ufcs_method_pattern(path_type_names, std_roots).finditer(masked):
        method = method_call.group("method")
        diagnostics.append(
            _diagnostic(
                path,
                _line_number(source, method_call.start()),
                f"{layer} must not call filesystem method .{method} directly",
            )
        )
    return diagnostics


def check_source(path: str, source: str) -> list[str]:
    """Return stable boundary diagnostics for one repository-relative Rust file."""
    repository_path = _repository_path(path)
    if repository_path.suffix != ".rs":
        raise ValueError(f"path must name a Rust source file: {path}")
    masked = _mask_non_code(source)
    diagnostics = (
        _platform_diagnostics(repository_path, source, masked)
        + _host_diagnostics(repository_path, source)
        + _dependency_diagnostics(repository_path, source, masked)
        + _domain_io_diagnostics(repository_path, source, masked)
    )
    return sorted(diagnostics, key=lambda diagnostic: int(diagnostic.split(":", 2)[1]))


def check_sources(sources: Mapping[str, str]) -> list[str]:
    """Return diagnostics sorted by repository path and then source line."""
    diagnostics: list[str] = []
    for path in sorted(sources):
        diagnostics.extend(check_source(path, sources[path]))
    return diagnostics


def collect_repository_sources(repo_root: Path) -> dict[str, str]:
    """Read tracked and nonignored untracked Rust sources without walking build output."""
    result = subprocess.run(
        [
            "git",
            "-C",
            str(repo_root),
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            "*.rs",
        ],
        text=False,
        capture_output=True,
        check=True,
    )
    sources: dict[str, str] = {}
    for raw_path in sorted(set(result.stdout.split(b"\0")) - {b""}):
        path = raw_path.decode("utf-8")
        absolute_path = repo_root / path
        if absolute_path.is_file():
            sources[path] = absolute_path.read_text(encoding="utf-8")
    return sources


def collect_repository_manifests(repo_root: Path) -> tuple[dict[str, str], dict[str, object]]:
    """Package manifests under `crates/` and the root workspace dependency table."""
    result = subprocess.run(["git", "-C", str(repo_root), "ls-files", "-z", "--", "crates/*/Cargo.toml"],
                            text=False, capture_output=True, check=True)
    root_manifest = repo_root / "Cargo.toml"
    root = tomllib.loads(root_manifest.read_text(encoding="utf-8")) if root_manifest.is_file() else {}
    # Как Cargo: `exclude` снимает каталог с членства, и он не пакет продукта.
    excluded = set(root.get("workspace", {}).get("exclude", []))
    manifests = {raw.decode("utf-8"): (repo_root / raw.decode("utf-8")).read_text(encoding="utf-8")
                 for raw in sorted(set(result.stdout.split(b"\0")) - {b""})
                 if str(PurePosixPath(raw.decode("utf-8")).parent) not in excluded}
    return manifests, root.get("workspace", {}).get("dependencies", {})


def file_io_free_packages(repo_root: Path) -> dict[str, str]:
    """Package name → repository directory of every file-IO-free package."""
    use_declarations(repo_root)
    manifests, _ = collect_repository_manifests(repo_root)
    found = {name: str(PurePosixPath(path).parent) for path, text in manifests.items()
             if isinstance(name := tomllib.loads(text).get("package", {}).get("name", ""), str)}
    return {name: found[name] for name in sorted(found) if is_file_io_free_package(name)}


def file_io_declaration_errors(manifests: dict[str, str]) -> list[str]:
    """A package that says nothing about file IO would stay outside this guard unnoticed."""
    errors: list[str] = []
    for path, text in sorted(manifests.items()):
        package = tomllib.loads(text).get("package", {})
        name = package.get("name", "")
        declared = package.get("metadata", {}).get("unica", {}).get("file-io")
        required = required_file_io(name)
        if declared not in FILE_IO_LEVELS:
            errors.append(f'{path}: declare file-io under [package.metadata.unica]: "domain" uses neither std::fs nor std::env nor std::process, "none" reads files only through workspace ports, "owned" may touch the file system directly')
        elif FILE_IO_LEVELS[declared] < FILE_IO_LEVELS[required]:
            errors.append(f"{path}: file-io {declared} lifts a restriction this guard holds for {name}, which stays at least {required}; only DOMAIN_FLOOR or FILE_IO_FLOOR in this guard lift it")
    return errors


def check_repository(repo_root: Path) -> list[str]:
    use_declarations(repo_root)
    manifests, workspace_dependencies = collect_repository_manifests(repo_root)
    manifest_diagnostics = [diagnostic for path in sorted(manifests)
                            for diagnostic in check_manifest(path, manifests[path], workspace_dependencies)]
    return check_sources(collect_repository_sources(repo_root)) + manifest_diagnostics


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo-root", type=Path, default=Path("."))
    parser.add_argument("--file-io-free-packages", action="store_true",
                        help="print the packages the Clippy file-IO pass covers, one per line")
    args = parser.parse_args()
    if args.file_io_free_packages:
        print("\n".join(file_io_free_packages(args.repo_root.resolve())))
        return 0

    try:
        root = args.repo_root.resolve()
        diagnostics = file_io_declaration_errors(collect_repository_manifests(root)[0]) + check_repository(root)
    except (OSError, subprocess.CalledProcessError, UnicodeDecodeError, ValueError, tomllib.TOMLDecodeError) as error:
        print(f"rust platform boundary error: {error}", file=sys.stderr)
        return 1

    for diagnostic in diagnostics:
        print(diagnostic)
    return 1 if diagnostics else 0


if __name__ == "__main__":
    raise SystemExit(main())
