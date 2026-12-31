use super::*;
use crate::infrastructure::daemon::runner::VERSION;
use unica_workspace::test_support::native::create_directory_alias;

#[derive(Clone, Copy)]
enum Apply {
    Create,
    FailAfterCreate,
    LostReply,
    ChangeOrigin,
    Race,
    InvalidReply,
}
struct FileRunner {
    target: PathBuf,
    apply: Apply,
    calls: Mutex<Vec<Vec<String>>>,
}

impl FileRunner {
    fn new(root: &Path, apply: Apply) -> Self {
        Self {
            target: root.join("build/ib"),
            apply,
            calls: Mutex::new(Vec::new()),
        }
    }
    fn writers(&self) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|args| !args.iter().any(|arg| arg == "--dry-run"))
            .count()
    }
}

impl ProcessRunner for FileRunner {
    fn run(&self, command: &ProcessCommand) -> Result<ProcessOutput, String> {
        let preview = command.args.iter().any(|arg| arg == "--dry-run");
        self.calls.lock().unwrap().push(command.args.clone());
        let marker = self.target.join("1Cv8.1CD");
        if marker.exists() {
            // Exact early refusal shape of v0.19.2: no typed reason for the existing target.
            return Ok(process(
                json!({"ok":false,"command":RUNNER_COMMAND,"data":{"message":"private"},
                "error":{"kind":"validation","code":"invalid_argument","message":"private"}}),
                false,
            ));
        }
        if !preview {
            fs::create_dir_all(&self.target).unwrap();
            fs::write(marker, "private base").unwrap();
            match self.apply {
                Apply::Race => {
                    return Ok(process(
                        json!({
                    "ok":false,"command":RUNNER_COMMAND,"data":{"message":"localized"},
                    "error":{"kind":"validation","code":"invalid_argument","message":"localized"}}),
                        false,
                    ))
                }
                Apply::InvalidReply => {
                    return Ok(process(
                        json!({"ok":true,"command":RUNNER_COMMAND,
                        "data":{"ok":true,"provider_dispatched":true,"steps":[
                            {"target":"edt_workspace","action":"import","status":"ok"}
                        ]}}),
                        true,
                    ))
                }
                Apply::FailAfterCreate => {
                    return Ok(process(
                        json!({"ok":false,"command":RUNNER_COMMAND,
                    "data":{"ok":false,"provider_dispatched":true,"steps":[{"target":"infobase","action":"create","status":"failed"}]},
                    "error":{"kind":"platform","code":"platform_failure","message":"private incomplete contents"}}),
                        false,
                    ))
                }
                Apply::LostReply => {
                    let mut lost = process(Value::Null, false);
                    lost.timed_out = true;
                    return Ok(lost);
                }
                Apply::ChangeOrigin => fs::write(
                    command.cwd.join(LOCAL_CONFIG_NAME),
                    "infobases:\n  origin:\n    connection: File=other-base\n",
                )
                .unwrap(),
                Apply::Create => {}
            }
        }
        Ok(process(
            json!({"ok":true,"command":RUNNER_COMMAND,"data":{"ok":true,
            "provider_dispatched":!preview,"steps":[{"target":"infobase","action":"create",
            "status": if preview {"planned"} else {"ok"}}]}}),
            true,
        ))
    }
}

/// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
#[test]
fn an_existing_target_that_races_apply_or_an_invalid_step_never_confirms_creation() {
    for (apply, code, state) in [
        (Apply::Race, "concurrent_change", "notCreated"),
        (Apply::InvalidReply, "invalid_result", "unconfirmed"),
    ] {
        let root = workspace();
        let runner = FileRunner::new(root.path(), apply);
        let result = execute(root.path(), json!({"empty":true}), false, &runner);
        assert!(!result.ok && result.human_choice.is_none(), "{result:?}");
        assert_eq!(result.diagnostics[0]["code"], code);
        let data = result.data.unwrap();
        assert_eq!(data["state"], state);
        assert_eq!(data["targetState"], "exists");
        assert_eq!(runner.writers(), 1);
    }
}

/// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
#[test]
fn changed_seed_inputs_stop_before_the_file_writer() {
    for input in [None, Some("seed.cf"), Some("seed.dt")] {
        for local_only in [false, true] {
            let root = workspace();
            let root = root.path();
            fs::write(root.join(CONFIG_NAME), PROJECT_A).unwrap();
            let (args, path, replacement) = if let Some(name) = input {
                fs::write(root.join(name), "before").unwrap();
                (json!({"input": name}), name, "edited seed")
            } else {
                (json!({"empty": true}), CONFIG_NAME, PROJECT_B)
            };
            let (path, replacement) = if local_only {
                // Каталог базы и размер локального файла остаются прежними.
                fs::write(
                    root.join(LOCAL_CONFIG_NAME),
                    "infobases:\n  origin:\n    connection: 'File=build/ib' # A\n",
                )
                .unwrap();
                (
                    LOCAL_CONFIG_NAME,
                    "infobases:\n  origin:\n    connection: 'File=build/ib' # B\n",
                )
            } else {
                (path, replacement)
            };
            let runner = ChangeDuringPreview {
                runner: FileRunner::new(root, Apply::Create),
                path: root.join(path),
                replacement: Some(replacement),
            };
            let result = execute_with_resolved_runner(
                &seeded(root, args, false),
                &runner,
                CancellationToken::new(),
                &tool(root),
                VERSION,
            );
            assert_eq!(
                result.diagnostics[0]["code"], "concurrent_change",
                "{input:?} {path}: {result:?}"
            );
            assert_eq!(runner.runner.calls.lock().unwrap().len(), 1);
            assert_eq!(runner.runner.writers(), 0);
            assert!(!runner.runner.target.exists());
        }
    }
}

fn seeded(root: &Path, args: Value, dry: bool) -> PreparedInfobaseCreate {
    let request = InvocationRequest::new(
        ToolIdentity::Run,
        json!({"op": OPERATION, "args": args, "dryRun": dry}),
        root.display().to_string(),
        5_000,
    )
    .unwrap();
    PreparedInfobaseCreate::parse(&request).unwrap()
}

fn execute(root: &Path, args: Value, dry: bool, runner: &FileRunner) -> DomainResult {
    execute_with_resolved_runner(
        &seeded(root, args, dry),
        runner,
        CancellationToken::new(),
        &tool(root),
        VERSION,
    )
}

/// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
#[test]
fn medium_seed_previews_use_the_physical_project_under_a_host_directory_alias() {
    let parent = workspace();
    let project = workspace_in(parent.path());
    let links = tempfile::tempdir().unwrap();
    let alias = links.path().join("host-temp");
    create_directory_alias(parent.path(), &alias).unwrap();
    let hint = alias.join(project.path().file_name().unwrap());
    let runner = FileRunner::new(project.path(), Apply::Create);

    for input in ["seed.cf", "seed.dt"] {
        fs::write(project.path().join(input), b"input bytes").unwrap();
        let preview = execute(&hint, json!({"input": input}), true, &runner);
        assert!(preview.ok, "{preview:?}");
        let data = preview.data.unwrap();
        assert_eq!(data["state"], "planned");
        assert_eq!(data["input"], input);
        assert_eq!(data["inputBytes"], 11);
        let calls = runner.calls.lock().unwrap();
        let args = calls.last().unwrap();
        for (flag, expected) in [
            ("--config", project.path().join(CONFIG_NAME)),
            ("--input", project.path().join(input)),
        ] {
            assert!(
                args.windows(2)
                    .any(|pair| pair[0] == flag && Path::new(&pair[1]) == expected),
                "{args:?}"
            );
        }
    }
    assert_eq!(runner.writers(), 0);
    assert_eq!(runner.calls.lock().unwrap().len(), 2);
}

/// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
#[test]
fn medium_a_directory_link_inside_the_seed_path_is_refused_before_calling_the_runner() {
    let project = workspace();
    let inputs = project.path().join("inputs");
    fs::create_dir(&inputs).unwrap();
    fs::write(inputs.join("seed.cf"), b"input bytes").unwrap();
    create_directory_alias(&inputs, &project.path().join("linked-inputs")).unwrap();

    let runner = FileRunner::new(project.path(), Apply::Create);
    let refusal = execute(
        project.path(),
        json!({"input": "linked-inputs/seed.cf"}),
        true,
        &runner,
    );
    assert!(!refusal.ok, "{refusal:?}");
    assert_eq!(refusal.diagnostics[0]["code"], "bad_value");
    assert!(runner.calls.lock().unwrap().is_empty());
}

/// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
#[test]
fn each_file_creation_form_previews_its_own_request_and_confirms_one_native_writer() {
    for (args, mode, seed_path) in [
        (json!({"empty":true}), "empty", None),
        (
            json!({"input":"inputs/Моя конфигурация.CF"}),
            "cf",
            Some("inputs/Моя конфигурация.CF"),
        ),
        (
            json!({"input":"inputs/Моя база.dt"}),
            "dt",
            Some("inputs/Моя база.dt"),
        ),
    ] {
        let root = workspace();
        let root = root.path();
        if let Some(path) = seed_path {
            fs::create_dir(root.join("inputs")).unwrap();
            fs::write(root.join(path), b"input bytes").unwrap();
        }
        let runner = FileRunner::new(root, Apply::Create);
        let planned = execute(root, args.clone(), true, &runner);
        assert!(planned.ok, "{planned:?}");
        assert_eq!(planned.next[0]["args"]["args"], args);
        assert_eq!(runner.writers(), 0);
        let result = execute(root, args.clone(), false, &runner);
        assert!(result.ok, "{result:?}");
        let data = result.data.unwrap();
        assert_eq!(data["state"], "created");
        assert_eq!(data["creationMode"], mode);
        assert_eq!(data["input"], json!(seed_path));
        let plan_data = planned.data.unwrap();
        assert_eq!(data["inputSha256"], plan_data["inputSha256"]);
        assert_eq!(data["inputBytes"], plan_data["inputBytes"]);
        assert_eq!(data["targetState"], "exists");
        assert_eq!(data["providerDispatched"], true);
        assert_eq!(runner.writers(), 1);
        for args in runner.calls.lock().unwrap().iter() {
            assert!(!args.contains(&"--recreate".into()));
            let selected = args.iter().position(|arg| arg == "--infobase").unwrap();
            assert_eq!(args[selected + 1], "origin");
            if let Some(path) = seed_path {
                let flag = args.iter().position(|x| x == "--input").unwrap();
                assert_eq!(Path::new(&args[flag + 1]), root.join(path));
                assert_eq!(fs::read(root.join(path)).unwrap(), b"input bytes");
                assert_eq!(data["inputBytes"], 11);
            } else {
                assert!(args.contains(&"--empty".to_owned()));
            }
        }
        let existing = execute(root, args, false, &runner);
        assert!(
            !existing.ok && existing.human_choice.is_none(),
            "{existing:?}"
        );
        assert_eq!(existing.diagnostics[0]["code"], "invalid_state");
        assert_eq!(existing.data.unwrap()["state"], "notCreated");
        assert_eq!(runner.writers(), 1);
    }
}

/// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
#[test]
fn a_partial_file_or_a_lost_reply_cannot_establish_creation_or_run_the_writer_again() {
    for (apply, state) in [
        (Apply::FailAfterCreate, "exists"),
        (Apply::LostReply, "exists"),
        (Apply::ChangeOrigin, "unknown"),
    ] {
        let root = workspace();
        let runner = FileRunner::new(root.path(), apply);
        fs::write(root.path().join("in.cf"), b"incoming").unwrap();
        let result = execute(root.path(), json!({"input":"in.cf"}), false, &runner);
        assert!(
            !result.ok && result.next.is_empty() && result.human_choice.is_none(),
            "{result:?}"
        );
        let data = result.data.unwrap();
        assert_eq!(data["state"], "unconfirmed");
        assert_eq!(data["targetState"], state);
        assert_eq!(runner.writers(), 1);
        assert_eq!(
            fs::read(runner.target.join("1Cv8.1CD")).unwrap(),
            b"private base"
        );
        assert_eq!(fs::read(root.path().join("in.cf")).unwrap(), b"incoming");
        if matches!(apply, Apply::FailAfterCreate) {
            assert_eq!(data["runnerCode"], "platform_failure");
            assert_eq!(data["providerDispatched"], true);
        }
    }
}

#[test]
fn only_a_dispatched_dt_restore_reports_the_typed_license_refusal() {
    let root = workspace();
    let root = root.path();
    for input in ["input.dt", "input.cf"] {
        fs::write(root.join(input), b"seed").unwrap();
    }
    let dt = json!({"input":"input.dt"});
    let failure = json!({
        "ok":false, "command":"infobase create",
        "error":{"code":"platform_failure","kind":"platform","message":"license unavailable"},
        "data":{"ok":false, "provider_dispatched":true, "provider":{"selected":"designer"},
            "steps":[{"action":"create","target":"infobase","status":"failed"}],
            "platform_cause":"platform_license_unavailable"}
    });
    let run = |args, dry, refusal: Value| {
        let plan = process(
            json!({"ok":true,"command":"infobase create","data":{"ok":true,
            "provider_dispatched":false,"steps":[{"target":"infobase","action":"create","status":"planned"}]}}),
            true,
        );
        let failed = process(refusal, false);
        let replies = if dry {
            vec![failed]
        } else {
            vec![plan.clone(), failed, plan]
        };
        let result = execute_with_resolved_runner(
            &seeded(root, args, dry),
            &SequenceRunner::new(replies),
            CancellationToken::new(),
            &tool(root),
            VERSION,
        );
        assert!(!result.ok, "{result:?}");
        result.data.unwrap_or(Value::Null)
    };
    let data = run(dt.clone(), false, failure.clone());
    assert_eq!(data["cause"], "platform_license_unavailable");
    assert_eq!(data["state"], "unconfirmed");
    assert_eq!(data["targetState"], "absent");
    assert_eq!(data["providerDispatched"], true);
    assert_eq!(data["runnerCode"], "platform_failure");

    for (args, dry) in [
        (json!({"input":"input.cf"}), false),
        (json!({"empty":true}), false),
        (dt.clone(), true),
    ] {
        assert!(run(args, dry, failure.clone()).get("cause").is_none());
    }
    for (field, replacement) in [
        ("/data/platform_cause", Value::Null),
        ("/data/platform_cause", json!("unknown")),
        (
            "/data/platform_cause",
            json!(["platform_license_unavailable"]),
        ),
        ("/data/provider_dispatched", json!(false)),
        ("/data/provider_dispatched", Value::Null),
        ("/data/provider/selected", json!("unknown")),
        ("/data/ok", json!(true)),
        ("/error/code", json!("other_failure")),
        ("/error/kind", json!("validation")),
        ("/data/steps/0/target", json!("other")),
        ("/data/steps/0/action", json!("update")),
        ("/data/steps/0/status", json!("ok")),
        ("/data/steps", json!([])),
        ("/command", json!("infobase restore")),
    ] {
        let mut other = failure.clone();
        *other.pointer_mut(field).unwrap() = replacement;
        assert!(
            run(dt.clone(), false, other).get("cause").is_none(),
            "{field}"
        );
    }
    for (field, foreign) in [
        ("source", json!({"infobase":"copy","snapshot":"backup.dt"})),
        ("removed", json!([])),
    ] {
        let mut other = failure.clone();
        other["data"][field] = foreign;
        assert!(
            run(dt.clone(), false, other).get("cause").is_none(),
            "{field}"
        );
    }
    let mut untyped = failure;
    untyped["data"]
        .as_object_mut()
        .unwrap()
        .remove("platform_cause");
    assert!(run(dt, false, untyped).get("cause").is_none());
}

/// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
#[test]
fn file_origin_observation_uses_one_complete_declared_file_value() {
    let root = workspace();
    let origin = root.path().join(LOCAL_CONFIG_NAME);
    for (connection, expected) in [
        (r#"File="db;copy""#, Some("db;copy")),
        (r#"File="db;copy";Locale=ru;"#, Some("db;copy")),
        (
            r#"Locale="ru";file='db;копия';DBPageSize=8"#,
            Some("db;копия"),
        ),
        (r#"File='O''Brien;папка';Locale=ru;"#, Some("O'Brien;папка")),
        (r#"Usr="Имя"";номер";File=db"#, Some("db")),
        (r#"/F "db;copy" /N "test name" /P sample"#, Some("db;copy")),
        (r#"-N test /F "db;copy" /Lru /WA-"#, Some("db;copy")),
        (r#"/F db /S server\name"#, None),
        (r#"/F db /F other"#, None),
        (r#"/F db /Out unrelated"#, None),
        (r#"/F db /P"#, None),
        (r#"File="db;copy";File=db"#, None),
        (r#"File=;File="db;copy""#, None),
        (r#"File="db;copy"#, None),
        (r#"File="db;copy"x;Locale=ru"#, None),
        (r#"File=db;Locale="ru"#, None),
        (r#"Srvr=host;File="db;copy";Ref=other"#, None),
    ] {
        let yaml = format!(
            "infobases:\n  origin:\n    connection: {}\n",
            json!(connection)
        );
        fs::write(&origin, &yaml).unwrap();
        let preview_runner = FileRunner::new(root.path(), Apply::Create);
        let data = execute(root.path(), json!({"empty":true}), true, &preview_runner);
        assert_eq!(data.ok, expected.is_some(), "{connection}: {data:?}");
        assert_eq!(fs::read_to_string(&origin).unwrap(), yaml);
        if let Some(path) = expected {
            let target = root.path().join(path);
            fs::create_dir_all(&target).unwrap();
            fs::write(target.join("1Cv8.1CD"), b"existing database").unwrap();
            let runner = SequenceRunner::new(vec![process(
                json!({"ok":false,"command":RUNNER_COMMAND,
                "data":{"message":"exists"},"error":{"kind":"validation","code":"invalid_argument"}}),
                false,
            )]);
            let busy = execute_with_resolved_runner(
                &seeded(root.path(), json!({"empty":true}), false),
                &runner,
                CancellationToken::new(),
                &tool(root.path()),
                VERSION,
            );
            assert!(!busy.ok);
            let refused = busy.data.unwrap();
            assert_eq!(refused["targetState"], "exists", "{connection}");
            assert_eq!(refused["state"], "notCreated");
            assert_eq!(refused["providerDispatched"], false);
            assert_eq!(runner.call_count(), 1);
            fs::remove_file(target.join("1Cv8.1CD")).unwrap();
        } else {
            assert_eq!(data.diagnostics[0]["code"], "invalid_state");
            assert!(preview_runner.calls.lock().unwrap().is_empty());
        }
    }
}

/// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
#[test]
fn rejects_unknown_or_crossed_modes_paths_and_non_file_origins() {
    assert!(file::Seed::parse(json!({}).as_object().unwrap())
        .unwrap()
        .is_none());
    for args in [
        json!({"empty":false}),
        json!({"empty":true,"input":"a.cf"}),
        json!({"input":"/etc/a.dt"}),
        json!({"input":"E:/a.cf"}),
        json!({"input":"a/../b.cf"}),
        json!({"input":"a\\..\\b.cf"}),
        json!({"input":"a.cfe"}),
        json!({"input":null}),
        json!({"recreate":true}),
        json!({"empty":true,"name":"other"}),
    ] {
        assert!(
            file::Seed::parse(args.as_object().unwrap()).is_err(),
            "{args}"
        );
    }
    let root = workspace();
    let runner = FileRunner::new(root.path(), Apply::Create);
    let absent = execute(root.path(), json!({"input":"missing.dt"}), false, &runner);
    assert_eq!(absent.diagnostics[0]["code"], "bad_value");
    fs::write(
        root.path().join(LOCAL_CONFIG_NAME),
        "infobases:\n  origin:\n    connection: 'Srvr=host;Ref=other'\n",
    )
    .unwrap();
    let cluster = execute(root.path(), json!({"empty":true}), false, &runner);
    assert_eq!(cluster.diagnostics[0]["code"], "invalid_state");
    assert!(runner.calls.lock().unwrap().is_empty());
}
