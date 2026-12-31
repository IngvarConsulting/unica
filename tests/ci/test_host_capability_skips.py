"""Тест без возможности хоста виден пропуском, а не PASS (#1893).

Тест, которому нужна возможность хоста (симлинки, регистронезависимый том,
биты прав Unix), сообщает о её отсутствии через
`unica_process::test_support::skip_without_host_capability` и сразу выходит.
Раннер превращает такой PASS в пропуск с причиной и отвергает его на раннере,
где возможность обязательна (`scripts/ci/ci_rust_lanes.py`). Тест, которому
нужна возможность конкретной ОС, помечается
`#[cfg_attr(not(<ОС>), ignore = "host capability ...")]` там, где граница
платформы допускает OS-cfg (`tests/platform/`, фасады `src/platform/`);
в остальных местах — helper с именем возможности ОС.

Страж ищет ранний выход рядом с пробой возможности и условно скрытые
проверки, включая локальные псевдонимы результата пробы. Каждую
выявленную возможность тест сообщает до выхода.
"""
from __future__ import annotations

import unittest

import host_capability_guard as guard


class HostCapabilityGuardTests(unittest.TestCase):
    def test_detects_assertions_hidden_behind_partial_capability_checks(self) -> None:
        shapes = {
            "link_through_parent": "if platform_support::symlink_directory(&repo, &alias) { assert!(refused()); }",
            "positive_probe": "if supports_retained_root_replacement_test() { assert_eq!(changed(), true); }",
            "alias": "let modes_supported = set_unix_mode_for_test(&a, 0o600).unwrap();\nif modes_supported { assert_eq!(mode(&a), 0o600); }",
            "optional_identity": "if let Some(count) = hard_link_count(&a).unwrap() { assert_eq!(count, 2); }",
            "distant_alias": "let available = set_unix_mode_for_test(&a, 0o600).unwrap();\n" + "prepare();\n" * 30 + "if available { assert!(mode_ok()); }",
            "optional_alias": "let native = file_identity_for_test(&a).unwrap();\nif native.is_some() { assert!(same_inode()); }",
            "print_only_else": "if supports_retained_root_replacement_test() { assert!(changed()); } else { eprintln!(\"skip\"); }",
            "comment_is_not_skip": "if supports_retained_root_replacement_test() { assert!(changed()); } else { /* skip_without_host_capability(x, y); */ }",
            "multiline": "if\n    supports_retained_root_replacement_test()\n{\n    assert!(changed());\n}",
            "os_and_capability": "if MAIN_SEPARATOR == '/' && supports_retained_root_replacement_test() { assert!(changed()); }",
            "alias_conjunction": "let available = supports_retained_root_replacement_test();\nif available && true { assert!(changed()); }",
            "matches_macro": "if matches!(create_file_symlink_for_test(&a, &b), Some(Ok(_))) { assert!(linked()); }",
        }
        for name, statement in shapes.items():
            with self.subTest(shape=name):
                source = "#[test]\nfn sample() {\n" + statement + "\n}\n"
                self.assertEqual(guard.offenses(source, "crates/demo/src/lib.rs"),
                                 ["crates/demo/src/lib.rs::sample"])

    def test_no_new_early_exit_and_no_stale_allowlist_entry(self) -> None:
        self.assertEqual(sorted(guard.repository_offenses()), [],
                         "test omits a host-dependent check without a visible skip")

    def test_detects_capability_exits_in_every_shape(self) -> None:
        shapes = {
            "let_else": "let Some(link) = create_file_symlink_for_test(&a, &b) else { return; };",
            "if_not": "if !can_swap_named_child_behind_retained_handle_for_test() {\n    return;\n}",
            "match_arm": "match outcome {\n    FileLinkFixtureOutcome::WindowsPrivilegeUnavailable => return,\n    _ => {}\n}",
            "raw_error": "if error.raw_os_error() == Some(1314) { return; }",
            "raw_symlink": "if std::os::unix::fs::symlink(&a, &b).is_err() { eprintln!(\"skip\"); return; }",
            "loop": "for case in cases {\n    if host_filesystem_case_sensitive(&root).unwrap() { continue; }\n}",
            "case_alias_in_loop": 'for phase in phases { if !source.join("refresh").exists() { '
                                  'eprintln!("[SKIPPED FIXTURE] no case aliases"); cleanup(); continue; } assert!(checked()); }',
            "distant_negative_alias": "let available = supports_retained_root_replacement_test();\n"
                                      + "prepare();\n" * 30 + "if !available { return; }",
            "distant_second_exit": "let available = supports_retained_root_replacement_test();\n"
                                   + "prepare();\n" * 30 + "if !available { if other { "
                                   "skip_without_host_capability(x,y); return; } else { return; } }",
            "later_skip": "if !supports_retained_root_replacement_test() { return; } skip_without_host_capability(x,y);",
            "earlier_arm": "match create_file_link_fixture_for_test(&a, &b).unwrap() { "
                           "FileLinkFixtureOutcome::WindowsPrivilegeUnavailable => skip_without_host_capability(x,y), "
                           "FileLinkFixtureOutcome::Unsupported => return, _ => {} }",
            "earlier_branch": "if !supports_retained_root_replacement_test() { "
                              "if other { skip_without_host_capability(x,y); } else { return; } }",
            "other_arm": "match create_file_link_fixture_for_test(&a, &b).unwrap() { "
                         "FileLinkFixtureOutcome::Unsupported => return, "
                         "FileLinkFixtureOutcome::WindowsPrivilegeUnavailable => { skip_without_host_capability(x,y); return; }, "
                         "_ => {} }",
            "second_exit": "let Some(l) = create_file_symlink_for_test(&a, &b) else {\n"
                           "    skip_without_host_capability(HostCapability::Symlink, \"x\");\n    return;\n};\n"
                           "if l.is_err() { return; }",
        }
        for name, statement in shapes.items():
            with self.subTest(shape=name):
                source = "#[test]\nfn sample() {\n    " + statement + "\n    assert!(true);\n}\n"
                self.assertEqual(guard.offenses(source, "crates/demo/src/lib.rs"), ["crates/demo/src/lib.rs::sample"])

    def test_the_skip_helper_comments_strings_and_production_code_are_not_offenses(self) -> None:
        allowed = (
            '#[test]\nfn sample() {\n    if !path.exists() { create_fixture(); }\n    assert!(path.exists());\n}\n',
            '#[test]\nfn sample() {\n    if !path.exists() { eprintln!("using fallback"); check_fallback(); return; }\n}\n',
            '#[test]\nfn sample() {\n    if !path.exists() { /* eprintln!("[SKIPPED FIXTURE]"); */ check(); return; }\n}\n',
            '#[test]\nfn sample() {\n    if !symlink_directory(&a, &b) { panic!("setup failed"); }\n}\n',
            '#[test]\nfn sample() {\n    let usable = supports_retained_root_replacement_test();\n'
            + 'prepare();\n' * 30 + 'if !usable { skip_without_host_capability(x,y); return; }\n}\n',
            '#[test]\nfn sample() {\n    if !supports_retained_root_replacement_test() { '
            'skip_without_host_capability(x,y); if mounted { cleanup(); } return; }\n}\n',
            '#[test]\nfn sample() {\n    if !supports_retained_root_replacement_test() { '
            'skip_without_host_capability(x,y); match mounted { Some(m) => cleanup(m), None => {} } return; }\n}\n',
            "#[test]\nfn sample() {\n    if !can_swap_named_child_behind_retained_handle_for_test() {\n"
            "        skip_without_host_capability(\n            HostCapability::RenameUnderOpenHandle,\n"
            "            &format!(\"needs {}\", root.display()),\n        );\n        cleanup(&context);\n        return;\n    }\n}\n",
            "#[test]\nfn sample() {\n    let Some(link) = create_file_symlink_for_test(&a, &b) else {\n"
            "        skip_without_host_capability(HostCapability::Symlink, \"needs a privilege\");\n"
            "        return;\n    };\n}\n",
            "#[test]\nfn sample() {\n    // if !supports_retained_root_replacement_test() { return; }\n    run();\n}\n",
            "#[test]\nfn contract_test() -> Result<(), CapabilitySkip> { if !supports_retained_root_replacement_test() {\n"
            "    return Err(CapabilitySkip { capability: \"x\", reason: \"why\" }); } Ok(()) }\n",
            "pub fn contract() -> Result<(), CapabilitySkip> {\n    if !can_swap_named_child_behind_retained_handle_for_test() {\n"
            "        return Err(CapabilitySkip { capability: \"rename-under-open-handle\", reason: \"x\" });\n    }\n    Ok(())\n}\n",
            "#[test]\nfn sample() {\n    let program = r#\"fn main() { if symlink(a, b).is_err() { return; } }\"#;\n}\n",
            "#[test]\nfn sample() {\n    let link = create_file_symlink_for_test(&a, &b).unwrap().unwrap();\n    assert!(link);\n}\n",
            "#[test]\nfn sample() {\nif supports_retained_root_replacement_test() { assert!(changed()); } else { skip_without_host_capability(x, y); return; }\n}\n",
            "#[test]\nfn sample() {\nif set_unix_mode_for_test(&a, 0o600).unwrap() { assert!(unix_ok()); } else { assert!(portable_ok()); }\n}\n",
            "#[test]\nfn sample() {\nmatch result { Err(error) if error.kind() == PermissionDenied => { assert!(unchanged()); }, _ => { assert!(changed()); } }\n}\n",
            "#[test]\nfn sample() {\nif std::path::MAIN_SEPARATOR == '/' { assert!(unix_syntax()); }\n}\n",
            "#[test]\nfn sample() {\nif supports_retained_root_replacement_test() { assert!(changed()); } else { panic!(\"required capability missing\"); }\n}\n",
            "fn identity_for_open_path_for_test(file: &File) -> Result<Option<String>> {\nmatch hard_link_count(file) { Ok(count) => Ok(Some(count.to_string())), Err(_) => return Ok(None), }\n}\n",
        )
        for source in allowed:
            with self.subTest(source=source):
                self.assertEqual(guard.offenses(source, "crates/demo/src/lib.rs"), [])
        production = "pub fn case_policy(root: &Path) -> bool {\n    if !host_filesystem_case_sensitive(root).unwrap() { return false; }\n    true\n}\n"
        self.assertEqual(guard.offenses(production, "crates/demo/src/policy.rs"), [])
        self.assertEqual(len(guard.offenses(production, "crates/demo/src/policy_tests.rs")), 1)


if __name__ == "__main__":
    unittest.main()
