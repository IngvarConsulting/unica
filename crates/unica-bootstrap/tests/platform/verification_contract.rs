#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;
use unica_artifact_delivery::Failure;
use unica_bootstrap::{verify_mcp_runtime, RuntimeHandoff};

fn verify_runtime(
    runtime: &Path,
    root: &Path,
    provider_state_root: &Path,
    timeout: Duration,
) -> unica_artifact_delivery::Result<()> {
    verify_mcp_runtime(
        runtime,
        root,
        &RuntimeHandoff {
            provider_state_root,
            artifact_cache: &root.join("artifact-cache"),
            runtime_manifest: &root.join("runtime-manifest.json"),
            startup_notice: None,
        },
        timeout,
    )
}

/// rule: INV.WIRE.GUARANTEED-VERSIONS
#[test]
fn verify_requires_both_lifecycles_and_the_exact_v13_compatibility_surface() {
    let root = temp_root("valid");
    let record = root.join("provider-state.txt");
    let runtime = write_fake_runtime(
        &root,
        &record,
        None,
        None,
        &[],
        &["2025-06-18", "2025-11-25", "2026-07-28"],
    );
    let provider_state = root.join("private-provider-state");

    verify_runtime(&runtime, &root, &provider_state, Duration::from_secs(2)).unwrap();

    assert_eq!(
        fs::read_to_string(record).unwrap(),
        provider_state.display().to_string()
    );
    let cache = root.join("artifact-cache");
    assert_eq!(
        fs::read_to_string(root.join("artifact-caches.txt")).unwrap(),
        format!("{0}\n{0}\n", cache.display()),
        "both verification lifecycles must pass the selected delivery cache"
    );
    for (file, expected) in [
        ("provider-states.txt", provider_state.display().to_string()),
        (
            "runtime-manifests.txt",
            root.join("runtime-manifest.json").display().to_string(),
        ),
        ("startup-notices.txt", "unset".to_string()),
    ] {
        assert_eq!(
            fs::read_to_string(root.join(file)).unwrap(),
            format!("{expected}\n{expected}\n"),
            "{file}"
        );
    }
    assert!(!cache.exists(), "verification must not provision an engine");
    assert_eq!(
        fs::read_to_string(root.join("requests.txt")).unwrap(),
        concat!(
            "initialize\n",
            "notifications/initialized\n",
            "tools/list\n",
            "server/discover\n",
            "tools/list\n",
            "tools/list\n",
        )
    );
}

/// rule: INV.WIRE.GUARANTEED-VERSIONS
#[test]
fn verify_requires_each_lifecycle_to_expose_each_public_tool() {
    for lifecycle in ["legacy", "direct"] {
        let required: &[&str] = if lifecycle == "legacy" {
            &LEGACY_TOOLS
        } else {
            &CANONICAL_TOOLS
        };
        for missing in required.iter().copied() {
            let root = temp_root(&format!(
                "missing-{lifecycle}-{}",
                missing.replace('.', "-")
            ));
            let record = root.join("provider-state.txt");
            let (legacy_missing, direct_missing) = if lifecycle == "legacy" {
                (Some(missing), None)
            } else {
                (None, Some(missing))
            };
            let runtime = write_fake_runtime(
                &root,
                &record,
                legacy_missing,
                direct_missing,
                &[],
                &["2025-06-18", "2025-11-25", "2026-07-28"],
            );

            let error = verify_runtime(
                &runtime,
                &root,
                &root.join("private-provider-state"),
                Duration::from_secs(2),
            )
            .unwrap_err();

            assert!(
                error.to_string().contains(missing),
                "{lifecycle} tools/list without {missing} must fail by that name: {error}"
            );
        }
    }
}

/// rule: INV.WIRE.GUARANTEED-VERSIONS
#[test]
fn verify_rejects_legacy_names_mixed_into_the_v13_surface() {
    let root = temp_root("mixed-v12-v13");
    let record = root.join("provider-state.txt");
    let runtime = write_fake_runtime(
        &root,
        &record,
        None,
        None,
        &[
            "unica.project.status",
            "unica.standards.search",
            "unica.standards.explain",
        ],
        &["2025-06-18", "2025-11-25", "2026-07-28"],
    );

    let error = verify_runtime(
        &runtime,
        &root,
        &root.join("private-provider-state"),
        Duration::from_secs(2),
    )
    .unwrap_err();

    assert!(error.to_string().contains("unexpected"), "{error}");
    assert!(
        error.to_string().contains("unica.project.status"),
        "{error}"
    );
}

/// rule: INV.WIRE.GUARANTEED-VERSIONS
#[test]
fn verify_rejects_duplicate_names_in_the_v13_surface() {
    let root = temp_root("duplicate-v13-name");
    let record = root.join("provider-state.txt");
    let runtime = write_fake_runtime(
        &root,
        &record,
        None,
        None,
        &["unica.view"],
        &["2025-06-18", "2025-11-25", "2026-07-28"],
    );

    let error = verify_runtime(
        &runtime,
        &root,
        &root.join("private-provider-state"),
        Duration::from_secs(2),
    )
    .unwrap_err();

    assert!(error.to_string().contains("duplicate"), "{error}");
    assert!(error.to_string().contains("unica.view"), "{error}");
}

/// rule: CTR.WIRE.CANONICAL-TOOL-PROFILES
#[test]
fn verify_rejects_task_compatibility_tools_on_the_direct_lifecycle() {
    let root = temp_root("direct-task-tools");
    let record = root.join("provider-state.txt");
    // Каталог совместимости на 2026-07-28 — ровно то, что ночь приняла бы
    // до разделения проверок по жизненным циклам.
    let legacy_catalog = tools_list_response(&LEGACY_TOOLS, None, &[]);
    let runtime = write_fake_runtime_serving(
        &root,
        &record,
        &legacy_catalog,
        &legacy_catalog,
        &legacy_catalog,
        &["2025-06-18", "2025-11-25", "2026-07-28"],
    );

    let error = verify_runtime(
        &runtime,
        &root,
        &root.join("private-provider-state"),
        Duration::from_secs(2),
    )
    .unwrap_err()
    .to_string();

    assert!(error.contains("2026-07-28"), "{error}");
    for task_tool in ["unica.task.get", "unica.task.result", "unica.task.cancel"] {
        assert!(error.contains(task_tool), "{error}");
    }
}

/// rule: CTR.WIRE.CANONICAL-TOOL-PROFILES
#[test]
fn verify_rejects_missing_receipt_tools_only_in_modern_requests_without_tasks() {
    let root = temp_root("missing-modern-receipt-tools");
    let complete = tools_list_response(&LEGACY_TOOLS, None, &[]);
    let native = tools_list_response(&CANONICAL_TOOLS, None, &[]);
    let runtime = write_fake_runtime_serving(
        &root,
        &root.join("record"),
        &complete,
        &native,
        &native,
        &["2025-06-18", "2025-11-25", "2026-07-28"],
    );
    let error = verify_runtime(
        &runtime,
        &root,
        &root.join("provider-state"),
        Duration::from_secs(2),
    )
    .unwrap_err();
    assert!(error.to_string().contains("unica.task.result"), "{error}");
}

/// rule: INV.WIRE.GUARANTEED-VERSIONS
#[test]
fn verify_rejects_discover_without_the_guaranteed_versions() {
    const GUARANTEED: [&str; 3] = ["2025-06-18", "2025-11-25", "2026-07-28"];
    for missing in GUARANTEED {
        let root = temp_root(&format!("discover-without-{missing}"));
        let record = root.join("provider-state.txt");
        let supported = GUARANTEED
            .into_iter()
            .filter(|version| *version != missing)
            .collect::<Vec<_>>();
        let runtime = write_fake_runtime(&root, &record, None, None, &[], &supported);
        let provider_state = root.join("private-provider-state");

        let error =
            verify_runtime(&runtime, &root, &provider_state, Duration::from_secs(2)).unwrap_err();

        assert!(
            error.to_string().contains(missing),
            "omitting {missing} must name that guaranteed version: {error}"
        );
    }
}

fn write_fake_runtime(
    root: &Path,
    provider_state_record: &Path,
    legacy_missing_tool: Option<&str>,
    direct_missing_tool: Option<&str>,
    extra_tools: &[&str],
    supported_versions: &[&str],
) -> PathBuf {
    let legacy_tools = tools_list_response(&LEGACY_TOOLS, legacy_missing_tool, extra_tools);
    let direct_tools = tools_list_response(&CANONICAL_TOOLS, direct_missing_tool, extra_tools);
    write_fake_runtime_serving(
        root,
        provider_state_record,
        &legacy_tools,
        &legacy_tools,
        &direct_tools,
        supported_versions,
    )
}

fn write_fake_runtime_serving(
    root: &Path,
    provider_state_record: &Path,
    legacy_tools: &str,
    modern_compat_tools: &str,
    direct_tools: &str,
    supported_versions: &[&str],
) -> PathBuf {
    let path = root.join("fake-unica");
    let supported = serde_json::to_string(supported_versions).unwrap();
    let requests = root.join("requests.txt");
    let native_tools = direct_tools.replace("\"id\":2", "\"id\":3");
    fs::write(
        &path,
        format!(
            r#"#!/bin/sh
printf '%s' "$UNICA_PROVIDER_STATE_DIR" > '{record}'
printf '%s\n' "$UNICA_ARTIFACT_CACHE" >> '{artifact_caches}'
printf '%s\n' "$UNICA_PROVIDER_STATE_DIR" >> '{provider_states}'
printf '%s\n' "$UNICA_RUNTIME_MANIFEST" >> '{runtime_manifests}'
printf '%s\n' "${{UNICA_STARTUP_NOTICE-unset}}" >> '{startup_notices}'
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' initialize >> '{requests}'; printf '%s\n' '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2025-06-18","capabilities":{{}},"serverInfo":{{"name":"unica","version":"0.7.0"}}}}}}' ;;
    *'"method":"notifications/initialized"'*) printf '%s\n' notifications/initialized >> '{requests}' ;;
    *'"method":"server/discover"'*) printf '%s\n' server/discover >> '{requests}'; printf '%s\n' '{{"jsonrpc":"2.0","id":1,"result":{{"resultType":"complete","supportedVersions":{supported},"capabilities":{{}},"ttlMs":0,"cacheScope":"private"}}}}' ;;
	    *'"method":"tools/list"'*)
	      printf '%s\n' tools/list >> '{requests}'
	      case "$line" in
              *'io.modelcontextprotocol/tasks'*) printf '%s\n' '{native_tools}' ;;
              *'2026-07-28'*) printf '%s\n' '{modern_compat_tools}' ;;
              *) printf '%s\n' '{legacy_tools}' ;;
            esac
            ;;
  esac
done
"#,
	            record = provider_state_record.display(),
	            artifact_caches = root.join("artifact-caches.txt").display(),
	            provider_states = root.join("provider-states.txt").display(),
	            runtime_manifests = root.join("runtime-manifests.txt").display(),
	            startup_notices = root.join("startup-notices.txt").display(),
	            requests = requests.display(),

	        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A 2026-07-28 request that declares native Tasks: the canonical tools, never the task compatibility tools.
const CANONICAL_TOOLS: [&str; 9] = [
    "unica.view",
    "unica.apply",
    "unica.resolve",
    "unica.search",
    "unica.check",
    "unica.diff",
    "unica.run",
    "unica.docs",
    "unica.dependencies.install",
];

/// A legacy `initialize` session: the canonical tools plus task compatibility.
const LEGACY_TOOLS: [&str; 12] = [
    "unica.view",
    "unica.apply",
    "unica.resolve",
    "unica.search",
    "unica.check",
    "unica.diff",
    "unica.run",
    "unica.docs",
    "unica.dependencies.install",
    "unica.task.get",
    "unica.task.result",
    "unica.task.cancel",
];

fn tools_list_response(base: &[&str], missing: Option<&str>, extra_tools: &[&str]) -> String {
    let tools = base
        .iter()
        .copied()
        .chain(extra_tools.iter().copied())
        .filter(|name| Some(*name) != missing)
        .map(|name| json!({"name": name}))
        .collect::<Vec<_>>();
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "result": {"tools": tools},
    }))
    .unwrap()
}

fn temp_root(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("unica-verification-{name}-{nanos}"));
    fs::create_dir_all(&root).unwrap();
    root
}

/// rule: INV.WIRE.GUARANTEED-VERSIONS
#[test]
fn a_runtime_that_never_answers_is_a_timeout_not_a_defect() {
    // Единственный настоящий срок в загрузчике — рукопожатие релизного шлюза:
    // рантайм либо ответил, либо нет. У доставки срока нет, и путать эти два
    // отказа одним кодом выхода значит скрывать, какой из них случился.
    let root = temp_root("silent");
    let runtime = root.join("silent-runtime.sh");
    // Провод открыт, ответа нет: ровно тот случай, ради которого срок и стоит.
    fs::write(&runtime, "#!/bin/sh\nexec sleep 5\n").unwrap();
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755)).unwrap();

    let error = verify_runtime(
        &runtime,
        &root,
        &root.join("private-provider-state"),
        Duration::from_millis(300),
    )
    .unwrap_err();

    assert!(error.to_string().contains("timed out"), "{error}");
    assert_eq!(error.failure(), Failure::Timeout);
    assert_eq!(error.exit_code(), 75);
}
