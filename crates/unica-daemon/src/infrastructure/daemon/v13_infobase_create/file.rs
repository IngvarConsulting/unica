//! Creation from a closed workspace file or with no initial configuration.
use super::super::runner::origin_section;
use super::super::v13_infobase_exports::{closed_workspace_relative_path, map_runner_code};
use super::*;
use std::fs;
use std::io::ErrorKind;
use unica_workspace::paths::{metadata_is_link_or_reparse_point, normalize_path_identity};
use unica_workspace::read::{open_source_directory, FileStamp};

#[derive(Clone, Debug)]
pub(super) enum Seed {
    Empty,
    Cf(PathBuf),
    Dt(PathBuf),
}

impl Seed {
    pub(super) fn parse(args: &Map<String, Value>) -> Result<Option<Self>, DomainResult> {
        if args.is_empty() {
            return Ok(None);
        }
        if args.len() == 1 {
            if args.get("empty") == Some(&Value::Bool(true)) {
                return Ok(Some(Self::Empty));
            }
            if let Some(input) = args.get("input").and_then(Value::as_str) {
                let portable = input.replace('\\', "/");
                if portable.starts_with('/') || portable.as_bytes().get(1) == Some(&b':') {
                    return Err(reject(
                        RefusalCode::BadValue,
                        "input must be workspace-relative",
                    ));
                }
                let path = closed_workspace_relative_path(&portable)
                    .map_err(|why| reject(RefusalCode::BadValue, why))?;
                let suffix = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
                if suffix.eq_ignore_ascii_case("cf") {
                    return Ok(Some(Self::Cf(path)));
                }
                if suffix.eq_ignore_ascii_case("dt") {
                    return Ok(Some(Self::Dt(path)));
                }
            }
        }
        Err(reject(
            RefusalCode::BadValue,
            "infobase.create accepts {}, {empty:true}, or {input: a workspace-relative .cf or .dt}",
        ))
    }

    fn input(&self) -> Option<&Path> {
        match self {
            Self::Empty => None,
            Self::Cf(path) | Self::Dt(path) => Some(path),
        }
    }

    fn mode(&self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Cf(_) => "cf",
            Self::Dt(_) => "dt",
        }
    }

    fn identity(&self, dry_run: bool) -> Value {
        json!({
            "op": OPERATION, "dryRun": dry_run, "infobase": INFOBASE_NAME,
            "creationMode": self.mode(),
            "input": self.input().map(|path| path.to_string_lossy().replace('\\', "/")),
        })
    }

    fn flags(&self, root: &Path) -> Vec<String> {
        match self.input() {
            Some(input) => vec!["--input".into(), root.join(input).display().to_string()],
            None => vec!["--empty".into()],
        }
    }

    fn snapshot(&self, prepared: &PreparedInfobaseCreate) -> Result<Snapshot, DomainResult> {
        let root = &prepared.context.workspace_root;
        let target = origin_directory(root)?;
        let stamp = self.input_stamp(root)?;
        let input = self
            .input()
            .map(|relative| {
                // Each component is opened relative to its verified directory without following links.
                digest_optional_workspace_file(root, relative)
                    .ok()
                    .flatten()
                    .filter(|(_, size)| *size > 0)
                    .ok_or_else(|| {
                        reject(RefusalCode::BadValue,
                    "input must be an existing, non-empty regular workspace file without links")
                    })
            })
            .transpose()?;
        Ok(Snapshot {
            profile: capture_inputs(prepared)?,
            target,
            input,
            stamp,
        })
    }

    fn input_stamp(&self, root: &Path) -> Result<Option<FileStamp>, DomainResult> {
        self.input()
            .map(|path| {
                open_source_directory(root)
                    .and_then(|dir| dir.relative_file_stamp(path))
                    .ok()
                    .flatten()
                    .ok_or_else(|| {
                        reject(
                            RefusalCode::BadValue,
                            "input must be a regular workspace file without links",
                        )
                    })
            })
            .transpose()
    }

    pub(super) fn execute(
        &self,
        prepared: &PreparedInfobaseCreate,
        runner: &dyn ProcessRunner,
        tool: &BundledTool,
        cancellation: &CancellationToken,
    ) -> DomainResult {
        let before = match self.snapshot(prepared) {
            Ok(value) => value,
            Err(result) => return result,
        };
        let flags = self.flags(&prepared.context.workspace_root);
        let invoke = |dry_run: bool, cancellation: &CancellationToken| {
            let output = run_create(prepared, tool, runner, cancellation, &flags, dry_run)?;
            let envelope = read_envelope(&output)?;
            Reply::parse(&output, envelope, self, dry_run)
        };
        let initial = marker(&before.target);
        let preview = invoke(true, cancellation);
        if !before.selection_unchanged(prepared)
            || !self
                .input_stamp(&prepared.context.workspace_root)
                .is_ok_and(|stamp| stamp == before.stamp)
            || marker(&before.target) != initial
        {
            return reject(
                RefusalCode::ConcurrentChange,
                "the input, origin or target changed during preview",
            );
        }
        match preview {
            Ok(Reply::Planned) if initial == Presence::Absent => {}
            Ok(Reply::Refused { ref code, .. })
                if code == "invalid_argument" && initial == Presence::Present =>
            {
                let mut result = reject(
                    RefusalCode::InvalidState,
                    "the selected file infobase already exists; creation left it unchanged",
                );
                result.data =
                    Some(self.observation(prepared.dry_run, "notCreated", initial, Some(false)));
                return result;
            }
            Ok(Reply::Refused { code, .. }) => {
                let mut result = refusal(&code);
                let mut data =
                    self.observation(prepared.dry_run, "notCreated", initial, Some(false));
                data["runnerCode"] = json!(code);
                result.data = Some(data);
                return result;
            }
            Err(result) => return result,
            _ => {
                return reject(
                    RefusalCode::InvalidState,
                    "the selected file infobase could not be confirmed absent",
                )
            }
        };
        if prepared.dry_run {
            let mut result = DomainResult::success(
                "the runner planned creation of a new file infobase without starting the platform",
            );
            let mut data = self.observation(true, "planned", Presence::Absent, Some(false));
            before.record_input(&mut data);
            data["plan"] =
                json!({"target":"infobase","action":"create","initializesSources":false});
            result.data = Some(data);
            result.next.push(json!({"tool":"unica.run","args":{"op":OPERATION,"infobase":INFOBASE_NAME,"args":prepared.call.get("args"),"dryRun":false},"reason":"create the planned file infobase"}));
            return result;
        }
        if cancellation.is_cancelled() {
            return reject(
                RefusalCode::Cancelled,
                "creation was cancelled before dispatch",
            );
        }

        let applied = invoke(false, cancellation);
        // Finish observing an already-dispatched mutation even if the front end disconnected.
        // Never run the writer again to recover its answer.
        let same_target = before.selection_unchanged(prepared);
        let observation = if same_target {
            let presence = marker(&before.target);
            let check = invoke(true, &CancellationToken::new());
            if self.snapshot(prepared).is_ok_and(|after| after == before)
                && marker(&before.target) == presence
            {
                match (presence, check) {
                    (Presence::Present, Ok(Reply::Refused { code, .. }))
                        if code == "invalid_argument" =>
                    {
                        Presence::Present
                    }
                    (Presence::Absent, Ok(Reply::Planned)) => Presence::Absent,
                    _ => Presence::Unknown,
                }
            } else {
                Presence::Unknown
            }
        } else {
            Presence::Unknown
        };
        match applied {
            Ok(Reply::Created) if observation == Presence::Present => {
                let mut result = DomainResult::success("the runner created the file infobase with the requested initial contents. A repeated preview refused the target and its file exists");
                let mut data = self.observation(false, "created", observation, Some(true));
                data["initializesSources"] = json!(false);
                data["targetStateAttestedBy"] =
                    json!(["providerStep", "repeatedPreview", "fileMarker"]);
                before.record_input(&mut data);
                result.data = Some(data);
                result
                    .changed
                    .push(json!({"infobase":true,"kind":"created"}));
                result
            }
            Ok(Reply::Refused {
                code,
                dispatched,
                cause,
            }) => {
                let before_dispatch = dispatched == Some(false) && observation != Presence::Unknown;
                let mut result = if before_dispatch
                    && observation == Presence::Present
                    && code == "invalid_argument"
                {
                    reject(RefusalCode::ConcurrentChange, "the selected file infobase appeared before dispatch. Creation left it unchanged")
                } else {
                    refusal(&code)
                };
                let state = if before_dispatch {
                    "notCreated"
                } else {
                    "unconfirmed"
                };
                let mut data = self.observation(false, state, observation, dispatched);
                data["runnerCode"] = json!(code);
                if let Some(cause) = cause {
                    data["cause"] = json!(cause);
                }
                result.data = Some(data);
                result
            }
            outcome => {
                let dispatched = if matches!(outcome, Ok(Reply::Created)) {
                    Some(true)
                } else {
                    None
                };
                let mut result = reject(RefusalCode::InvalidResult,
                    "the result of creating the file infobase could not be confirmed; preserve the target and inspect the original task result");
                result.data = Some(self.observation(false, "unconfirmed", observation, dispatched));
                result
            }
        }
    }

    fn observation(
        &self,
        dry_run: bool,
        state: &str,
        observed: Presence,
        dispatched: Option<bool>,
    ) -> Value {
        let mut data = self.identity(dry_run);
        data["state"] = json!(state);
        data["targetState"] = json!(observed.label());
        data["providerDispatched"] = json!(dispatched);
        data
    }
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    profile: StableInputs,
    target: PathBuf,
    input: Option<(String, u64)>,
    stamp: Option<FileStamp>,
}

impl Snapshot {
    fn record_input(&self, data: &mut Value) {
        if let Some((sha, size)) = &self.input {
            data["inputSha256"] = json!(sha);
            data["inputBytes"] = json!(size);
        }
    }

    /// The confirmation preview only needs the same origin. Its caller checks the
    /// original input bytes again after that preview.
    fn selection_unchanged(&self, prepared: &PreparedInfobaseCreate) -> bool {
        capture_inputs(prepared).is_ok_and(|profile| profile == self.profile)
            && origin_directory(&prepared.context.workspace_root)
                .is_ok_and(|target| target == self.target)
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Presence {
    Absent,
    Present,
    Unknown,
}
impl Presence {
    fn label(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Present => "exists",
            Self::Unknown => "unknown",
        }
    }
}

fn marker(target: &Path) -> Presence {
    match fs::symlink_metadata(target.join("1Cv8.1CD")) {
        Ok(metadata) if metadata.is_file() && !metadata_is_link_or_reparse_point(&metadata) => {
            Presence::Present
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Presence::Absent,
        _ => Presence::Unknown,
    }
}

fn origin_directory(root: &Path) -> Result<PathBuf, DomainResult> {
    let origin = origin_section(root).ok().flatten();
    let connection = origin
        .as_ref()
        .filter(|origin| origin.get("standalone").is_none_or(|value| value.is_null()))
        .and_then(|origin| origin.get("connection"))
        .and_then(|value| value.as_str())
        .map(str::trim);
    let directory = connection.and_then(connection_directory).ok_or_else(|| {
        reject(
            RefusalCode::InvalidState,
            "this form of infobase.create requires a configured file origin",
        )
    })?;
    normalize_path_identity(&root.join(directory)).map_err(|_| {
        reject(
            RefusalCode::InvalidState,
            "the directory of the selected file infobase cannot be resolved",
        )
    })
}

/// The runner resolves the declared File value or the /F argument relative to the config directory.
/// The address and credentials are private. Refuse an ambiguous value before a provider launch.
fn connection_directory(connection: &str) -> Option<String> {
    if connection.chars().any(char::is_control) {
        return None;
    }
    if connection.starts_with(['/', '-']) {
        let mut args = Vec::new();
        let mut part = String::new();
        let mut quoted = false;
        for ch in connection.chars() {
            if ch == '"' {
                quoted = !quoted;
            } else if ch.is_whitespace() && !quoted {
                if !part.is_empty() {
                    args.push(std::mem::take(&mut part));
                }
            } else {
                part.push(ch);
            }
        }
        if !part.is_empty() {
            args.push(part);
        }
        if quoted
            || args.len() != 2
            || !(args[0].eq_ignore_ascii_case("/F") || args[0].eq_ignore_ascii_case("-F"))
        {
            return None;
        }
        return args.pop();
    }
    let mut file = None;
    for part in connection
        .split(';')
        .map(str::trim)
        .filter(|val| !val.is_empty())
    {
        let (key, val) = part.split_once('=')?;
        if key.trim().eq_ignore_ascii_case("file") {
            if file.is_some() {
                return None;
            }
            let value = val.trim();
            let unquoted = ['"', '\'']
                .into_iter()
                .find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote))
                .unwrap_or(value);
            file = (!unquoted.is_empty()).then(|| unquoted.to_owned());
        }
    }
    file
}

enum Reply {
    Planned,
    Created,
    Refused {
        code: String,
        dispatched: Option<bool>,
        cause: Option<&'static str>,
    },
}

impl Reply {
    fn parse(
        output: &ProcessOutput,
        envelope: Value,
        seed: &Seed,
        dry_run: bool,
    ) -> Result<Self, DomainResult> {
        let dispatch = envelope["data"]["provider_dispatched"].as_bool();
        if dry_run && dispatch == Some(true) {
            return Err(reject(
                RefusalCode::InvalidResult,
                "the runner dispatched a provider during file creation preview",
            ));
        }
        if !output.status_success && envelope["ok"] == false {
            let code = envelope["error"]["code"].as_str().filter(|code| {
                !code.is_empty()
                    && code.len() <= 64
                    && code.bytes().all(|ch| ch.is_ascii_lowercase() || ch == b'_')
            });
            if let Some(code) = code {
                // v0.19.2 emits a message-only data object for its validation refusal
                // before taking locks or starting a provider. Its text is localized.
                let preflight = code == "invalid_argument"
                    && envelope["error"]["kind"] == "validation"
                    && envelope["data"].as_object().is_some_and(|data| {
                        data.len() == 1 && data.get("message").is_some_and(Value::is_string)
                    });
                return Ok(Self::Refused {
                    code: code.to_owned(),
                    dispatched: dispatch.or_else(|| preflight.then_some(false)),
                    cause: match (seed, dry_run, dispatch, code) {
                        (Seed::Dt(_), false, Some(true), "platform_failure") => {
                            dt_restore_cause(&envelope)
                        }
                        _ => None,
                    },
                });
            }
        }
        if output.status_success
            && envelope["ok"] == true
            && envelope["error"].is_null()
            && envelope["data"]["ok"] == true
            && dispatch == Some(!dry_run)
        {
            if let Some([step]) = envelope["data"]["steps"].as_array().map(Vec::as_slice) {
                if step["target"] == INFOBASE_STEP && step["action"] == "create" {
                    if dry_run && step["status"] == "planned" {
                        return Ok(Self::Planned);
                    }
                    if !dry_run && step["status"] == "ok" {
                        return Ok(Self::Created);
                    }
                }
            }
        }
        Err(reject(
            RefusalCode::InvalidResult,
            "v8-runner did not confirm the requested file creation step",
        ))
    }
}

fn dt_restore_cause(envelope: &Value) -> Option<&'static str> {
    const LICENSE_UNAVAILABLE: &str = "platform_license_unavailable";
    let data = &envelope["data"];
    let [step] = data["steps"].as_array()?.as_slice() else {
        return None;
    };
    (envelope["error"]["kind"] == "platform"
        && data["ok"] == false
        && data["provider"]["selected"] == "designer"
        && data["source"].is_null()
        && data["removed"].is_null()
        && step["action"] == "create"
        && step["target"] == INFOBASE_STEP
        && step["status"] == "failed"
        && data["platform_cause"] == LICENSE_UNAVAILABLE)
        .then_some(LICENSE_UNAVAILABLE)
}

fn refusal(code: &str) -> DomainResult {
    let mut result = reject(map_runner_code(code), "v8-runner refused the requested file creation; preserve the target and inspect the original result");
    result.data = Some(json!({"runnerCode":code}));
    result
}
