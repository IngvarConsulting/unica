from __future__ import annotations

import importlib.util
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path, PurePosixPath


REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT_PATH = REPO_ROOT / "scripts" / "ci" / "check-rust-platform-boundary.py"


def load_checker_module():
    spec = importlib.util.spec_from_file_location("rust_platform_boundary", SCRIPT_PATH)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"failed to load {SCRIPT_PATH}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class RustPlatformBoundaryTests(unittest.TestCase):
    def test_applied_builder_has_domain_guards_in_every_source_file(self) -> None:
        checker = load_checker_module()
        self.assertIn("unica-bsl-applied", checker.file_io_free_packages(REPO_ROOT))
        for filename in ("lib.rs", "doc.rs", "facts.rs", "tests.rs", "arbitrary_name.rs"):
            for module in ("fs", "env", "process"):
                with self.subTest(filename=filename, module=module):
                    diagnostics = checker.check_source(
                        f"crates/unica-bsl-applied/src/{filename}", f"use std::{module};")
                    self.assertEqual(len(diagnostics), 1, diagnostics)
                    self.assertIn(f"domain must not access std::{module} directly", diagnostics[0])
        self.assertEqual(checker.check_source("crates/unica-bsl-applied/src/lib.rs",
                         "use std::path::Path; fn join(p: &Path) { let _ = p.join(\"x\"); }"), [])

    def test_moved_semantic_packages_keep_domain_io_and_dependency_guards(self) -> None:
        """rule: INV.APP.DOMAIN-INPUTS"""
        checker = load_checker_module()
        for owner in (
            "unica-address", "unica-source-contract", "unica-operation-contract",
            "unica-metadata", "unica-forms", "unica-roles", "unica-dcs",
            "unica-xdto", "unica-templates", "unica-bsl", "unica-bsl-applied", "unica-bindings", "unica-documentation",
        ):
            with self.subTest(owner=owner):
                path = f"crates/{owner}/src/lib.rs"
                diagnostics = checker.check_source(path, "use std::fs;\nuse crate::infrastructure::writer;\n")
                self.assertEqual(len(diagnostics), 2, diagnostics)
                self.assertIn("domain must not access std::fs directly", diagnostics[0])
                self.assertIn("domain must not reference crate::infrastructure", diagnostics[1])
                self.assertEqual(checker.check_source(path, "use std::path::Path;\n// std::fs::read(path)\n"), [])
        for owner in ("unica-code-intelligence", "unica-diagnostics"):
            model = f"crates/{owner}/src/model/mod.rs"
            self.assertEqual(len(checker.check_source(model, "use std::fs;")), 1)
            # Coordinators retain their former application role; test fixtures
            # may obtain a temporary path without becoming a domain IO escape.
            application = f"crates/{owner}/src/coordinator.rs"
            self.assertEqual(checker.check_source(application, "let root = std::env::temp_dir();"), [])
        # Retained-workspace and process implementations own their IO.
        for owner in ("unica-workspace", "unica-process"):
            self.assertEqual(checker.check_source(f"crates/{owner}/src/lib.rs", "use std::fs;"), [])

    def test_file_io_free_sources_refuse_third_party_file_crates(self) -> None:
        """rule: INV.APP.DOMAIN-INPUTS"""
        checker = load_checker_module()
        source = (
            "use walkdir::WalkDir;\n"
            "let entries = ::fs_err::read_dir(root)?;\n"
            "tokio::fs::read(path).await?;\n"
            "extern crate tempfile;\n"
            "let mine = myglob::open();\n"
            "// walkdir::WalkDir::new(root)\n"
            "let text = \"tokio::fs\";\n"
            "tokio::spawn(task);\n"
            "use tokio::{io::{AsyncReadExt}, fs as files};\n"
            "mod glob;\n"
            "let matched = glob::matches(name);\n"
        )
        for path, layer in (("crates/unica-forms-designer/src/codec.rs", "component"),
                            ("crates/unica-metadata/src/lib.rs", "domain")):
            with self.subTest(path=path):
                self.assertEqual(checker.check_source(path, source), [
                    f"{path}:1: {layer} must not use file crate walkdir",
                    f"{path}:2: {layer} must not use file crate fs_err",
                    f"{path}:3: {layer} must not use file crate tokio::fs",
                    f"{path}:4: {layer} must not use file crate tempfile",
                    f"{path}:9: {layer} must not use file crate tokio::fs",
                ])
        for clean in ("use tokio::{sync::Mutex, fs_helper};\n", "use tokio::{io::{fs}, sync};\n"):
            self.assertEqual(checker.check_source("crates/unica-dcs/src/lib.rs", clean), [], clean)
        # Integration tests and other packages keep their file crates.
        self.assertEqual(checker.check_source("crates/unica-forms-designer/tests/io.rs", source), [])
        self.assertEqual(checker.check_source("crates/unica-workspace/src/walk.rs", source), [])

    def test_file_io_free_manifests_refuse_file_crate_dependencies(self) -> None:
        """rule: INV.APP.DOMAIN-INPUTS"""
        checker = load_checker_module()
        workspace = {"tokio": {"version": "1", "features": ["rt", "fs"]}, "plain": {"version": "1"},
                     "renamed": {"version": "2", "package": "walkdir"}}
        manifest = (
            '[package]\nname = "unica-xdto-designer"\n'
            '[dependencies]\nwalkdir = "2"\nfs = { package = "fs-err", version = "2" }\nplain = { workspace = true }\n'
            'tokio = { workspace = true }\nrenamed = { workspace = true }\n'
            '[build-dependencies]\nglob = "0.3"\n'
            '[target.\'cfg(unix)\'.dependencies]\nnotify = "6"\n'
            '[dev-dependencies]\ntempfile = "3"\n'
        )
        path = "crates/unica-xdto-designer/Cargo.toml"
        self.assertEqual(checker.check_manifest(path, manifest, workspace), [
            f"{path}:0: unica-xdto-designer must not depend on file crate fs-err in [dependencies]",
            f"{path}:0: unica-xdto-designer must not depend on file crate walkdir in [dependencies]",
            f"{path}:0: unica-xdto-designer must not depend on file crate tokio with feature fs in [dependencies]",
            f"{path}:0: unica-xdto-designer must not depend on file crate walkdir in [dependencies]",
            f"{path}:0: unica-xdto-designer must not depend on file crate glob in [build-dependencies]",
            f"{path}:0: unica-xdto-designer must not depend on file crate notify in [target.cfg(unix).dependencies]",
        ])
        # A feature may open tokio's file module; a renamed dev-dependency would hide a file crate.
        opened = ('[package]\nname = "unica-dcs"\n[dependencies]\ntokio = { version = "1", optional = true }\n'
                  '[features]\nasync = ["tokio?/fs"]\n[dev-dependencies]\nwd = { package = "walkdir", version = "2" }\n'
                  'tempfile = "3"\n')
        self.assertEqual(checker.check_manifest("crates/unica-dcs/Cargo.toml", opened, {}), [
            "crates/unica-dcs/Cargo.toml:0: unica-dcs must not rename file crate walkdir as wd in [dev-dependencies]",
            "crates/unica-dcs/Cargo.toml:0: unica-dcs must not depend on file crate tokio with feature fs in [dependencies]",
        ])
        # tokio without its file module, and any crate in a package that may do file IO, pass.
        quiet = '[package]\nname = "unica-operations"\n[dependencies]\ntokio = { version = "1", features = ["rt", "sync"] }\n'
        self.assertEqual(checker.check_manifest("crates/unica-operations/Cargo.toml", quiet, {}), [])
        free = manifest.replace("unica-xdto-designer", "unica-workspace")
        self.assertEqual(checker.check_manifest("crates/unica-workspace/Cargo.toml", free, workspace), [])

    def test_file_io_free_package_list_follows_the_source_boundary(self) -> None:
        """rule: INV.APP.DOMAIN-INPUTS"""
        checker = load_checker_module()
        packages = checker.file_io_free_packages(REPO_ROOT)
        self.assertIn("unica-address", packages)
        self.assertIn("unica-forms-designer", packages)
        self.assertIn("unica-operations", packages)
        self.assertNotIn("unica-workspace", packages)
        # The Clippy pass covers exactly the packages whose `src/` the text guard bounds.
        for name, directory in packages.items():
            with self.subTest(package=name):
                source = PurePosixPath(directory, "src", "lib.rs")
                self.assertTrue(checker._is_file_io_free_source(source) or checker._is_domain_source(source))

    def test_codecs_and_engines_reach_files_only_through_workspace(self) -> None:
        """rule: INV.APP.DOMAIN-INPUTS"""
        checker = load_checker_module()
        owners = (
            "unica-dcs-designer", "unica-forms-designer", "unica-metadata-designer",
            "unica-roles-designer", "unica-source-designer", "unica-templates-designer",
            "unica-xdto-designer", "unica-future-designer",
            "unica-operations", "unica-navigation", "unica-diagnostics",
            "unica-code-intelligence", "unica-xml-format", "unica-work-control",
        )
        source = (
            "use std::fs;\n"
            "use std::{fs::File, io};\n"
            "let text = ::std::fs::read_to_string(path)?;\n"
            "use std as rust_std;\n"
            "rust_std::fs::write(path, bytes)?;\n"
            "Path::exists(path);\n"
            "<std::path::PathBuf>::canonicalize(&path);\n"
        )
        for owner in owners:
            with self.subTest(owner=owner):
                path = f"crates/{owner}/src/codec/read.rs"
                self.assertEqual(
                    checker.check_source(path, source),
                    [
                        f"{path}:1: component must not access std::fs directly",
                        f"{path}:2: component must not access std::fs directly",
                        f"{path}:3: component must not access std::fs directly",
                        f"{path}:5: component must not access std::fs directly",
                        f"{path}:6: component must not call filesystem method .exists directly",
                        f"{path}:7: component must not call filesystem method .canonicalize directly",
                    ],
                )
                # Only file IO is withdrawn; clocks, process identity and
                # workspace-reader methods stay with these components.
                self.assertEqual(
                    checker.check_source(
                        path,
                        "let id = std::process::id();\n"
                        "let root = std::env::temp_dir();\n"
                        "reader.canonicalize(&path)?;\n"
                        "let joined = Path::new(root).join(name);\n"
                        "// std::fs::read(path)\n"
                        'const S: &str = "std::fs::write";\n',
                    ),
                    [],
                )
                # Integration targets outside src/ build fixtures on disk.
                self.assertEqual(checker.check_source(f"crates/{owner}/tests/case.rs", "use std::fs;"), [])
        for neighbour in ("unica-designer", "designer-unica-forms", "unica-designer-layout"):
            self.assertEqual(checker.check_source(f"crates/{neighbour}/src/lib.rs", "use std::fs;"), [])

    def test_platform_implementation_module_is_private_even_for_an_authorized_owner(self) -> None:
        """rule: INV.PLATFORM.OS-BEHIND-FACADE"""
        checker = load_checker_module()
        for declaration in ("pub mod platform;", "pub mod platform {}"):
            with self.subTest(declaration=declaration):
                self.assertEqual(
                    checker.check_source("crates/unica-process/src/lib.rs", declaration),
                    ["crates/unica-process/src/lib.rs:1: platform implementation module must be private"],
                )
        self.assertEqual(checker.check_source("crates/unica-process/src/lib.rs", "mod platform;"), [])
        self.assertEqual(checker.check_source("crates/unica-process/src/lib.rs", "pub(crate) mod platform;"), [])
        self.assertEqual(checker.check_source("crates/unica-process/src/lib.rs", '// pub mod platform;\nconst S: &str = "pub mod platform;";'), [])

    def test_component_platform_facades_have_closed_owners_and_no_path_exemptions(self) -> None:
        """rule: INV.PLATFORM.OS-BEHIND-FACADE"""
        checker = load_checker_module()
        source = '#[cfg(unix)]\nuse std::os::unix::fs::PermissionsExt;\n'
        for owner in (
            "unica-bootstrap", "unica-process", "unica-workspace",
            "unica-artifact-delivery",
        ):
            with self.subTest(owner=owner):
                self.assertEqual(checker.check_source(f"crates/{owner}/src/platform/unix.rs", source), [])
        self.assertEqual(checker.check_source("crates/unica-coder/src/infrastructure/platform/unix.rs", source), [])
        for path in (
            "crates/unica-coder/src/platform/unix.rs",
            "crates/unica-forms/src/platform/unix.rs",
            "crates/unica-process-extra/src/platform/unix.rs",
            "crates/unica-process/src/platform.rs",
            "crates/unica-process/src/handler/unix.rs",
            "crates/unica-process/src/handler/platform/unix.rs",
        ):
            with self.subTest(path=path):
                self.assertEqual(len(checker.check_source(path, source)), 2)

    def test_rejects_platform_constructs_outside_facade_with_stable_lines(self) -> None:
        """rule: INV.PLATFORM.OS-BEHIND-FACADE"""
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-coder/src/infrastructure/process.rs",
            "#[cfg(windows)]\n"
            "use std::os::unix::fs::PermissionsExt;\n"
            "use windows_sys::Win32::Foundation::HANDLE;\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-coder/src/infrastructure/process.rs:1: "
                "OS-specific cfg condition is outside a platform facade",
                "crates/unica-coder/src/infrastructure/process.rs:2: "
                "std::os platform module is outside a platform facade",
                "crates/unica-coder/src/infrastructure/process.rs:3: "
                "windows_sys is outside a platform facade",
            ],
        )

    def test_allows_platform_constructs_only_in_facades_and_nested_platform_tests(self) -> None:
        """rule: INV.PLATFORM.OS-BEHIND-FACADE"""
        checker = load_checker_module()
        source = (
            "#[cfg(target_os = \"windows\")]\n"
            "use std::os::windows::io::AsRawHandle;\n"
            "use windows_sys::Win32::Foundation::HANDLE;\n"
        )

        self.assertEqual(
            checker.check_source(
                "crates/unica-coder/src/infrastructure/platform/windows.rs", source
            ),
            [],
        )
        self.assertEqual(
            checker.check_source("crates/unica-coder/tests/platform/windows.rs", source),
            [],
        )

    def test_rejects_top_level_platform_test_file(self) -> None:
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-coder/tests/platform.rs",
            "#[cfg(unix)]\nuse std::os::unix::fs::PermissionsExt;\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-coder/tests/platform.rs:1: "
                "OS-specific cfg condition is outside a platform facade",
                "crates/unica-coder/tests/platform.rs:2: "
                "std::os platform module is outside a platform facade",
            ],
        )

    def test_rejects_grouped_and_nested_std_os_modules(self) -> None:
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-coder/src/infrastructure/process.rs",
            "use std::{os::unix::fs::PermissionsExt};\n"
            "use std::os::{freebsd::ffi::OsStrExt};\n"
            "use std::{\n"
            "    os::{\n"
            "        redox::fs::MetadataExt,\n"
            "        solaris::fs::MetadataExt as SolarisMetadataExt,\n"
            "    },\n"
            "};\n",
        )

        self.assertEqual(
            diagnostics,
            [
                f"crates/unica-coder/src/infrastructure/process.rs:{line}: "
                "std::os platform module is outside a platform facade"
                for line in (1, 2, 5, 6)
            ],
        )

    def test_rejects_std_os_through_direct_and_grouped_std_aliases(self) -> None:
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-coder/src/infrastructure/process.rs",
            "use std as platform_std;\n"
            "use self::platform_std::os::unix::fs::PermissionsExt;\n"
            "use std::{self as grouped_std};\n"
            "use grouped_std::{os::windows::io::AsRawHandle};\n"
            "extern crate std as extern_std;\n"
            "use extern_std::os::linux::fs::MetadataExt;\n"
            "use {std as outer_std};\n"
            "use outer_std::os::macos::fs::MetadataExt as MacMetadataExt;\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-coder/src/infrastructure/process.rs:2: "
                "std::os platform module is outside a platform facade",
                "crates/unica-coder/src/infrastructure/process.rs:4: "
                "std::os platform module is outside a platform facade",
                "crates/unica-coder/src/infrastructure/process.rs:6: "
                "std::os platform module is outside a platform facade",
                "crates/unica-coder/src/infrastructure/process.rs:8: "
                "std::os platform module is outside a platform facade",
            ],
        )

    def test_alias_shadowing_does_not_cross_lexical_scopes(self) -> None:
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-coder/src/infrastructure/process.rs",
            "mod local { pub mod os { pub fn inspect() {} } }\n"
            "fn first() { use std as scoped; let _ = scoped::mem::size_of::<u8>(); }\n"
            "fn second() { use crate::local as scoped; scoped::os::inspect(); }\n",
        )

        self.assertEqual(diagnostics, [])

    def test_windows_sys_detection_requires_a_crate_path(self) -> None:
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-coder/src/infrastructure/process.rs",
            "let windows_sys = 1;\n"
            "let _ = windows_sys;\n"
            "use crate::windows_sys::Local;\n"
            "use windows_sys::Win32::Foundation::HANDLE;\n"
            "use {windows_sys as windows};\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-coder/src/infrastructure/process.rs:4: "
                "windows_sys is outside a platform facade",
                "crates/unica-coder/src/infrastructure/process.rs:5: "
                "windows_sys is outside a platform facade",
            ],
        )

    def test_cfg_parser_masks_non_code_and_handles_cfg_attr(self) -> None:
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-domain/src/project.rs",
            "// #[cfg(windows)] std::os::unix\n"
            "#[cfg(feature = \"windows\")]\n"
            "let text = \"cfg(unix) windows_sys\nstd::os::linux\";\n"
            "#[cfg_attr(target_arch = \"x86_64\", inline)]\n"
            "#[cfg(target_family = \"unix\")]\n"
            "#[cfg(target_env = \"gnu\")]\n"
            "#[cfg(target_vendor = \"apple\")]\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-domain/src/project.rs:5: "
                "OS-specific cfg condition is outside a platform facade",
                "crates/unica-domain/src/project.rs:6: "
                "OS-specific cfg condition is outside a platform facade",
                "crates/unica-domain/src/project.rs:7: "
                "OS-specific cfg condition is outside a platform facade",
                "crates/unica-domain/src/project.rs:8: "
                "OS-specific cfg condition is outside a platform facade",
            ],
        )

    def test_lifetimes_labels_and_chars_do_not_hide_code(self) -> None:
        """rule: INV.PLATFORM.OS-BEHIND-FACADE"""
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-domain/src/project.rs",
            r"fn inspect<'a>() { std::fs::read(path); rule.exists(); "
            r"let _ = crate::infrastructure::Store; #[cfg(windows)] let _ = 1; "
            r"let _: Option<&'a str> = None; let _ = ('x', '\n', '\u{41}', '\''); "
            r"'label: loop { break 'label; } }"
            "\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-domain/src/project.rs:1: "
                "OS-specific cfg condition is outside a platform facade",
                "crates/unica-domain/src/project.rs:1: "
                "domain must not reference crate::infrastructure",
                "crates/unica-domain/src/project.rs:1: "
                "domain must not access std::fs directly",
            ],
        )

    def test_rejects_direct_layer_references(self) -> None:
        """rule: INV.APP.DEPENDENCY-DIRECTION"""
        checker = load_checker_module()

        domain_diagnostics = checker.check_source(
            "crates/unica-domain/src/project.rs",
            "use crate::application::Port;\n"
            "use crate::infrastructure::Store;\n"
            "use crate::interfaces::Cli;\n",
        )
        application_diagnostics = checker.check_source(
            "crates/unica-application/src/application/use_case.rs",
            "let store = crate :: infrastructure :: Store::new();\n"
            "let cli = super :: interfaces :: Cli::new();\n",
        )
        infrastructure_diagnostics = checker.check_source(
            "crates/unica-coder/src/infrastructure/store.rs",
            "use crate::interfaces::Cli;\n",
        )

        self.assertEqual(len(domain_diagnostics), 3)
        self.assertEqual(
            infrastructure_diagnostics,
            [
                "crates/unica-coder/src/infrastructure/store.rs:1: "
                "infrastructure must not reference crate::interfaces",
            ],
        )
        self.assertEqual(
            application_diagnostics,
            [
                "crates/unica-application/src/application/use_case.rs:1: "
                "application must not reference crate::infrastructure",
                "crates/unica-application/src/application/use_case.rs:2: "
                "application must not reference super::interfaces",
            ],
        )

    def test_rejects_grouped_layer_references_in_use_trees(self) -> None:
        """rule: INV.APP.DEPENDENCY-DIRECTION"""
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-application/src/application/use_case.rs",
            "use crate::{infrastructure::Store, domain::Model};\n"
            "use super::{\n"
            "    interfaces::{Cli, Request},\n"
            "    application::Port,\n"
            "};\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-application/src/application/use_case.rs:1: "
                "application must not reference crate::infrastructure",
                "crates/unica-application/src/application/use_case.rs:3: "
                "application must not reference super::interfaces",
            ],
        )

    def test_rejects_layer_references_through_root_aliases(self) -> None:
        """rule: INV.APP.DEPENDENCY-DIRECTION"""
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-application/src/application/use_case.rs",
            "use crate as root;\n"
            "use self::root::infrastructure::Store;\n"
            "use super::{self as parent};\n"
            "use parent::{interfaces::Cli};\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-application/src/application/use_case.rs:2: "
                "application must not reference crate::infrastructure",
                "crates/unica-application/src/application/use_case.rs:4: "
                "application must not reference super::interfaces",
            ],
        )

    def test_rejects_domain_std_io_in_direct_grouped_and_common_alias_forms(self) -> None:
        """rule: INV.APP.DOMAIN-INPUTS"""
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-domain/src/project.rs",
            "let text = ::std::fs::read_to_string(path)?;\n"
            "use std::{env as environment, process};\n"
            "use std as rust_std;\n"
            "rust_std::fs::read(path);\n"
            "use std::{self as grouped_std};\n"
            "grouped_std::env::current_dir();\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-domain/src/project.rs:1: "
                "domain must not access std::fs directly",
                "crates/unica-domain/src/project.rs:2: "
                "domain must not access std::env directly",
                "crates/unica-domain/src/project.rs:2: "
                "domain must not access std::process directly",
                "crates/unica-domain/src/project.rs:4: "
                "domain must not access std::fs directly",
                "crates/unica-domain/src/project.rs:6: "
                "domain must not access std::env directly",
            ],
        )

    def test_rejects_explicit_path_ufcs_and_common_import_aliases(self) -> None:
        """rule: INV.APP.DOMAIN-INPUTS"""
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-domain/src/project.rs",
            "use std::path::Path as P;\n"
            "P::exists(path);\n"
            "use std::path::{Path as Q, PathBuf as PB};\n"
            "<Q>::canonicalize(path);\n"
            "let metadata = PB::metadata;\n"
            "use std::{path::Path as NestedPath};\n"
            "NestedPath::read_link(path);\n"
            "std::path::Path::is_file(path);\n",
        )

        self.assertEqual(
            diagnostics,
            [
                f"crates/unica-domain/src/project.rs:{line}: "
                f"domain must not call filesystem method .{method} directly"
                for line, method in (
                    (2, "exists"),
                    (4, "canonicalize"),
                    (5, "metadata"),
                    (7, "read_link"),
                    (8, "is_file"),
                )
            ],
        )

    def test_allows_business_instance_methods_and_pure_path_operations(self) -> None:
        """rule: INV.APP.DOMAIN-INPUTS"""
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-domain/src/project.rs",
            "use std::path::{Path, PathBuf};\n"
            "rule.exists();\n"
            "aggregate.metadata();\n"
            "decision.is_file();\n"
            "let child = Path::new(\"root\").join(\"child\");\n"
            "let _ = child.parent();\n"
            "let _ = child.starts_with(PathBuf::from(\"root\"));\n"
            "let _ = metadata.file_type().is_file();\n",
        )

        self.assertEqual(diagnostics, [])

    def test_masks_domain_io_text_in_comments_and_literals(self) -> None:
        """rule: INV.APP.DOMAIN-INPUTS"""
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-domain/src/project.rs",
            "// use std::fs; Path::exists(path);\n"
            "let text = \"std::env::current_dir Path::canonicalize(path)\";\n"
            "let raw = r#\"crate::infrastructure std::process::Command\"#;\n"
            "/* use std::{fs, env, process}; */\n",
        )

        self.assertEqual(diagnostics, [])

    def test_allows_io_apis_outside_domain(self) -> None:
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-coder/src/infrastructure/discovery.rs",
            "use std::{fs, env, process};\n"
            "let _ = std::fs::read(path);\n"
            "let _ = Path::canonicalize(path);\n",
        )

        self.assertEqual(diagnostics, [])

    def test_rejects_host_names_outside_the_host_facade(self) -> None:
        """rule: INV.HOST.KNOWLEDGE-BEHIND-FACADE"""
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-bootstrap/src/main.rs",
            "let data = env::var_os(\"CLAUDE_PLUGIN_DATA\");\n"
            "let manifest = plugin_root.join(\".codex-plugin\").join(\"plugin.json\");\n"
            "fn codex_home_root() -> Result<PathBuf> { unimplemented!() }\n"
            "let home = env::var_os(\"CODEX_HOME\");\n"
            "let root = env::var_os(\"CLAUDE_PLUGIN_ROOT\");\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-bootstrap/src/main.rs:1: "
                "host environment variable CLAUDE_PLUGIN_DATA is outside the host facade",
                "crates/unica-bootstrap/src/main.rs:2: "
                "host manifest directory .codex-plugin is outside the host facade",
                "crates/unica-bootstrap/src/main.rs:3: "
                "host name codex is outside the host facade",
                "crates/unica-bootstrap/src/main.rs:4: "
                "host environment variable CODEX_HOME is outside the host facade",
                "crates/unica-bootstrap/src/main.rs:5: "
                "host environment variable CLAUDE_PLUGIN_ROOT is outside the host facade",
            ],
        )

    def test_allows_host_names_only_in_the_host_facade_and_nested_host_tests(self) -> None:
        """rule: INV.HOST.KNOWLEDGE-BEHIND-FACADE"""
        checker = load_checker_module()
        source = (
            "const HOME: &str = \"CODEX_HOME\";\n"
            "let manifest = root.join(\".claude-plugin\");\n"
            "fn codex_home_root() -> Result<PathBuf> { unimplemented!() }\n"
        )

        for path in (
            "crates/unica-bootstrap/src/host/mod.rs",
            "crates/unica-bootstrap/src/host/descriptor/codex.rs",
            "crates/unica-bootstrap/tests/host/cli_contract.rs",
        ):
            self.assertEqual(checker.check_source(path, source), [])

    def test_rejects_top_level_host_test_file(self) -> None:
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-bootstrap/tests/host.rs",
            "let _ = env::var_os(\"CODEX_HOME\");\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-bootstrap/tests/host.rs:1: "
                "host environment variable CODEX_HOME is outside the host facade"
            ],
        )

    def test_host_names_are_detected_in_literals_and_comments(self) -> None:
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-bootstrap/src/main.rs",
            "// The package points the cache at ${CLAUDE_PLUGIN_DATA}.\n"
            "/* Claude Code scans skills/ on its own. */\n"
            "let variable = \"CODEX_HOME\";\n"
            "let raw = r#\".claude-plugin\"#;\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-bootstrap/src/main.rs:1: "
                "host environment variable CLAUDE_PLUGIN_DATA is outside the host facade",
                "crates/unica-bootstrap/src/main.rs:2: "
                "host name Claude is outside the host facade",
                "crates/unica-bootstrap/src/main.rs:3: "
                "host environment variable CODEX_HOME is outside the host facade",
                "crates/unica-bootstrap/src/main.rs:4: "
                "host manifest directory .claude-plugin is outside the host facade",
            ],
        )

    def test_a_host_name_inside_a_longer_word_is_not_host_knowledge(self) -> None:
        """Имя хоста кончается там, где кончается его регистровый сегмент.

        Подстрочное совпадение объявляло host knowledge любое слово, внутри
        которого встретились эти буквы, а исключений по путям у стража нет
        (INV-PLATFORM-NO-PATH-EXEMPTIONS) — снять ложный диагноз было бы нечем.
        """
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-coder/src/infrastructure/mineralogy.rs",
            "// claudetite and claudent are minerals, not hosts.\n"
            "let codexes = manuscripts.len();\n",
        )

        self.assertEqual(diagnostics, [])

    def test_a_host_name_ending_a_case_segment_is_still_host_knowledge(self) -> None:
        """Обратная сторона того же правила: camelCase и snake_case не теряются."""
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-coder/src/infrastructure/plugin_runtime.rs",
            "struct CodexHost;\n"
            "fn claude_plugin_data() {}\n"
            "let catalog = \"codex-plugin\";\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-coder/src/infrastructure/plugin_runtime.rs:1: "
                "host name Codex is outside the host facade",
                "crates/unica-coder/src/infrastructure/plugin_runtime.rs:2: "
                "host name claude is outside the host facade",
                "crates/unica-coder/src/infrastructure/plugin_runtime.rs:3: "
                "host name codex is outside the host facade",
            ],
        )

    def test_host_facade_root_is_not_granted_to_other_crates(self) -> None:
        """rule: INV.HOST.KNOWLEDGE-BEHIND-FACADE"""
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-coder/src/host/codex.rs",
            "let home = env::var_os(\"CODEX_HOME\");\n",
        )

        self.assertEqual(
            diagnostics,
            [
                "crates/unica-coder/src/host/codex.rs:1: "
                "host environment variable CODEX_HOME is outside the host facade"
            ],
        )

    def test_host_neutral_names_do_not_trip_the_host_boundary(self) -> None:
        checker = load_checker_module()

        diagnostics = checker.check_source(
            "crates/unica-coder/src/infrastructure/plugin_runtime.rs",
            "let root = env::var_os(\"UNICA_PLUGIN_ROOT\");\n"
            "let cache = env::var_os(\"UNICA_RUNTIME_CACHE_DIR\");\n"
            "let target = HostTarget::current()?;\n"
            "let fixture = root.join(\"marketplace/plugins/unica\");\n"
            "let manifest = root.join(\"third-party/manifest.json\");\n",
        )

        self.assertEqual(diagnostics, [])

    def test_collects_tracked_and_nonignored_untracked_rust_sources_only(self) -> None:
        checker = load_checker_module()
        with tempfile.TemporaryDirectory() as temporary_directory:
            repo_root = Path(temporary_directory)
            (repo_root / ".gitignore").write_text("ignored.rs\ntarget/\n", encoding="utf-8")
            (repo_root / "tracked.rs").write_text("tracked\n", encoding="utf-8")
            (repo_root / "untracked.rs").write_text("untracked\n", encoding="utf-8")
            (repo_root / "ignored.rs").write_text("ignored\n", encoding="utf-8")
            (repo_root / "target").mkdir()
            (repo_root / "target" / "generated.rs").write_text("generated\n", encoding="utf-8")
            subprocess.run(["git", "init", "-q", str(repo_root)], check=True)
            subprocess.run(
                ["git", "-C", str(repo_root), "add", ".gitignore", "tracked.rs"], check=True
            )

            self.assertEqual(
                checker.collect_repository_sources(repo_root),
                {"tracked.rs": "tracked\n", "untracked.rs": "untracked\n"},
            )

    def test_cli_returns_nonzero_and_prints_diagnostics(self) -> None:
        with tempfile.TemporaryDirectory() as temporary_directory:
            repo_root = Path(temporary_directory)
            source_path = repo_root / "crates/unica-domain/src/project.rs"
            source_path.parent.mkdir(parents=True)
            source_path.write_text("let _ = std::fs::read(path);\n", encoding="utf-8")
            subprocess.run(["git", "init", "-q", str(repo_root)], check=True)
            subprocess.run(["git", "-C", str(repo_root), "add", "."], check=True)

            result = subprocess.run(
                # The interpreter running the suite: a bare `python3` may be an
                # older one without `tomllib`, which the checker imports.
                [sys.executable, str(SCRIPT_PATH), "--repo-root", str(repo_root)],
                text=True,
                capture_output=True,
                check=False,
            )

        self.assertEqual(result.returncode, 1)
        self.assertEqual(
            result.stdout.splitlines(),
            [
                "crates/unica-domain/src/project.rs:1: "
                "domain must not access std::fs directly"
            ],
        )

    def test_the_quick_exit_for_host_names_covers_every_marker(self) -> None:
        """A marker without a host name in it would be skipped before the search."""
        checker = load_checker_module()
        for marker in (*checker.HOST_ENVIRONMENT_VARIABLES, *checker.HOST_MANIFEST_DIRECTORIES):
            with self.subTest(marker=marker):
                self.assertTrue(any(name in marker.lower() for name in checker.HOST_NAMES))
                self.assertEqual(len(checker.check_source("crates/unica-coder/src/x.rs", f'const X: &str = "{marker}";\n')), 1)

    def test_repository_currently_complies_with_platform_boundary(self) -> None:
        """
        rule: INV.APP.DEPENDENCY-DIRECTION
        rule: INV.APP.DOMAIN-INPUTS
        rule: INV.HOST.KNOWLEDGE-BEHIND-FACADE
        rule: INV.PLATFORM.OS-BEHIND-FACADE
        """
        checker = load_checker_module()

        self.assertEqual(checker.check_repository(REPO_ROOT), [])
        self.assertEqual(checker.file_io_declaration_errors(checker.collect_repository_manifests(REPO_ROOT)[0]), [])

    def test_a_package_that_says_nothing_about_file_io_is_refused_with_a_hint(self) -> None:
        checker = load_checker_module()

        def manifest(name, unica=""):
            return f'[package]\nname = "{name}"\n\n[package.metadata.unica]\n{unica}\n'

        errors = checker.file_io_declaration_errors({"crates/new/Cargo.toml": manifest("unica-new")})
        self.assertEqual(len(errors), 1)
        self.assertIn("crates/new/Cargo.toml: declare file-io", errors[0])
        for level in ("domain", "none", "owned"):
            self.assertIn(f'"{level}"', errors[0])
        # A new package restricts itself by its declaration alone.
        for level in ("owned", "none", "domain"):
            self.assertEqual(checker.file_io_declaration_errors({"a": manifest("unica-new", f'file-io = "{level}"')}), [])
        self.assertEqual(checker.file_io_declaration_errors({"a": manifest("unica-navigation", 'file-io = "none"')}), [])
        self.assertEqual(checker.file_io_declaration_errors({"a": manifest("unica-navigation", 'file-io = "domain"')}), [])

    def test_a_package_does_not_lift_its_own_file_io_restriction(self) -> None:
        """rule: INV.APP.DOMAIN-INPUTS"""
        checker = load_checker_module()

        def manifest(name, level):
            return f'[package]\nname = "{name}"\n\n[package.metadata.unica]\nfile-io = "{level}"\n'

        for name, level in (
            ("unica-navigation", "owned"),
            ("unica-forms-designer", "owned"),
            ("unica-domain", "none"),
            ("unica-address", "owned"),
        ):
            with self.subTest(package=name, level=level):
                errors = checker.file_io_declaration_errors({"a": manifest(name, level)})
                self.assertEqual(len(errors), 1, errors)
                self.assertIn("lifts a restriction", errors[0])
        self.assertLessEqual(checker.DOMAIN_FLOOR, checker.DOMAIN_COMPONENTS)
        self.assertLessEqual(checker.FILE_IO_FLOOR, checker.FILE_IO_COMPONENTS)


class HostNameBoundaryTests(unittest.TestCase):
    """A host name is host knowledge only when it opens an identifier segment.

    Both boundaries matter and each was missing at some point: without the right
    one `codexample` was diagnosed, without the left one `mycodex` was. Either
    way an ordinary identifier failed CI for no reason.

    A segment is not a word, though. Camel case opens a segment mid-word, and
    that is how Rust types are named, so a capitalised host name counts wherever
    its segment starts.
    """

    def setUp(self) -> None:
        self.guard = load_checker_module()

    def test_a_name_embedded_in_a_longer_word_is_not_host_knowledge(self) -> None:
        for identifier in ("mycodex", "preclaude", "codexample", "claudetite"):
            with self.subTest(identifier=identifier):
                self.assertIsNone(self.guard.HOST_MARKER.search(identifier))

    def test_a_name_opening_a_segment_is_host_knowledge(self) -> None:
        for identifier in ("CodexHost", "codex_home_root", "CODEX_HOME", ".claude-plugin", "ZcodeHost", "ZCODE_PROJECT_DIR", ".zcode-plugin"):
            with self.subTest(identifier=identifier):
                self.assertIsNotNone(self.guard.HOST_MARKER.search(identifier))

    def test_a_name_opening_a_camel_case_segment_is_host_knowledge(self) -> None:
        """The idiomatic Rust type name was the hole in the left boundary.

        `LegacyClaudeConfig` is exactly how host knowledge arrives in a type, and
        reading the boundary as "start of word" waved all of it through while
        still catching the snake-case spelling of the same thing.
        """
        for identifier in (
            "MyCodexHost",
            "LegacyClaudeConfig",
            "resolveClaudeRoot",
            "XdgCodexHome",
        ):
            with self.subTest(identifier=identifier):
                self.assertIsNotNone(self.guard.HOST_MARKER.search(identifier))

if __name__ == "__main__":
    unittest.main()
