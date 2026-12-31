//! Holding the runner's live Designer agent of a working copy.
//!
//! The pinned runner keeps a Designer agent alive between its commands
//! (`provider.endpoint.live`). An agent nobody holds goes after 15 minutes
//! without commands; a held one stays while its holder lives. Unica holds the
//! agent of a working copy it works with, so its runner commands neither start
//! the Designer anew nor take another license session.
//!
//! The holder is this daemon process: `--holder-pid` and the start time the OS
//! names for it. Unica holds only an agent that already stays after a command
//! of its own (`kept`) and does not have it among its holders: the agent is
//! then the one the command used, and `agent hold` only marks it. Unica lets
//! go of it after [`IDLE`] without runner commands and without editor sessions
//! of the working copy, when the last editor session of the working copy
//! closes, and before it holds a third one (Unica's [`LIMIT`]). On daemon
//! exit the runner removes the mark
//! of a holder that is gone. Holding and letting go run apart from the answer
//! of the command, and a hold that fails never fails a command.
//!
//! As the runner keeps it, a live agent stays connected to its infobase
//! between commands and so locks a file infobase for configuring;
//! `v8-runner agent release` in the working copy disconnects it.
use super::runner::PinnedRunner;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use unica_process::runner::{ProcessCommand, ProcessRunner};
use unica_work_control::cancellation::CancellationToken;
use unica_workspace::paths::normalize_path_identity;

/// Live agents held at most by this Unica process, independent of the runner.
// resource-limit: live-agent.held-agents
// class: concurrency
// unit: count
// scope: process
// value: 2
// resource: Живые агенты Конфигуратора, которых держит один процесс демона Unica.
// status: unproven
// origin: предел удержаний демона Unica, выбранный при переходе на v8-runner 0.17 (#2802)
// problem: третье удержание занимает дополнительный сеанс лицензии
// on-reach: перед удержанием агента третьей рабочей копии Unica отпускает давно не нужного агента без сессий редактора
pub(super) const LIMIT: usize = 2;

/// Time without runner commands and editor sessions after which Unica lets go
/// of the agent of a working copy: the warm time of a workspace actor
/// (`WARM_WORKSPACE_ACTOR_TTL`).
pub(super) const IDLE: Duration = Duration::from_secs(600);

/// How long `agent hold` and `agent release` may take: they only mark an agent
/// that is already alive.
// resource-limit: live-agent.mark-timeout
// class: deadline
// unit: ms
// scope: request
// value: 30000
// resource: Время одной команды `agent hold` или `agent release` раннера.
// status: unproven
// origin: #2802
// problem: отметка живого агента, которая не завершилась, держала бы поток удержания
// on-reach: процесс раннера завершается; неоконченное удержание повторяется на следующей команде, отпуск считается сделанным
const MARK_TIMEOUT: Duration = Duration::from_secs(30);

/// What Unica asks of the agent of a working copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mark {
    Hold,
    Release,
}

/// This daemon process as the holder of live agents.
#[derive(Debug, Clone)]
pub(super) struct Holder {
    pid: u32,
    started_at: Option<String>,
}

impl Holder {
    fn of_this_process() -> Self {
        Self {
            pid: std::process::id(),
            started_at: unica_process::process_started_at()
                .map(|at| chrono::DateTime::<chrono::Utc>::from(at).to_rfc3339()),
        }
    }

    fn args(&self) -> Vec<String> {
        let mut args = vec!["--holder-pid".to_string(), self.pid.to_string()];
        if let Some(started_at) = &self.started_at {
            args.push("--holder-started-at".to_string());
            args.push(started_at.clone());
        }
        args
    }
}

#[derive(Debug, Default)]
struct Root {
    /// The runner of the working copy, from its last command.
    program: Option<PathBuf>,
    held: bool,
    last_used: Option<Instant>,
    editor_sessions: usize,
    /// The runner refused a hold for good ([`gives_up`]): it is not repeated
    /// until the daemon restarts.
    gave_up: bool,
    /// Reserve a slot while another working copy may also be asking for one.
    taking_hold: bool,
}

pub(super) struct LiveAgents {
    holder: Holder,
    roots: Mutex<HashMap<PathBuf, Root>>,
    sweeping: Mutex<bool>,
}

/// The live agents of this daemon process.
pub(super) fn live_agents() -> &'static LiveAgents {
    static AGENTS: OnceLock<LiveAgents> = OnceLock::new();
    AGENTS.get_or_init(|| LiveAgents::new(Holder::of_this_process()))
}

impl LiveAgents {
    fn new(holder: Holder) -> Self {
        Self {
            holder,
            roots: Mutex::new(HashMap::new()),
            sweeping: Mutex::new(false),
        }
    }

    fn roots(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Root>> {
        self.roots.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// A runner command of `root` starts: the working copy is in use, and a
    /// long command does not make its agent look idle.
    pub(super) fn touch(&self, root: &Path, now: Instant) {
        if let Ok(root) = normalize_path_identity(root) {
            self.roots().entry(root).or_default().last_used = Some(now);
        }
    }

    /// The runner only describes its own session. Unica decides which of
    /// the surviving agents to hold for its editor sessions.
    pub(super) fn after_command(
        &self,
        root: &Path,
        program: &Path,
        agent: &serde_json::Value,
        now: Instant,
    ) -> Vec<(PathBuf, Mark)> {
        let Ok(root) = normalize_path_identity(root) else {
            return Vec::new();
        };
        let kept = agent["kept"] == true;
        let reason = agent["reason"].as_str();
        let mut roots = self.roots();
        let entry = roots.entry(root.clone()).or_default();
        entry.program = Some(program.to_path_buf());
        entry.last_used = Some(now);
        // With no keeper confirmation we cannot infer that a mark is gone.
        if kept || reason == Some("removed") {
            entry.held = kept && agent["heldByUnica"] == true;
        }
        if !kept || entry.held || entry.gave_up || entry.taking_hold {
            return Vec::new();
        }
        let mut marks = Vec::new();
        if let Some(other) = least_recently_used(&roots, &root, LIMIT - 1) {
            marks.push((other, Mark::Release));
        }
        marks.push((root, Mark::Hold));
        marks
    }

    /// Runs the marks of [`Self::after_command`]. Returns whether Unica holds
    /// an agent: then the sweep is needed ([`Self::keep_sweeping`]).
    pub(super) fn perform(&self, runner: &dyn ProcessRunner, marks: &[(PathBuf, Mark)]) -> bool {
        for (root, mark) in marks {
            if *mark == Mark::Release {
                if self
                    .roots()
                    .get(root)
                    .is_some_and(|entry| entry.editor_sessions > 0)
                    || self.mark(runner, root, *mark).is_err()
                {
                    break;
                }
                continue;
            }
            // Recheck the limit after release, before leaving the lock to
            // call the runner. Commands from different roots run concurrently.
            {
                let mut roots = self.roots();
                if roots
                    .values()
                    .filter(|entry| entry.held || entry.taking_hold)
                    .count()
                    >= LIMIT
                {
                    break;
                }
                let entry = roots.entry(root.clone()).or_default();
                if entry.held || entry.taking_hold || entry.gave_up {
                    break;
                }
                entry.taking_hold = true;
            }
            let result = self.mark(runner, root, *mark);
            let mut roots = self.roots();
            let entry = roots.entry(root.clone()).or_default();
            entry.taking_hold = false;
            match result {
                Ok(()) => entry.held = true,
                Err(Some(error)) if gives_up(&error) => entry.gave_up = true,
                Err(_) => {}
            }
        }
        self.holding()
    }

    fn holding(&self) -> bool {
        self.roots().values().any(|root| root.held)
    }

    /// An editor session of `root` opened: while it lasts, the held agent of
    /// the working copy is not let go for idleness. Nothing is started.
    pub(super) fn editor_session_opened(&self, root: &Path) {
        let Ok(root) = normalize_path_identity(root) else {
            return;
        };
        self.roots().entry(root).or_default().editor_sessions += 1;
    }

    /// An editor session of `root` closed. With the last one, the held agent
    /// of the working copy is to be let go: returns the working copy for
    /// [`Self::release`].
    pub(super) fn editor_session_closed(&self, root: &Path) -> Option<PathBuf> {
        let root = normalize_path_identity(root).ok()?;
        let mut roots = self.roots();
        let entry = roots.get_mut(&root)?;
        entry.editor_sessions = entry.editor_sessions.saturating_sub(1);
        (entry.editor_sessions == 0 && entry.held).then_some(root)
    }

    /// Lets go of the held agent of `root`.
    pub(super) fn release(&self, runner: &dyn ProcessRunner, root: &Path) {
        let _ = self.mark(runner, root, Mark::Release);
    }

    /// Lets go of the agents of working copies idle for [`IDLE`] without
    /// editor sessions. Returns whether Unica still holds an agent.
    pub(super) fn sweep(&self, runner: &dyn ProcessRunner, now: Instant) -> bool {
        let idle: Vec<PathBuf> = self
            .roots()
            .iter()
            .filter(|(_, root)| {
                root.held
                    && root.editor_sessions == 0
                    && root
                        .last_used
                        .is_none_or(|used| now.saturating_duration_since(used) >= IDLE)
            })
            .map(|(path, _)| path.clone())
            .collect();
        for root in idle {
            let _ = self.mark(runner, &root, Mark::Release);
        }
        self.holding()
    }

    /// Starts the background sweep once Unica holds an agent; it stops when
    /// Unica holds none. Whether to stop is decided under the same lock that
    /// starts it, so an agent held meanwhile is swept.
    pub(super) fn keep_sweeping(&'static self) {
        let mut sweeping = self
            .sweeping
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *sweeping {
            return;
        }
        *sweeping = true;
        let started = std::thread::Builder::new()
            .name("unica-live-agent-sweep".to_string())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_secs(60));
                self.sweep(&PinnedRunner::default(), Instant::now());
                let mut sweeping = self
                    .sweeping
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if !self.holding() {
                    *sweeping = false;
                    return;
                }
            });
        if started.is_err() {
            *sweeping = false;
        }
    }

    /// Runs `agent hold` or `agent release` of this holder for `root`. A
    /// refusal returns the runner's `error`.
    fn mark(
        &self,
        runner: &dyn ProcessRunner,
        root: &Path,
        mark: Mark,
    ) -> Result<(), Option<serde_json::Value>> {
        let Some(program) = self.roots().get(root).and_then(|root| root.program.clone()) else {
            return Err(None);
        };
        let mut args = vec![
            "--config".to_string(),
            root.join("v8project.yaml").display().to_string(),
            "--json-message".to_string(),
            "agent".to_string(),
            match mark {
                Mark::Hold => "hold",
                Mark::Release => "release",
            }
            .to_string(),
        ];
        args.extend(self.holder.args());
        let output = runner.run(&ProcessCommand {
            program,
            args,
            cwd: root.to_path_buf(),
            env: Vec::new(),
            env_remove: Vec::new(),
            capture_limits: Some((
                super::v13_infobase_exports::RUNNER_OUTPUT_LIMIT,
                super::v13_infobase_exports::RUNNER_OUTPUT_LIMIT,
            )),
            timeout: Some(MARK_TIMEOUT),
            cancellation: CancellationToken::new(),
        });
        let envelope: Option<serde_json::Value> = output
            .as_ref()
            .ok()
            .and_then(|output| serde_json::from_str(output.stdout.trim()).ok());
        let done = output.is_ok_and(|output| {
            output.status_success
                && !output.timed_out
                && !output.cancelled
                && !output.stdout_truncated
                && !output.stdout_had_invalid_utf8
        }) && envelope.as_ref().is_some_and(|envelope| {
            let data = &envelope["data"];
            let Some(holders) = data["holders"].as_array() else {
                return false;
            };
            let held = holders
                .iter()
                .any(|holder| holder["pid"] == self.holder.pid);
            envelope["ok"] == true
                && match mark {
                    Mark::Hold => held,
                    // released=false is a success when there was no mark.
                    // disconnected is about the infobase connection, not the mark.
                    Mark::Release => data["released"].is_boolean() && !held,
                }
        });
        if done && mark == Mark::Release {
            if let Some(entry) = self.roots().get_mut(root) {
                entry.held = false;
            }
        }
        if done {
            Ok(())
        } else {
            Err(envelope.map(|mut envelope| envelope["error"].take()))
        }
    }
}

/// A busy agent (environment_unavailable without a layer) may be held later.
fn gives_up(error: &serde_json::Value) -> bool {
    match error["code"].as_str() {
        Some("environment_unavailable") => error.get("layer").is_some(),
        // An answer without a code says nothing final.
        None => false,
        Some(_) => true,
    }
}

/// The working copy whose held agent Unica needed least recently, other than
/// `root` and without editor sessions, when Unica holds more than `keep`
/// agents of other working copies.
fn least_recently_used(
    roots: &HashMap<PathBuf, Root>,
    root: &Path,
    keep: usize,
) -> Option<PathBuf> {
    let others: Vec<(&PathBuf, &Root)> = roots
        .iter()
        .filter(|(path, other)| path.as_path() != root && other.held)
        .collect();
    if others.len() <= keep {
        return None;
    }
    others
        .into_iter()
        .filter(|(_, other)| other.editor_sessions == 0)
        .min_by_key(|(_, other)| other.last_used)
        .map(|(path, _)| path.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use unica_process::runner::ProcessOutput;

    /// The runner of the tests: answers each `agent hold` and `agent release`
    /// with the next envelope and records the working copy and the command.
    #[derive(Default)]
    struct Runner {
        answers: Mutex<Vec<serde_json::Value>>,
        calls: Mutex<Vec<(PathBuf, String, Vec<String>)>>,
    }

    impl Runner {
        fn answering(answers: Vec<serde_json::Value>) -> Self {
            Self {
                answers: Mutex::new(answers),
                calls: Mutex::default(),
            }
        }

        fn calls(&self) -> Vec<(PathBuf, String)> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|(root, mark, _)| (root.clone(), mark.clone()))
                .collect()
        }
    }

    impl ProcessRunner for Runner {
        fn run(&self, command: &ProcessCommand) -> Result<ProcessOutput, String> {
            let mark = command.args[4].clone();
            let hold = mark == "hold";
            self.calls
                .lock()
                .unwrap()
                .push((command.cwd.clone(), mark, command.args.clone()));
            let mut answers = self.answers.lock().unwrap();
            let answer = if answers.is_empty() {
                if hold {
                    serde_json::json!({"ok": true, "data": {"holders": [
                        {"pid": 4242, "started_at": "2026-11-13T08:00:00Z"}
                    ]}})
                } else {
                    serde_json::json!({"ok": true, "data": {
                        "released": true, "disconnected": false, "holders": []
                    }})
                }
            } else {
                answers.remove(0)
            };
            Ok(ProcessOutput {
                status_success: answer["ok"] == true,
                status: String::new(),
                stdout: answer.to_string(),
                stderr: String::new(),
                timed_out: false,
                cancelled: false,
                stdout_truncated: false,
                stderr_truncated: false,
                stdout_had_invalid_utf8: false,
                stderr_had_invalid_utf8: false,
            })
        }
    }

    fn agents() -> LiveAgents {
        LiveAgents::new(Holder {
            pid: 4242,
            started_at: Some("2026-11-13T08:00:00+00:00".to_string()),
        })
    }

    fn root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = normalize_path_identity(dir.path()).unwrap();
        (dir, path)
    }

    fn kept(held_by_unica: bool) -> serde_json::Value {
        serde_json::json!({"reused": true, "kept": true, "holders": 0, "heldByUnica": held_by_unica})
    }

    fn not_kept(reason: &str) -> serde_json::Value {
        serde_json::json!({
            "reused": false, "kept": false, "holders": 0, "heldByUnica": false, "reason": reason
        })
    }

    /// A command of `root` ends: what its answer adds, with the marks done.
    fn command(
        agents: &LiveAgents,
        runner: &Runner,
        root: &Path,
        agent: serde_json::Value,
        now: Instant,
    ) {
        let marks = agents.after_command(root, Path::new("v8-runner"), &agent, now);
        agents.perform(runner, &marks);
    }

    fn held(agents: &LiveAgents, root: &Path) -> bool {
        agents.roots().get(root).is_some_and(|root| root.held)
    }

    /// Unica держит агента, который остался после её команды и которого она
    /// ещё не держит: `agent hold` с процессом демона и временем его старта.
    /// Агента, которого она уже держит или который не остался, не трогает.
    #[test]
    fn a_kept_agent_is_held_once_by_the_daemon() {
        let (_dir, root) = root();
        let agents = agents();
        let runner = Runner::default();
        let now = Instant::now();
        let after = agents.after_command(&root, Path::new("v8-runner"), &kept(false), now);
        assert_eq!(after, vec![(root.clone(), Mark::Hold)]);
        assert!(agents.perform(&runner, &after));
        assert!(held(&agents, &root));
        let calls = runner.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        let (cwd, mark, args) = &calls[0];
        assert_eq!((cwd, mark.as_str()), (&root, "hold"));
        assert_eq!(args[0], "--config");
        assert_eq!(Path::new(&args[1]), root.join("v8project.yaml"));
        assert_eq!(
            &args[2..],
            [
                "--json-message",
                "agent",
                "hold",
                "--holder-pid",
                "4242",
                "--holder-started-at",
                "2026-11-13T08:00:00+00:00"
            ]
        );

        command(&agents, &runner, &root, kept(true), now);
        assert_eq!(runner.calls().len(), 1);
    }

    /// Потеря ответа не снимает отметку. Подтверждённое удаление её снимает.
    #[test]
    fn an_interruption_is_not_a_release() {
        let (_dir, root) = root();
        let agents = agents();
        let runner = Runner::default();
        let now = Instant::now();
        command(&agents, &runner, &root, kept(false), now);
        for reason in ["keeper_failed", "interrupted"] {
            command(&agents, &runner, &root, not_kept(reason), now);
            assert!(held(&agents, &root), "{reason}");
        }
        // Сторож снял агента после команды: удержания больше нет.
        command(&agents, &runner, &root, not_kept("removed"), now);
        assert!(!held(&agents, &root));
    }

    /// Мест у живых агентов два: третью рабочую копию Unica держит, отпустив
    /// давно не нужную, а копию с открытым редактором не отпускает.
    #[test]
    fn a_third_working_copy_takes_the_place_of_the_least_recently_used() {
        let ((_a, a), (_b, b), (_c, c)) = (root(), root(), root());
        let agents = agents();
        let runner = Runner::default();
        let start = Instant::now();
        command(&agents, &runner, &a, kept(false), start);
        command(
            &agents,
            &runner,
            &b,
            kept(false),
            start + Duration::from_secs(1),
        );
        agents.editor_session_opened(&a);
        command(
            &agents,
            &runner,
            &c,
            kept(false),
            start + Duration::from_secs(2),
        );
        assert!(held(&agents, &c));
        assert_eq!(
            runner.calls(),
            vec![
                (a.clone(), "hold".to_string()),
                (b.clone(), "hold".to_string()),
                (b.clone(), "release".to_string()),
                (c.clone(), "hold".to_string()),
            ]
        );
    }

    #[test]
    fn a_failed_release_keeps_its_slot_until_the_runner_confirms_absence() {
        let ((_a, a), (_b, b), (_c, c)) = (root(), root(), root());
        let agents = agents();
        let now = Instant::now();
        let runner = Runner::default();
        command(&agents, &runner, &a, kept(false), now);
        command(&agents, &runner, &b, kept(false), now);
        agents.editor_session_opened(&b);
        let runner = Runner::answering(vec![
            serde_json::json!({"ok": false, "error": {"code": "workspace_busy"}}),
            serde_json::json!({"ok": true, "data": {}}),
            serde_json::json!({"ok": true, "data": {"released": true, "holders": [{"pid": 4242}]}}),
            serde_json::json!({"ok": true, "data": {"released": false, "disconnected": false,
                "holders": [{"pid": 753}, {"until":"2030-01-01T00:00:00Z"}]}}),
        ]);
        for _ in 0..3 {
            command(&agents, &runner, &c, kept(false), now);
            assert!(held(&agents, &a) && held(&agents, &b));
            assert!(!held(&agents, &c));
        }
        command(&agents, &runner, &c, kept(false), now);
        assert!(!held(&agents, &a));
        assert!(held(&agents, &b) && held(&agents, &c));
        assert_eq!(
            runner.calls(),
            vec![
                (a.clone(), "release".to_string()),
                (a.clone(), "release".to_string()),
                (a.clone(), "release".to_string()),
                (a, "release".to_string()),
                (c, "hold".to_string())
            ]
        );
    }

    #[test]
    fn open_editors_keep_their_slots_and_a_hold_requires_our_process() {
        let ((_a, a), (_b, b), (_c, c)) = (root(), root(), root());
        let agents = agents();
        let now = Instant::now();
        let runner = Runner::answering(vec![
            serde_json::json!({"ok": true, "data": {"holders": [{"pid": 753}]}}),
        ]);
        command(&agents, &runner, &a, kept(false), now);
        assert!(!held(&agents, &a));
        for path in [&a, &b] {
            agents.editor_session_opened(path);
            command(&agents, &runner, path, kept(false), now);
            assert!(held(&agents, path));
        }
        command(&agents, &runner, &c, kept(false), now);
        assert!(!held(&agents, &c));
        assert_eq!(runner.calls().len(), 3);
    }

    /// При временном отказе повторяем hold на следующей команде.
    #[test]
    fn a_refused_hold_is_retried_unless_the_runner_refused_it() {
        let (_dir, root) = root();
        let agents = agents();
        let now = Instant::now();
        let refused = |error: serde_json::Value| serde_json::json!({"ok": false, "error": error});
        let runner = Runner::answering(vec![
            serde_json::json!({"ok": false}),
            refused(serde_json::json!({"code": "environment_unavailable"})),
            refused(serde_json::json!({"code": "environment_unavailable", "layer": "agent_start"})),
        ]);
        for _ in 0..5 {
            command(&agents, &runner, &root, kept(false), now);
            assert!(!held(&agents, &root));
        }
        assert_eq!(runner.calls().len(), 3);
    }

    /// Простой без команд и без редактора отпускает агента; открытый редактор
    /// держит его, а закрытие последней сессии редактора отпускает. Начатая
    /// команда — не простой.
    #[test]
    fn idleness_and_the_last_editor_session_let_the_agent_go() {
        let ((_a, a), (_b, b)) = (root(), root());
        let agents = agents();
        let runner = Runner::default();
        let start = Instant::now();
        command(&agents, &runner, &a, kept(false), start);
        command(&agents, &runner, &b, kept(false), start);
        agents.editor_session_opened(&b);
        agents.editor_session_opened(&b);
        assert!(agents.sweep(&runner, start + IDLE - Duration::from_secs(1)));
        assert_eq!(runner.calls().len(), 2);
        // A command of `a` started and is still running.
        agents.touch(&a, start + IDLE - Duration::from_secs(1));
        assert!(agents.sweep(&runner, start + IDLE));
        assert_eq!(runner.calls().len(), 2);
        assert!(agents.sweep(&runner, start + IDLE * 2));
        assert_eq!(
            runner.calls().last(),
            Some(&(a.clone(), "release".to_string()))
        );
        assert_eq!(agents.editor_session_closed(&b), None);
        assert_eq!(agents.editor_session_closed(&b), Some(b.clone()));
        agents.release(&runner, &b);
        assert!(!agents.sweep(&runner, start + IDLE * 2));
        assert_eq!(
            runner.calls().last(),
            Some(&(b.clone(), "release".to_string()))
        );
    }
}
