mod connections;
mod lsp;
pub use crate::task_observation::{TaskObservation, TaskObservationStage, TaskObservationTimer};
pub use connections::V5DaemonClient;
pub use lsp::V5LspExchangeError;

use super::identity::{CoreIdentity, DaemonStateDirectory, RetainedV5EndpointRecord};
use super::protocol_v5::{
    decode_v5_server_response, read_bounded_v5_probe_response_frame_before, V5ClientRequest,
    V5DaemonErrorCode, V5EndpointRecord, V5HandshakeServerResponse, V5InvocationRequest,
    V5ProbeResponseKind, V5ProbeServerResponse, V5ServerResponse,
};
use std::fmt;
#[cfg(any(test, feature = "receipt-ledger-test-support"))]
use std::io::Write;
use std::io::{self, BufReader};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use unica_execution::invocation::{RESPONSE_SERIALIZATION_MARGIN, TASK_RECONCILIATION_BUDGET};
use unica_execution::receipt_ledger::{ReceiptKey, TerminalDigest};
use unica_execution::receipt_runtime::response::V5DaemonTaskSnapshot;
use unica_execution_contract::invocation::TaskId;
use unica_process::ManagedStartupChild;
use uuid::Uuid;

// resource-limit: daemon.client-connect-timeout
// class: deadline
// unit: ms
// scope: connection
// value: 5000
// resource: Срок ping и ожидания ответа демона v5 на прочие запросы; подключение внутри вызова ограничено сроком вызова, подъём без вызова — daemon.startup-readiness-timeout.
// status: unproven
// origin: коммит 4ed8661c6 (feat(v13): wire hidden receipt ledger shell)
// problem: неизвестно
// on-reach: ошибка «protocol-v5 deadline expired during …»; при сбое ping сессия владельца отравляется
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest socket wait of an interruptible observation read between checks
/// of its stop flag.
// resource-limit: daemon.observation-interrupt-poll
// class: step
// unit: ms
// scope: connection
// value: 25
// resource: Наибольшее ожидание сокета прерываемым чтением наблюдения между проверками флага остановки.
// status: unproven
// origin: неизвестно
// problem: Прерываемое наблюдение должно замечать остановку, не дожидаясь срока всего чтения.
// on-reach: чтение продолжается следующим окном после проверки флага остановки
const OBSERVATION_INTERRUPT_POLL: Duration = Duration::from_millis(25);
// resource-limit: daemon.client-response-safety-timeout
// class: deadline
// unit: ms
// scope: connection
// value: 10000
// resource: Внутренний потолок ожидания frontend одного ответа демона.
// status: unproven
// origin: коммит 136db4642 (feat(daemon): add ReceiptLedger cancellation slice)
// problem: неизвестно
// on-reach: чтение ответа обрывается ошибкой срока, сессия владельца отравляется и больше не используется
// decision: закреплено правилом
// decision-source: arch/rules/runtime/daemon-response-time.md
const OWNER_RESPONSE_SAFETY_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a frontend that no call waits on (an editor client, the start of
/// an MCP server) gives the daemon to come up: spawn included.
// resource-limit: daemon.startup-readiness-timeout
// class: deadline
// unit: ms
// scope: connection
// value: 30000
// resource: Срок подъёма демона v5 frontend-ом без ожидающего вызова: поиск, блокировка запуска, запуск, готовность и рукопожатие.
// status: unproven
// origin: #2969
// problem: Под нагрузкой (две сборки на восьми ядрах) запуск отладочного демона не укладывался в 5 с срока подключения, и клиент дизайнера не поднимался вовсе.
// on-reach: ошибка «the Unica daemon did not become ready within … s (<стадия>), most likely because the machine is busy; start again»
// issue: #2969
// evidence: Замер 13.11.2026, Windows 11, 8 логических ядер, от вызова connect_or_spawn до ответа ready (по 10 подъёмов, медиана / максимум): почти простой (загрузка ЦП 15–53 %) — отладочная сборка 0,73 / 0,86 с, сборка разработки d86dbe76 0,54 / 0,58 с; две проверки перед ready других сессий — 1,42 / 1,75 и 1,08 / 1,55 с; два прогона тестов unica-daemon — 1,63 / 2,11 и 1,72 / 2,69 с; сборка плюс прогон тестов — 3,56 / 4,87 и 1,71 / 2,57 с. Срок 30 с — около шести худших замеров: он сдерживает только зависший запуск, а упавший демон отвечает сразу.
const STARTUP_READINESS_TIMEOUT: Duration = Duration::from_millis(30000);
// resource-limit: daemon.startup-cleanup-timeout
// class: deadline
// unit: ms
// scope: process
// value: 2000
// resource: Резерв срока на остановку и уборку дочернего демона при неудачном запуске (не больше трети оставшегося бюджета).
// status: unproven
// origin: коммит 38512f013 (feat(daemon): add one versioned user executor)
// problem: неизвестно
// on-reach: уборка прекращается, диагностика запуска дополняется ошибкой уборки
const STARTUP_CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);
// resource-limit: daemon.spawn-readiness-retry
// class: retry
// unit: ms
// scope: process
// value: 20
// resource: Пауза между проверками готовности только что запущенного демона.
// status: unproven
// origin: коммит 4ed8661c6 (feat(v13): wire hidden receipt ledger shell)
// problem: неизвестно
// on-reach: проверки повторяются до срока готовности запуска; по его истечении запуск завершается ошибкой
const RETRY_INTERVAL: Duration = Duration::from_millis(20);

/// Protocol-v5 process client: one authenticated owner session over the
/// loopback endpoint of the exact production-v5 daemon.
///
/// The frontend keeps one anchor session for its lifetime and opens a peer
/// session per invocation or Task operation; every exchange carries one
/// absolute deadline and a malformed or truncated response poisons the session
/// it arrived on.
pub struct V5DaemonProcessOwner {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
    record: V5EndpointRecord,
    poisoned: bool,
    /// Present once an observation interrupt handle exists: reads then poll
    /// this flag between short socket waits.
    observation_stop: Option<Arc<AtomicBool>>,
}

/// Stops the blocked observation read of one peer connection and nothing
/// else: no cancellation reaches the task or the producer being observed.
///
/// Shutting the socket down wakes a blocked read on Linux and macOS, but
/// Windows leaves a pending `recv` blocked until data arrives. The flag
/// covers that case: the owner rechecks it after every bounded socket wait.
pub struct V5ObservationInterrupt {
    stream: TcpStream,
    stop: Arc<AtomicBool>,
}

impl V5ObservationInterrupt {
    pub fn interrupt(&self) -> io::Result<()> {
        self.stop.store(true, Ordering::Release);
        match self.stream.shutdown(std::net::Shutdown::Both) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotConnected => Ok(()),
            Err(error) => Err(error),
        }
    }
}

/// Why an exchange produced no strict response, phrased by its consequence for
/// the durable receipt: a request that was never written cannot have been
/// reserved by the daemon, a lost response may hide a reserved receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum V5TransportError {
    SessionPoisoned,
    RequestNotSent(String),
    /// The serialized frame, newline included, exceeds the daemon request
    /// bound. Like `RequestNotSent`, no byte was written; unlike it, the same
    /// call will never fit.
    RequestTooLarge {
        frame_bytes: usize,
        limit_bytes: usize,
    },
    ResponseLost(String),
    /// No connection stood before the deadline of the call: the daemon may be
    /// alive and busy. No frame was written, and the same call may be
    /// repeated as is.
    NotConnectedInTime(String),
}

impl fmt::Display for V5TransportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SessionPoisoned => formatter.write_str("protocol-v5 owner session is poisoned"),
            Self::RequestNotSent(error)
            | Self::ResponseLost(error)
            | Self::NotConnectedInTime(error) => formatter.write_str(error),
            Self::RequestTooLarge {
                frame_bytes,
                limit_bytes,
            } => write!(
                formatter,
                "protocol-v5 request frame is {frame_bytes} bytes, above the \
                 {limit_bytes}-byte daemon request limit"
            ),
        }
    }
}

/// Outcome classes of one Task operation, closed the same way as the v3
/// exchange so the interface keeps one refusal mapping.
///
/// `Transport` covers a connection that never formed, broke before a complete
/// frame arrived, or crossed the operation cutoff: an expired cutoff wins over
/// whatever the frame contained. `MalformedResponse` is a complete frame read
/// within the cutoff that does not decode under the strict protocol, for
/// example a `completed` status without its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V5TaskExchangeError {
    Protocol(V5DaemonErrorCode),
    /// A local Result miss bound to the same peer that completed the handshake.
    TaskNotFoundAtInstance([u8; 16]),
    Transport(TaskObservation),
    SessionPoisoned,
    UnexpectedResponse,
    MalformedResponse,
}

/// Why one exchange produced no response, before the caller folds it into its
/// own consequence: a receipt exchange treats a malformed frame as a lost
/// response, a Task exchange reports it as a protocol violation.
#[derive(Debug, Clone, PartialEq, Eq)]
enum V5ExchangeFailure {
    Transport {
        error: V5TransportError,
        stage: TaskObservationStage,
        at: Instant,
    },
    MalformedResponse,
}

#[cfg(feature = "receipt-ledger-test-support")]
pub enum V5RawHandshake {
    Ready {
        owner: V5DaemonProcessOwner,
        client_hello_frame: Vec<u8>,
        server_ready_frame: Vec<u8>,
    },
    Rejected {
        client_hello_frame: Vec<u8>,
        server_response_frame: Vec<u8>,
        code: V5DaemonErrorCode,
    },
}

struct StartupEndpointObservation {
    expected_pid: u32,
    record: Option<RetainedV5EndpointRecord>,
}

impl StartupEndpointObservation {
    fn new(expected_pid: u32) -> Self {
        Self {
            expected_pid,
            record: None,
        }
    }

    fn observe(&mut self, record: RetainedV5EndpointRecord) -> bool {
        if record.record.pid() != self.expected_pid {
            return false;
        }
        if let Some(observed) = self.record.as_ref() {
            return observed.same_publication(&record);
        }
        self.record = Some(record);
        true
    }

    fn cleanup(&self, state: &DaemonStateDirectory) -> Result<bool, String> {
        let Some(record) = self.record.as_ref() else {
            return Ok(false);
        };
        state.remove_v5_endpoint_if_owned(record)
    }
}

trait V5StartupChildControl {
    fn detach(&mut self, deadline: Instant) -> Result<(), String>;
    fn terminate_bounded(&mut self, wait_limit: Duration) -> Result<(), String>;
}

impl V5StartupChildControl for ManagedStartupChild {
    fn detach(&mut self, deadline: Instant) -> Result<(), String> {
        ManagedStartupChild::detach_before(self, deadline)
    }

    fn terminate_bounded(&mut self, wait_limit: Duration) -> Result<(), String> {
        ManagedStartupChild::terminate_bounded(self, wait_limit)
    }
}

fn finish_ready_startup<C: V5StartupChildControl>(
    owner: V5DaemonProcessOwner,
    child: &mut C,
    state: &DaemonStateDirectory,
    endpoint: &StartupEndpointObservation,
    deadline: Instant,
) -> Result<V5DaemonProcessOwner, String> {
    match child.detach(deadline) {
        Ok(()) => Ok(owner),
        Err(error) => {
            let termination = child.terminate_bounded(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(STARTUP_CLEANUP_TIMEOUT),
            );
            let endpoint_cleanup = if termination.is_ok() {
                endpoint.cleanup(state)
            } else {
                Ok(false)
            };
            let mut diagnostic =
                format!("protocol-v5 daemon became ready but ownership detach failed: {error}");
            if let Err(cleanup) = termination {
                diagnostic.push_str(&format!(
                    "; protocol-v5 daemon startup cleanup failed: {cleanup}"
                ));
            }
            if let Err(cleanup) = endpoint_cleanup {
                diagnostic.push_str(&format!("; protocol-v5 endpoint cleanup failed: {cleanup}"));
            }
            Err(diagnostic)
        }
    }
}

enum ConnectionFailure {
    Unavailable(String),
    Rejected(String),
    /// The deadline passed at this stage: the daemon may be alive and busy.
    OutOfTime(&'static str),
}

impl ConnectionFailure {
    /// An I/O failure of `stage`. Every socket wait of a connection is bounded
    /// by its deadline, so a timed-out wait is the deadline passing at
    /// `deadline_stage`, not an unavailable daemon.
    fn io(stage: &str, deadline_stage: &'static str, error: io::Error) -> Self {
        let message = format!("{stage}: {error}");
        match error.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Self::OutOfTime(deadline_stage),
            io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::NotConnected => Self::Unavailable(message),
            _ => Self::Rejected(message),
        }
    }
}

impl From<String> for ConnectionFailure {
    fn from(message: String) -> Self {
        Self::Rejected(message)
    }
}

/// Why no connection to the daemon stood. Running out of time is not a
/// refusal: the daemon may be alive and busy, and nothing of a call reached
/// it, so the call may be repeated as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum V5ConnectFailure {
    /// The deadline passed at `stage`; `note` carries cleanup failures.
    NotInTime { stage: &'static str, note: String },
    /// The daemon, its state or its start refused the connection.
    Refused(String),
}

impl V5ConnectFailure {
    fn not_in_time(stage: &'static str) -> Self {
        Self::NotInTime {
            stage,
            note: String::new(),
        }
    }

    fn with_note(mut self, note: String) -> Self {
        match &mut self {
            Self::NotInTime { note: notes, .. } | Self::Refused(notes) => notes.push_str(&note),
        }
        self
    }

    /// The answer of a frontend that no call waits on and that gave the
    /// daemon `budget` to come up.
    pub fn startup_message(&self, budget: Duration) -> String {
        match self {
            Self::NotInTime { stage, note } => format!(
                "the Unica daemon did not become ready within {} s ({stage}), most likely because \
                 the machine is busy; start again{note}",
                budget.as_secs()
            ),
            Self::Refused(message) => message.clone(),
        }
    }
}

impl fmt::Display for V5ConnectFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInTime { stage, note } => write!(
                formatter,
                "the Unica daemon did not answer in time ({stage}), most likely because the \
                 machine is busy{note}"
            ),
            Self::Refused(message) => formatter.write_str(message),
        }
    }
}

impl From<String> for V5ConnectFailure {
    fn from(message: String) -> Self {
        Self::Refused(message)
    }
}

impl From<&str> for V5ConnectFailure {
    fn from(message: &str) -> Self {
        Self::Refused(message.to_string())
    }
}

impl From<ConnectionFailure> for V5ConnectFailure {
    fn from(failure: ConnectionFailure) -> Self {
        match failure {
            ConnectionFailure::OutOfTime(stage) => Self::not_in_time(stage),
            ConnectionFailure::Unavailable(message) | ConnectionFailure::Rejected(message) => {
                Self::Refused(message)
            }
        }
    }
}

fn in_time(deadline: Instant, stage: &'static str) -> Result<Duration, V5ConnectFailure> {
    remaining(deadline, stage).map_err(|_| V5ConnectFailure::not_in_time(stage))
}

/// Whether a daemon of this build is alive: it holds the receipt authority of
/// the state for its whole lifetime. Asked only under the spawn lock, as
/// state collection does, so the probe never takes the authority from a
/// daemon that is starting.
fn daemon_alive(state: &DaemonStateDirectory) -> Result<bool, String> {
    Ok(
        unica_execution::receipt_runtime::authority::ReceiptAuthorityLock::try_acquire(state)?
            .is_none(),
    )
}

/// What a spawned daemon that missed readiness had done: the reason a host
/// shows when the start ran out of time.
fn readiness_progress(
    pid: u32,
    waited: Duration,
    endpoint_published: bool,
    state: &DaemonStateDirectory,
) -> String {
    let progress = if endpoint_published {
        "published its endpoint but did not answer the handshake"
    } else {
        "had not published its endpoint"
    };
    format!(
        "; spawned daemon {pid} was still running after {:.1} s and {progress}; \
         state directory: {}",
        waited.as_secs_f64(),
        state.path().display()
    )
}

/// The exit of a spawned daemon before readiness, with the reason it
/// recorded for the persisted state it refused and that state's directory.
fn exited_before_readiness(
    state: &DaemonStateDirectory,
    pid: u32,
    status: impl std::fmt::Display,
) -> String {
    let exited = format!("spawned protocol-v5 daemon {pid} exited before readiness with {status}");
    match state.read_startup_failure(pid) {
        Some(reason) => format!(
            "{exited}; daemon refused to start: {reason}; state directory: {}",
            state.path().display()
        ),
        None => exited,
    }
}

impl V5DaemonProcessOwner {
    /// Connect to the exact production-v5 daemon under `state_root`, spawning
    /// the same binary in `--daemon` mode when no live endpoint answers. No
    /// call waits on this connection: the daemon gets
    /// [`STARTUP_READINESS_TIMEOUT`] to come up.
    pub fn connect_or_spawn(
        state_root: &Path,
        core_identity: CoreIdentity,
        executable: PathBuf,
        idle_grace: Duration,
    ) -> Result<Self, String> {
        let deadline = Instant::now() + STARTUP_READINESS_TIMEOUT;
        Self::connect_or_spawn_before(state_root, core_identity, executable, idle_grace, deadline)
            .map_err(|failure| failure.startup_message(STARTUP_READINESS_TIMEOUT))
    }

    /// Discovery runs under the spawn lock of the state. A recorded endpoint
    /// of a live daemon of this build answers in the whole remaining time: a
    /// second daemon could not start beside it (the receipt authority is
    /// exclusive), so a slow answer is waited for, and the deadline passing
    /// is named as such. A daemon starts only when none of this build lives.
    pub fn connect_or_spawn_before(
        state_root: &Path,
        core_identity: CoreIdentity,
        executable: PathBuf,
        idle_grace: Duration,
        deadline: Instant,
    ) -> Result<Self, V5ConnectFailure> {
        in_time(deadline, "discovery")?;
        if core_identity != CoreIdentity::production_v5() {
            return Err(
                "protocol-v5 client requires the exact production-v5 identity"
                    .to_string()
                    .into(),
            );
        }
        let state = DaemonStateDirectory::open(state_root, &core_identity)?;
        in_time(deadline, "spawn lock")?;
        // Another frontend may be starting the daemon: its start takes as long
        // as ours would, so the lock is awaited for the whole deadline.
        let _spawn_lock = match state.acquire_spawn_lock_before(deadline) {
            Ok(lock) => lock,
            // The lock is the operating system's and ends with its holder, so
            // a lock file left on disk never holds it: a live process does.
            Err(_) if Instant::now() >= deadline => {
                return Err(
                    V5ConnectFailure::not_in_time("spawn lock").with_note(format!(
                        "; another live process was starting this build's daemon and held its \
                     spawn lock until the deadline; state directory: {}",
                        state.path().display()
                    )),
                )
            }
            Err(error) => return Err(error.into()),
        };
        if let Some(record) = state.read_v5_endpoint_record()? {
            if record.core_identity() != &core_identity {
                return Err("protocol-v5 endpoint belongs to a foreign core identity"
                    .to_string()
                    .into());
            }
            if daemon_alive(&state)? {
                match Self::connect_classified_before(record, deadline) {
                    Ok(owner) => return Ok(owner),
                    // The daemon is going away: its listener is closed while
                    // the process still ends. A new one starts after it.
                    Err(ConnectionFailure::Unavailable(_)) => {}
                    Err(failure) => return Err(failure.into()),
                }
            }
        }

        // Proving the build reads the executable; spend that before the
        // readiness window is measured, not out of it.
        super::identity::verify_executable_build(&executable, &core_identity)?;
        // Readiness and failure cleanup share the caller's deadline. Reserve
        // part of even a short recovery window instead of adding a new grace.
        let startup_budget = in_time(deadline, "spawn")?;
        let cleanup_reserve = (startup_budget / 3).min(STARTUP_CLEANUP_TIMEOUT);
        let readiness_deadline = deadline - cleanup_reserve;
        // Under the spawn lock no other frontend starts a daemon here: a reason
        // left by an earlier process must not be reported for this child.
        let _ = state.remove_startup_failure();
        if let Some(child) = unica_bootstrap::BootstrapDaemonChild::spawn_if_supervised(
            state_root,
            core_identity.as_str(),
            idle_grace,
            readiness_deadline,
            deadline,
        )
        .map_err(|error| format!("failed to start with the Windows daemon owner: {error}"))?
        {
            return Self::await_bootstrap_startup(
                child,
                &state,
                &core_identity,
                readiness_deadline,
                deadline,
            );
        }
        let command = crate::process_command::daemon_process_command(
            &executable,
            state_root,
            &core_identity,
            idle_grace,
        );
        let mut child = ManagedStartupChild::spawn_configured_before(command, deadline)
            .map_err(|error| format!("failed to spawn protocol-v5 daemon: {error}"))?;
        Self::await_startup_before(
            &mut child,
            &state,
            &core_identity,
            readiness_deadline,
            deadline,
        )
    }

    fn await_bootstrap_startup(
        mut child: unica_bootstrap::BootstrapDaemonChild,
        state: &DaemonStateDirectory,
        core_identity: &CoreIdentity,
        readiness_deadline: Instant,
        deadline: Instant,
    ) -> Result<Self, V5ConnectFailure> {
        use unica_bootstrap::{BootstrapDaemonCommit, BootstrapDaemonStatus};
        let pid = child.id();
        let private_result = (|| {
            loop {
                match child.status(readiness_deadline).map_err(|error| {
                    if error.kind() == io::ErrorKind::TimedOut {
                        V5ConnectFailure::not_in_time("private spawn readiness")
                    } else {
                        V5ConnectFailure::from(error.to_string())
                    }
                })? {
                    BootstrapDaemonStatus::Ready => break,
                    BootstrapDaemonStatus::Exited(status) => {
                        return Err(exited_before_readiness(state, pid, status).into());
                    }
                    BootstrapDaemonStatus::Pending => {
                        let remaining = in_time(readiness_deadline, "private spawn readiness")?;
                        std::thread::sleep(RETRY_INTERVAL.min(remaining));
                    }
                }
            }
            child
                .commit(deadline)
                .map_err(|error| error.to_string().into())
        })();
        let commit = match private_result {
            Ok(commit) => commit,
            Err(error) => {
                // A known failure is still private. Only the broker can
                // abort the retained process for this startup.
                let cleanup_budget = deadline
                    .saturating_duration_since(Instant::now())
                    .min(STARTUP_CLEANUP_TIMEOUT);
                return Err(match child.abort(Instant::now() + cleanup_budget) {
                    Ok(()) => error,
                    Err(cleanup) => error.with_note(format!(
                        "; protocol-v5 daemon startup cleanup failed: {cleanup}"
                    )),
                });
            }
        };

        // A lost commit acknowledgement can outlive the broker itself. Only
        // the retained child and its authenticated endpoint can prove this
        // earlier startup committed. An unknown outcome authorizes no cleanup.
        let stage = match commit {
            BootstrapDaemonCommit::Committed => "committed daemon handshake",
            BootstrapDaemonCommit::Unknown => "indeterminate daemon handoff",
        };
        loop {
            let remaining = in_time(deadline, stage)?;
            if !child.daemon_is_alive() {
                return Err(format!("the exact daemon exited during {stage}").into());
            }
            if let Some(record) = state.read_v5_endpoint_record()? {
                if record.core_identity() != core_identity {
                    return Err("protocol-v5 endpoint belongs to a foreign core identity".into());
                }
                if record.pid() == pid {
                    match Self::connect_classified_before(record, deadline) {
                        Ok(owner) if child.daemon_is_alive() => return Ok(owner),
                        Ok(_) => {
                            return Err(format!("the exact daemon exited during {stage}").into())
                        }
                        Err(ConnectionFailure::Unavailable(_)) => {}
                        Err(failure) => return Err(failure.into()),
                    }
                }
            }
            std::thread::sleep(RETRY_INTERVAL.min(remaining));
        }
    }

    fn await_startup_before(
        child: &mut ManagedStartupChild,
        state: &DaemonStateDirectory,
        core_identity: &CoreIdentity,
        readiness_deadline: Instant,
        deadline: Instant,
    ) -> Result<Self, V5ConnectFailure> {
        let started = Instant::now();
        let expected_pid = child.id();
        let mut endpoint = StartupEndpointObservation::new(expected_pid);

        let readiness: Result<Self, V5ConnectFailure> = loop {
            if let Err(error) = in_time(readiness_deadline, "spawn readiness") {
                break Err(error);
            }
            let child_status = match child.try_wait_status() {
                Ok(status) => status,
                Err(error) => break Err(error.into()),
            };
            if let Some(status) = child_status {
                break Err(exited_before_readiness(state, expected_pid, status).into());
            }
            let record = match state.read_v5_endpoint_record_retained() {
                Ok(record) => record,
                Err(error) => break Err(error.into()),
            };
            if let Some(record) = record {
                if record.record.core_identity() != core_identity {
                    break Err("protocol-v5 endpoint belongs to a foreign core identity"
                        .to_string()
                        .into());
                }
                if record.record.pid() == expected_pid {
                    let child_status = match child.try_wait_status() {
                        Ok(status) => status,
                        Err(error) => break Err(error.into()),
                    };
                    if let Some(status) = child_status {
                        break Err(exited_before_readiness(state, expected_pid, status).into());
                    }
                    let connection_record = record.record.clone();
                    if endpoint.observe(record) {
                        match Self::connect_classified_before(connection_record, readiness_deadline)
                        {
                            Ok(owner) => break Ok(owner),
                            Err(ConnectionFailure::Rejected(message)) => break Err(message.into()),
                            // Not ready yet, or the readiness window ran out:
                            // the next check names it.
                            Err(ConnectionFailure::Unavailable(_))
                            | Err(ConnectionFailure::OutOfTime(_)) => {}
                        }
                    }
                }
            }
            let retry_budget = match in_time(readiness_deadline, "spawn readiness") {
                Ok(remaining) => remaining,
                Err(error) => break Err(error),
            };
            std::thread::sleep(RETRY_INTERVAL.min(retry_budget));
        };

        match readiness {
            Ok(owner) => {
                finish_ready_startup(owner, child, state, &endpoint, deadline).map_err(Into::into)
            }
            Err(error) => {
                let mut note = String::new();
                if matches!(error, V5ConnectFailure::NotInTime { .. }) {
                    note.push_str(&readiness_progress(
                        expected_pid,
                        started.elapsed(),
                        endpoint.record.is_some(),
                        state,
                    ));
                }
                let cleanup = child.terminate_bounded(
                    deadline
                        .saturating_duration_since(Instant::now())
                        .min(STARTUP_CLEANUP_TIMEOUT),
                );
                let endpoint_cleanup = if cleanup.is_ok() {
                    endpoint.cleanup(state)
                } else {
                    Ok(false)
                };
                if let Err(cleanup) = cleanup {
                    note.push_str(&format!(
                        "; protocol-v5 daemon startup cleanup failed: {cleanup}"
                    ));
                }
                if let Err(cleanup) = endpoint_cleanup {
                    note.push_str(&format!("; protocol-v5 endpoint cleanup failed: {cleanup}"));
                }
                Err(error.with_note(note))
            }
        }
    }

    /// Open one more authenticated session on an already published endpoint.
    /// Each session carries its own owner lease, so a slow direct response on
    /// one peer never serializes another call behind it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn connect_peer_before(&self, deadline: Instant) -> Result<Self, V5TransportError> {
        Self::connect_before(self.record.clone(), deadline)
            .map_err(V5TransportError::RequestNotSent)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn core_identity(&self) -> &CoreIdentity {
        self.record.core_identity()
    }

    pub fn connect_before(record: V5EndpointRecord, deadline: Instant) -> Result<Self, String> {
        Self::connect_classified_before(record, deadline)
            .map_err(|failure| V5ConnectFailure::from(failure).to_string())
    }

    fn connect_classified_before(
        record: V5EndpointRecord,
        deadline: Instant,
    ) -> Result<Self, ConnectionFailure> {
        Self::connect_classified(record, Some(deadline))
    }

    fn connect_classified(
        record: V5EndpointRecord,
        deadline: Option<Instant>,
    ) -> Result<Self, ConnectionFailure> {
        let address = record.loopback_addr()?;
        let stream = match deadline {
            Some(deadline) => TcpStream::connect_timeout(
                &address.into(),
                remaining(deadline, "connect")
                    .map_err(|_| ConnectionFailure::OutOfTime("connect"))?,
            ),
            None => TcpStream::connect(address),
        }
        .map_err(|error| ConnectionFailure::io("connect protocol-v5 daemon", "connect", error))?;
        stream
            .set_nonblocking(false)
            .map_err(|error| format!("configure protocol-v5 client stream: {error}"))?;
        let reader_stream = stream
            .try_clone()
            .map_err(|error| format!("clone protocol-v5 client stream: {error}"))?;
        let mut owner = Self {
            writer: stream,
            reader: BufReader::new(reader_stream),
            record,
            poisoned: false,
            observation_stop: None,
        };
        let hello = V5ClientRequest::Hello {
            protocol_version: super::protocol_v5::DAEMON_PROTOCOL_VERSION,
            token: owner.record.token().to_string(),
            core_identity: owner.record.core_identity().clone(),
            owner_lease: Uuid::new_v4().to_string(),
        };
        owner
            .write_typed_with_deadline(&hello, deadline, "handshake request")
            .map_err(|error| error.to_string())
            .map_err(ConnectionFailure::Unavailable)?;
        let frame = read_bounded_v5_probe_response_frame_before(&mut owner.reader, |reader| {
            let budget = deadline
                .map(|deadline| remaining(deadline, "handshake response"))
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::TimedOut, error))?;
            reader.get_ref().set_read_timeout(budget)
        })
        .map_err(|error| {
            ConnectionFailure::io("read protocol-v5 handshake", "handshake response", error)
        })?;
        if let Some(deadline) = deadline {
            remaining(deadline, "handshake response")
                .map_err(|_| ConnectionFailure::OutOfTime("handshake response"))?;
        }
        let ready: V5HandshakeServerResponse = serde_json::from_slice(&frame)
            .map_err(|_| "protocol-v5 handshake response is not strict JSON".to_string())?;
        if !ready.matches_record(&owner.record) {
            return Err("protocol-v5 handshake response does not match endpoint"
                .to_string()
                .into());
        }
        if let Some(deadline) = deadline {
            remaining(deadline, "handshake decode")
                .map_err(|_| ConnectionFailure::OutOfTime("handshake decode"))?;
        }
        Ok(owner)
    }

    pub fn control_endpoint(&self) -> V5EndpointRecord {
        self.record.clone()
    }

    pub fn bind_task_result_miss(&self, error: V5TaskExchangeError) -> V5TaskExchangeError {
        if error != V5TaskExchangeError::Protocol(V5DaemonErrorCode::TaskNotFound) {
            return error;
        }
        match uuid::Uuid::parse_str(self.record.instance_id()) {
            Ok(instance) => V5TaskExchangeError::TaskNotFoundAtInstance(instance.into_bytes()),
            Err(_) => V5TaskExchangeError::MalformedResponse,
        }
    }

    /// Manual control follows the original endpoint and exact key. It never
    /// starts a replacement daemon or borrows an invocation's spent cutoff.
    pub fn cancel_at_endpoint(
        record: V5EndpointRecord,
        receipt_key: ReceiptKey,
    ) -> Result<V5ServerResponse, V5TransportError> {
        let mut owner = Self::connect_classified(record, None).map_err(|error| {
            V5TransportError::RequestNotSent(V5ConnectFailure::from(error).to_string())
        })?;
        owner.exchange_typed_with_deadline(
            V5ClientRequest::CancelInvocation { receipt_key },
            "manual cancel invocation",
            None,
        )
    }

    #[cfg(feature = "receipt-ledger-test-support")]
    pub fn connect_existing_raw_for_test(
        record: V5EndpointRecord,
        protocol_version: u32,
        core_identity: CoreIdentity,
        owner_lease: String,
        deadline: Instant,
    ) -> Result<V5RawHandshake, String> {
        let address = record.loopback_addr()?;
        let stream = TcpStream::connect_timeout(&address.into(), remaining(deadline, "connect")?)
            .map_err(|error| format!("connect protocol-v5 daemon: {error}"))?;
        stream
            .set_nonblocking(false)
            .map_err(|error| format!("configure protocol-v5 client stream: {error}"))?;
        let reader_stream = stream
            .try_clone()
            .map_err(|error| format!("clone protocol-v5 client stream: {error}"))?;
        let mut owner = Self {
            writer: stream,
            reader: BufReader::new(reader_stream),
            record,
            poisoned: false,
            observation_stop: None,
        };
        let hello = V5ClientRequest::Hello {
            protocol_version,
            token: owner.record.token().to_string(),
            core_identity,
            owner_lease,
        };
        let mut client_hello_frame =
            serde_json::to_vec(&hello).map_err(|_| "serialize protocol-v5 handshake request")?;
        client_hello_frame.push(b'\n');
        owner.write_raw_before(&client_hello_frame, true, deadline, "handshake request")?;
        let server_response_frame = owner.read_before(deadline, "handshake response")?;
        match serde_json::from_slice::<V5HandshakeServerResponse>(&server_response_frame) {
            Ok(ready) => {
                if !ready.matches_record(&owner.record) {
                    return Err(
                        "protocol-v5 handshake response does not match endpoint".to_string()
                    );
                }
                Ok(V5RawHandshake::Ready {
                    owner,
                    client_hello_frame,
                    server_ready_frame: server_response_frame,
                })
            }
            Err(_) => {
                let response: V5ProbeServerResponse =
                    serde_json::from_slice(&server_response_frame).map_err(|_| {
                        "protocol-v5 handshake response is not strict JSON".to_string()
                    })?;
                let Some(code) = response.error_code() else {
                    return Err(
                        "protocol-v5 handshake rejection returned a non-error response".to_string(),
                    );
                };
                drop(owner);
                Ok(V5RawHandshake::Rejected {
                    client_hello_frame,
                    server_response_frame,
                    code,
                })
            }
        }
    }

    pub fn daemon_pid(&self) -> u32 {
        self.record.pid()
    }

    pub fn ping(&mut self) -> Result<(), String> {
        if self.poisoned {
            return Err("protocol-v5 owner session is poisoned".to_string());
        }
        let deadline = Instant::now()
            .checked_add(CONNECT_TIMEOUT)
            .ok_or_else(|| "protocol-v5 ping deadline overflow".to_string())?;
        if let Err(error) = self.write_before(&V5ClientRequest::Ping {}, deadline, "ping request") {
            self.poison();
            return Err(error);
        }
        let frame = match self.read_before(deadline, "ping response") {
            Ok(frame) => frame,
            Err(error) => {
                self.poison();
                return Err(error);
            }
        };
        let response: V5ProbeServerResponse = match serde_json::from_slice(&frame) {
            Ok(response) => response,
            Err(_) => {
                self.poison();
                return Err("protocol-v5 ping response is not strict JSON".to_string());
            }
        };
        if response.kind() != V5ProbeResponseKind::Pong {
            self.poison();
            return Err("protocol-v5 ping returned an unexpected response".to_string());
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub fn submit_invocation(
        &mut self,
        invocation: V5InvocationRequest,
    ) -> Result<V5ServerResponse, String> {
        self.exchange(
            V5ClientRequest::SubmitInvocation { invocation },
            "submit invocation",
        )
    }

    pub fn submit_invocation_before(
        &mut self,
        invocation: V5InvocationRequest,
        deadline: Instant,
    ) -> Result<V5ServerResponse, V5TransportError> {
        self.exchange_typed_before(
            V5ClientRequest::SubmitInvocation { invocation },
            "submit invocation",
            deadline,
        )
    }

    pub fn recover_invocation_receipt_before(
        &mut self,
        receipt_key: ReceiptKey,
        deadline: Instant,
    ) -> Result<V5ServerResponse, V5TransportError> {
        self.exchange_typed_before(
            V5ClientRequest::RecoverInvocationReceipt { receipt_key },
            "recover invocation receipt",
            deadline,
        )
    }

    /// Fence one exact receipt key within `deadline`: a submission of it the
    /// daemon has not reserved yet will never run in this daemon process.
    pub fn fence_invocation_receipt_before(
        &mut self,
        receipt_key: ReceiptKey,
        deadline: Instant,
    ) -> Result<V5ServerResponse, V5TransportError> {
        self.exchange_typed_before(
            V5ClientRequest::FenceInvocationReceipt { receipt_key },
            "fence invocation receipt",
            deadline,
        )
    }

    pub fn acknowledge_invocation_receipt_before(
        &mut self,
        receipt_key: ReceiptKey,
        terminal_digest: TerminalDigest,
        deadline: Instant,
    ) -> Result<V5ServerResponse, V5TransportError> {
        self.exchange_typed_before(
            V5ClientRequest::AcknowledgeInvocationReceipt {
                receipt_key,
                terminal_digest,
            },
            "acknowledge invocation receipt",
            deadline,
        )
    }

    pub fn get_task_before(
        &mut self,
        task_id: TaskId,
        deadline: Instant,
    ) -> Result<V5DaemonTaskSnapshot, V5TaskExchangeError> {
        self.task_exchange_before(V5ClientRequest::GetTask { task_id }, "get task", deadline)
    }

    /// An owned handle can interrupt this observation connection only; it
    /// sends no cancellation of the task or the producer being observed.
    pub fn observation_interrupt_handle(&mut self) -> io::Result<V5ObservationInterrupt> {
        let stream = self.writer.try_clone()?;
        let stop = Arc::clone(
            self.observation_stop
                .get_or_insert_with(|| Arc::new(AtomicBool::new(false))),
        );
        Ok(V5ObservationInterrupt { stream, stop })
    }

    pub fn wait_task_before(
        &mut self,
        task_id: TaskId,
        wait_ms: u64,
        deadline: Instant,
    ) -> Result<V5DaemonTaskSnapshot, V5TaskExchangeError> {
        self.task_exchange_before(
            V5ClientRequest::WaitTask { task_id, wait_ms },
            "wait task",
            deadline,
        )
    }

    pub fn cancel_task_before(
        &mut self,
        task_id: TaskId,
        deadline: Instant,
    ) -> Result<V5DaemonTaskSnapshot, V5TaskExchangeError> {
        self.task_exchange_before(
            V5ClientRequest::CancelTask { task_id },
            "cancel task",
            deadline,
        )
    }

    fn task_exchange_before(
        &mut self,
        request: V5ClientRequest,
        stage: &'static str,
        deadline: Instant,
    ) -> Result<V5DaemonTaskSnapshot, V5TaskExchangeError> {
        self.task_exchange_observed(request, stage, deadline, Instant::now)
    }

    /// `after_decode` reads the clock once the complete frame has been
    /// decoded; production passes `Instant::now`, tests move it past the
    /// cutoff to expire the operation while the frame was being parsed.
    fn task_exchange_observed(
        &mut self,
        request: V5ClientRequest,
        stage: &'static str,
        deadline: Instant,
        after_decode: impl FnOnce() -> Instant,
    ) -> Result<V5DaemonTaskSnapshot, V5TaskExchangeError> {
        let timer = TaskObservationTimer::start(deadline);
        match self.exchange_classified(request, stage, Some(deadline), after_decode) {
            Ok(V5ServerResponse::Task { snapshot }) => Ok(snapshot),
            Ok(V5ServerResponse::Error { code }) => Err(V5TaskExchangeError::Protocol(code)),
            Ok(_) => {
                self.poison();
                Err(V5TaskExchangeError::UnexpectedResponse)
            }
            Err(V5ExchangeFailure::MalformedResponse) => {
                Err(V5TaskExchangeError::MalformedResponse)
            }
            Err(V5ExchangeFailure::Transport {
                error: V5TransportError::SessionPoisoned,
                ..
            }) => Err(V5TaskExchangeError::SessionPoisoned),
            Err(V5ExchangeFailure::Transport { stage, at, .. }) => Err(
                V5TaskExchangeError::Transport(timer.failed(stage, at, Some(&self.record))),
            ),
        }
    }

    #[cfg(feature = "receipt-ledger-test-support")]
    pub fn submit_invocation_with_timeout_for_test(
        &mut self,
        invocation: V5InvocationRequest,
        timeout: Duration,
    ) -> Result<V5ServerResponse, String> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| "protocol-v5 scenario submit deadline overflow".to_owned())?;
        self.exchange_before(
            V5ClientRequest::SubmitInvocation { invocation },
            "scenario submit invocation",
            deadline,
        )
    }

    #[allow(dead_code)]
    pub fn cancel_invocation(
        &mut self,
        receipt_key: ReceiptKey,
    ) -> Result<V5ServerResponse, String> {
        self.exchange(
            V5ClientRequest::CancelInvocation { receipt_key },
            "cancel invocation",
        )
    }

    #[allow(dead_code)]
    pub fn recover_invocation_receipt(
        &mut self,
        receipt_key: ReceiptKey,
    ) -> Result<V5ServerResponse, String> {
        self.exchange(
            V5ClientRequest::RecoverInvocationReceipt { receipt_key },
            "recover invocation receipt",
        )
    }

    #[allow(dead_code)]
    pub fn acknowledge_invocation_receipt(
        &mut self,
        receipt_key: ReceiptKey,
        terminal_digest: TerminalDigest,
    ) -> Result<V5ServerResponse, String> {
        self.exchange(
            V5ClientRequest::AcknowledgeInvocationReceipt {
                receipt_key,
                terminal_digest,
            },
            "acknowledge invocation receipt",
        )
    }

    #[cfg(any(
        test,
        feature = "test-support",
        feature = "receipt-ledger-test-support"
    ))]
    #[cfg_attr(test, allow(dead_code))]
    pub fn get_task(&mut self, task_id: TaskId) -> Result<V5ServerResponse, String> {
        self.exchange(V5ClientRequest::GetTask { task_id }, "get task")
    }

    #[cfg(any(
        test,
        feature = "test-support",
        feature = "receipt-ledger-test-support"
    ))]
    #[cfg_attr(test, allow(dead_code))]
    pub fn wait_task(&mut self, task_id: TaskId, wait_ms: u64) -> Result<V5ServerResponse, String> {
        self.exchange(V5ClientRequest::WaitTask { task_id, wait_ms }, "wait task")
    }

    #[cfg(any(
        test,
        feature = "test-support",
        feature = "receipt-ledger-test-support"
    ))]
    #[cfg_attr(test, allow(dead_code))]
    pub fn cancel_task(&mut self, task_id: TaskId) -> Result<V5ServerResponse, String> {
        self.exchange(V5ClientRequest::CancelTask { task_id }, "cancel task")
    }

    #[allow(dead_code)]
    fn exchange(
        &mut self,
        request: V5ClientRequest,
        stage: &'static str,
    ) -> Result<V5ServerResponse, String> {
        let response_timeout = response_timeout_for_request(&request);
        let deadline = Instant::now()
            .checked_add(response_timeout)
            .ok_or_else(|| format!("protocol-v5 {stage} deadline overflow"))?;
        self.exchange_before(request, stage, deadline)
    }

    fn exchange_before(
        &mut self,
        request: V5ClientRequest,
        stage: &'static str,
        deadline: Instant,
    ) -> Result<V5ServerResponse, String> {
        self.exchange_typed_before(request, stage, deadline)
            .map_err(|error| error.to_string())
    }

    fn exchange_typed_before(
        &mut self,
        request: V5ClientRequest,
        stage: &'static str,
        deadline: Instant,
    ) -> Result<V5ServerResponse, V5TransportError> {
        self.exchange_typed_with_deadline(request, stage, Some(deadline))
    }

    fn exchange_typed_with_deadline(
        &mut self,
        request: V5ClientRequest,
        stage: &'static str,
        deadline: Option<Instant>,
    ) -> Result<V5ServerResponse, V5TransportError> {
        // A receipt exchange cannot tell a malformed answer from a lost one:
        // either may hide a receipt the daemon already reserved.
        self.exchange_classified(request, stage, deadline, Instant::now)
            .map_err(|failure| match failure {
                V5ExchangeFailure::Transport { error, .. } => error,
                V5ExchangeFailure::MalformedResponse => V5TransportError::ResponseLost(format!(
                    "protocol-v5 {stage} response is not strict"
                )),
            })
    }

    fn exchange_classified(
        &mut self,
        request: V5ClientRequest,
        stage: &'static str,
        deadline: Option<Instant>,
        after_decode: impl FnOnce() -> Instant,
    ) -> Result<V5ServerResponse, V5ExchangeFailure> {
        if self.poisoned {
            return Err(V5ExchangeFailure::Transport {
                error: V5TransportError::SessionPoisoned,
                stage: TaskObservationStage::WriteRequest,
                at: Instant::now(),
            });
        }
        if let Err(error) = self.write_typed_with_deadline(&request, deadline, stage) {
            self.poison();
            return Err(V5ExchangeFailure::Transport {
                error,
                stage: TaskObservationStage::WriteRequest,
                at: Instant::now(),
            });
        }
        let frame = match self.read_with_deadline(deadline, stage) {
            Ok(frame) => frame,
            Err(error) => {
                self.poison();
                return Err(V5ExchangeFailure::Transport {
                    error: V5TransportError::ResponseLost(error),
                    stage: TaskObservationStage::ReadResponse,
                    at: Instant::now(),
                });
            }
        };
        let decoded = decode_v5_server_response(&frame);
        // The checkpoint after parse wins over a payload that crossed the
        // cutoff while it was being read or decoded, valid or not: it is not
        // published and the session does not survive it.
        if let Some(deadline) = deadline {
            let at = after_decode();
            if let Err(error) = remaining_at(deadline, at, stage) {
                self.poison();
                return Err(V5ExchangeFailure::Transport {
                    error: V5TransportError::ResponseLost(error),
                    stage: TaskObservationStage::DecodeResponse,
                    at,
                });
            }
        }
        match decoded {
            Ok(response) => Ok(response),
            Err(_) => {
                self.poison();
                Err(V5ExchangeFailure::MalformedResponse)
            }
        }
    }

    #[cfg(feature = "receipt-ledger-test-support")]
    pub fn exchange_raw_frame(
        &mut self,
        frame: &[u8],
        stage: &'static str,
    ) -> Result<Vec<u8>, String> {
        if self.poisoned {
            return Err("protocol-v5 owner session is poisoned".to_string());
        }
        let deadline = Instant::now()
            .checked_add(OWNER_RESPONSE_SAFETY_TIMEOUT.min(CONNECT_TIMEOUT))
            .ok_or_else(|| format!("protocol-v5 {stage} deadline overflow"))?;
        if let Err(error) = self.write_raw_before(frame, true, deadline, stage) {
            self.poison();
            return Err(error);
        }
        match self.read_before(deadline, stage) {
            Ok(frame) => Ok(frame),
            Err(error) => {
                self.poison();
                Err(error)
            }
        }
    }

    #[cfg(feature = "receipt-ledger-test-support")]
    pub fn write_raw_frame_and_disconnect(
        mut self,
        frame: &[u8],
        stage: &'static str,
    ) -> Result<(), String> {
        let deadline = Instant::now()
            .checked_add(CONNECT_TIMEOUT)
            .ok_or_else(|| "protocol-v5 raw write deadline overflow".to_string())?;
        self.write_raw_before(frame, true, deadline, stage)?;
        self.poison();
        Ok(())
    }

    fn write_before<T: serde::Serialize>(
        &mut self,
        value: &T,
        deadline: Instant,
        stage: &'static str,
    ) -> Result<(), String> {
        self.write_typed_before(value, deadline, stage)
            .map_err(|error| error.to_string())
    }

    fn write_typed_before<T: serde::Serialize>(
        &mut self,
        value: &T,
        deadline: Instant,
        stage: &'static str,
    ) -> Result<(), V5TransportError> {
        self.write_typed_with_deadline(value, Some(deadline), stage)
    }

    fn write_typed_with_deadline<T: serde::Serialize>(
        &mut self,
        value: &T,
        deadline: Option<Instant>,
        stage: &'static str,
    ) -> Result<(), V5TransportError> {
        request_write::write_request(
            &mut self.writer,
            value,
            stage,
            |writer| {
                writer
                    .set_write_timeout(
                        deadline
                            .map(|deadline| remaining(deadline, stage))
                            .transpose()?,
                    )
                    .map_err(|error| format!("configure protocol-v5 {stage} timeout: {error}"))
            },
            || {
                deadline
                    .map(|deadline| remaining(deadline, stage))
                    .transpose()
                    .map(|_| ())
            },
        )
    }

    #[cfg(feature = "receipt-ledger-test-support")]
    fn write_raw_before(
        &mut self,
        bytes: &[u8],
        ensure_newline: bool,
        deadline: Instant,
        stage: &'static str,
    ) -> Result<(), String> {
        self.writer
            .set_write_timeout(Some(remaining(deadline, stage)?))
            .map_err(|error| format!("configure protocol-v5 {stage} timeout: {error}"))?;
        let mut frame = Vec::with_capacity(bytes.len().saturating_add(1));
        frame.extend_from_slice(bytes);
        if ensure_newline && frame.last() != Some(&b'\n') {
            frame.push(b'\n');
        }
        self.writer
            .write_all(&frame)
            .map_err(|error| format!("write protocol-v5 {stage}: {error}"))?;
        remaining(deadline, stage).map(|_| ())
    }

    fn read_before(&mut self, deadline: Instant, stage: &'static str) -> Result<Vec<u8>, String> {
        self.read_with_deadline(Some(deadline), stage)
    }

    fn read_with_deadline(
        &mut self,
        deadline: Option<Instant>,
        stage: &'static str,
    ) -> Result<Vec<u8>, String> {
        let stop = self.observation_stop.clone();
        let frame = read_bounded_v5_probe_response_frame_before(&mut self.reader, |reader| {
            let budget = deadline
                .map(|deadline| remaining(deadline, stage))
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::TimedOut, error))?;
            let budget = match &stop {
                None => budget,
                Some(stop) if stop.load(Ordering::Acquire) => {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "observation interrupted",
                    ));
                }
                Some(_) => Some(budget.map_or(OBSERVATION_INTERRUPT_POLL, |budget| {
                    budget.min(OBSERVATION_INTERRUPT_POLL)
                })),
            };
            reader.get_ref().set_read_timeout(budget)
        })
        .map_err(|error| format!("read protocol-v5 {stage}: {error}"))?;
        if let Some(deadline) = deadline {
            remaining(deadline, stage)?;
        }
        Ok(frame)
    }

    fn poison(&mut self) {
        self.poisoned = true;
        let _ = self.writer.shutdown(std::net::Shutdown::Both);
        let _ = self.reader.get_ref().shutdown(std::net::Shutdown::Both);
    }
}

mod request_write;

fn response_timeout_for_request(request: &V5ClientRequest) -> Duration {
    match request {
        V5ClientRequest::SubmitInvocation { invocation } => {
            Duration::from_millis(invocation.response_budget_ms())
                .saturating_add(RESPONSE_SERIALIZATION_MARGIN)
        }
        V5ClientRequest::WaitTask { wait_ms, .. } => Duration::from_millis(*wait_ms)
            .saturating_add(TASK_RECONCILIATION_BUDGET)
            .saturating_add(RESPONSE_SERIALIZATION_MARGIN),
        _ => CONNECT_TIMEOUT,
    }
    .min(OWNER_RESPONSE_SAFETY_TIMEOUT)
}

fn remaining(deadline: Instant, stage: &'static str) -> Result<Duration, String> {
    remaining_at(deadline, Instant::now(), stage)
}

fn remaining_at(deadline: Instant, now: Instant, stage: &'static str) -> Result<Duration, String> {
    deadline
        .checked_duration_since(now)
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| format!("protocol-v5 deadline expired during {stage}"))
}

#[cfg(test)]
mod medium_tests {
    use super::*;
    use std::io::{BufRead, Read};
    use std::net::{Ipv4Addr, Shutdown, TcpListener};
    use std::thread;

    #[derive(Default)]
    struct DetachFailingChild {
        termination_attempted: bool,
        cleanup_budget: Option<Duration>,
    }

    impl V5StartupChildControl for DetachFailingChild {
        fn detach(&mut self, _deadline: Instant) -> Result<(), String> {
            Err("injected detach failure".to_string())
        }

        fn terminate_bounded(&mut self, wait_limit: Duration) -> Result<(), String> {
            self.termination_attempted = true;
            self.cleanup_budget = Some(wait_limit);
            Ok(())
        }
    }

    fn connected_owner() -> (V5DaemonProcessOwner, TcpStream) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let client = TcpStream::connect(address).unwrap();
        client.set_nodelay(true).unwrap();
        let (peer, _) = listener.accept().unwrap();
        peer.set_nodelay(true).unwrap();
        let reader = BufReader::new(client.try_clone().unwrap());
        let record = V5EndpointRecord::new(CoreIdentity::production_v5(), address.port()).unwrap();
        (
            V5DaemonProcessOwner {
                writer: client,
                reader,
                record,
                poisoned: false,
                observation_stop: None,
            },
            peer,
        )
    }

    fn state_directory() -> (tempfile::TempDir, DaemonStateDirectory) {
        let root = tempfile::tempdir().unwrap();
        let physical_root = std::fs::canonicalize(root.path()).unwrap();
        let state =
            DaemonStateDirectory::open(&physical_root, &CoreIdentity::production_v5()).unwrap();
        (root, state)
    }

    /// Windows does not wake a blocked `recv` when another handle shuts the
    /// socket down. Raising only the stop flag reproduces that platform on
    /// every OS: the read must still end promptly and leave the peer
    /// connection without any further request.
    #[test]
    fn observation_interrupt_ends_a_blocked_read_without_socket_shutdown() {
        let (mut owner, mut peer) = connected_owner();
        let interrupt = owner.observation_interrupt_handle().unwrap();
        let stop = Arc::clone(&interrupt.stop);
        let raiser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            stop.store(true, Ordering::Release);
        });

        let started = Instant::now();
        let result = owner.read_before(Instant::now() + Duration::from_secs(10), "wait task");
        let elapsed = started.elapsed();
        raiser.join().unwrap();

        let error = result.unwrap_err();
        assert!(error.contains("observation interrupted"), "{error}");
        assert!(
            elapsed < Duration::from_secs(2),
            "the stop flag was not observed for {elapsed:?}"
        );
        drop(owner);
        drop(interrupt);
        let mut sent = Vec::new();
        peer.read_to_end(&mut sent).unwrap();
        assert!(sent.is_empty(), "interrupt wrote to the daemon: {sent:?}");
    }

    #[test]
    fn interruptible_observation_keeps_waiting_across_poll_intervals_until_the_answer() {
        let (mut owner, mut peer) = connected_owner();
        let _interrupt = owner.observation_interrupt_handle().unwrap();
        let answer = thread::spawn(move || {
            peer.write_all(b"{\"kind\"").unwrap();
            thread::sleep(OBSERVATION_INTERRUPT_POLL * 6);
            peer.write_all(b":\"pong\"}\n").unwrap();
            peer
        });

        let frame = owner
            .read_before(Instant::now() + Duration::from_secs(10), "wait task")
            .unwrap();
        drop(answer.join().unwrap());

        assert_eq!(frame, b"{\"kind\":\"pong\"}");
    }

    /// rule: INV.WIRE.DAEMON-RESPONSE-TIME
    #[test]
    fn partial_v5_response_bytes_cannot_replenish_client_deadline() {
        let (mut owner, mut peer) = connected_owner();
        let peer_thread = thread::spawn(move || {
            for byte in b"{\"kind\":\"pong\"}\n" {
                thread::sleep(Duration::from_millis(50));
                if peer.write_all(&[*byte]).is_err() {
                    break;
                }
            }
        });
        let deadline = Instant::now() + Duration::from_millis(200);

        let started = Instant::now();
        let result = owner.read_before(deadline, "slow response");
        let elapsed = started.elapsed();
        drop(owner);
        peer_thread.join().unwrap();

        assert!(result.is_err(), "slow-drip response crossed the cutoff");
        assert!(
            elapsed < Duration::from_millis(600),
            "partial response reads replenished the deadline for {elapsed:?}"
        );
    }

    /// rule: INV.RUNTIME.TIMERS-PRESERVE-WORK
    #[test]
    fn owned_v5_frames_preserve_real_tcp_prefixes_across_a_socket_poll() {
        use crate::protocol_v5::{
            read_bounded_v5_probe_response_frame_before, read_bounded_v5_request_frame_before,
        };
        use unica_work_control::operation_deadline::OperationDeadline;

        for response in [false, true] {
            for complete in [false, true] {
                let (mut owner, mut peer) = connected_owner();
                let wire = if response {
                    b"{\"kind\":\"pong\"}".to_vec()
                } else {
                    serde_json::to_vec(&V5ClientRequest::GetTask {
                        task_id: TaskId::new(),
                    })
                    .unwrap()
                };
                let split = 1;
                peer.write_all(&wire[..split]).unwrap();
                // Establish the first real TCP fragment without consuming it.
                // The peer withholds the suffix until a socket poll has returned.
                assert_eq!(owner.reader.fill_buf().unwrap(), &wire[..split]);
                let deadline: OperationDeadline = OperationDeadline::NoDeadline;
                let mut fills = 0;
                let checkpoint = |reader: &mut BufReader<TcpStream>| {
                    fills += 1;
                    assert!(!deadline.is_elapsed_at(Instant::now()));
                    match fills {
                        1 | 2 => reader
                            .get_ref()
                            .set_read_timeout(Some(Duration::from_millis(1))),
                        3 => {
                            if complete {
                                let mut suffix = wire[split..].to_vec();
                                suffix.push(b'\n');
                                peer.write_all(&suffix)?;
                            } else {
                                peer.shutdown(Shutdown::Write)?;
                            }
                            reader.get_ref().set_read_timeout(None)
                        }
                        _ => reader.get_ref().set_read_timeout(None),
                    }
                };
                let result = if response {
                    read_bounded_v5_probe_response_frame_before(&mut owner.reader, checkpoint)
                } else {
                    read_bounded_v5_request_frame_before(&mut owner.reader, checkpoint)
                };
                assert!(fills >= 3, "the real socket poll lost the original frame");
                if complete {
                    assert_eq!(result.unwrap(), wire);
                } else {
                    let error = result.unwrap_err();
                    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
                    assert_eq!(error.to_string(), "v5 JSON line is missing its terminator");
                }
            }
        }
    }

    /// An answer one byte over the frame limit, or one cut before its line
    /// ends, poisons the owner session the same way: the next request is
    /// refused and nothing more is written to that connection.
    /// rule: INV.WIRE.DAEMON-RESPONSE-SIZE
    #[test]
    fn oversized_or_cut_v5_response_permanently_poisons_owner_session() {
        let limit = crate::protocol_v5::MAX_V5_RESPONSE_LINE_BYTES;
        // A valid pong padded inside its JSON: only its size can refuse it.
        let pong = br#"{"kind":"pong"}"#;
        let mut oversized = vec![b'{'];
        oversized.extend(std::iter::repeat_n(b' ', limit + 1 - pong.len() - 1));
        oversized.extend_from_slice(&pong[1..]);
        oversized.push(b'\n');
        assert_eq!(oversized.len(), limit + 1);
        for (case, answer, refusal) in [
            ("one byte over", oversized, "exceeds the byte limit"),
            ("cut", pong.to_vec(), "missing its terminator"),
        ] {
            let (mut owner, mut peer) = connected_owner();
            let peer_thread = thread::spawn(move || {
                let mut request = Vec::new();
                BufReader::new(&peer)
                    .read_until(b'\n', &mut request)
                    .unwrap();
                let _ = peer.write_all(&answer);
                peer.shutdown(Shutdown::Write).unwrap();
                let mut trailing = Vec::new();
                let _ = peer.read_to_end(&mut trailing);
                trailing
            });

            let error = owner.ping().unwrap_err();
            assert!(error.contains(refusal), "{case}: {error}");
            assert_eq!(
                owner.ping().unwrap_err(),
                "protocol-v5 owner session is poisoned",
                "{case}"
            );
            drop(owner);
            let trailing = peer_thread.join().unwrap();
            assert!(
                trailing.is_empty(),
                "{case}: poisoned owner wrote another request"
            );
        }
    }

    /// rule: INV.WIRE.DAEMON-RESPONSE-SIZE
    #[test]
    fn malformed_v5_response_permanently_poisons_owner_session() {
        let (mut owner, mut peer) = connected_owner();
        let peer_thread = thread::spawn(move || {
            let mut request = Vec::new();
            BufReader::new(&peer)
                .read_until(b'\n', &mut request)
                .unwrap();
            peer.write_all(b"{malformed}\n").unwrap();
            peer.shutdown(Shutdown::Write).unwrap();
            let mut trailing = Vec::new();
            let _ = peer.read_to_end(&mut trailing);
            trailing
        });

        assert_eq!(
            owner.ping().unwrap_err(),
            "protocol-v5 ping response is not strict JSON"
        );
        assert_eq!(
            owner.ping().unwrap_err(),
            "protocol-v5 owner session is poisoned"
        );
        drop(owner);
        let trailing = peer_thread.join().unwrap();
        assert!(
            trailing.is_empty(),
            "poisoned owner wrote another request after malformed response"
        );
    }

    #[test]
    fn seven_second_wait_task_does_not_use_the_five_second_default_timeout() {
        let (mut owner, mut peer) = connected_owner();
        let task_id = TaskId::new();
        let peer_thread = thread::spawn(move || {
            let mut request = Vec::new();
            BufReader::new(&peer)
                .read_until(b'\n', &mut request)
                .expect("read wait_task request");
            thread::sleep(Duration::from_millis(5_200));
            let _ = peer.write_all(b"{\"kind\":\"error\",\"code\":\"task_not_found\"}\n");
        });

        let response = owner.wait_task(task_id, 7_000);
        drop(owner);
        peer_thread.join().expect("join delayed wait_task peer");

        assert!(
            matches!(response, Ok(V5ServerResponse::Error { .. })),
            "seven-second wait used the shorter default timeout: {response:?}"
        );
    }

    /// rule: INV.SAFETY.DAEMON-ENDPOINT-OWNERSHIP
    #[test]
    fn failed_startup_cleanup_never_adopts_successor_with_reused_pid() {
        let (_root, state) = state_directory();
        let observed = V5EndpointRecord::new(CoreIdentity::production_v5(), 41_001).unwrap();
        let publication = state.publish_v5_endpoint_record(&observed).unwrap();
        let mut endpoint = StartupEndpointObservation::new(observed.pid());
        assert!(endpoint.observe(publication));

        let successor = V5EndpointRecord::new(CoreIdentity::production_v5(), 41_002).unwrap();
        assert_eq!(successor.pid(), observed.pid(), "PID-reuse fixture drift");
        assert_ne!(successor, observed, "full endpoint identity must change");
        let replacement = state.publish_v5_endpoint_record(&successor).unwrap();
        assert!(
            !endpoint.observe(replacement),
            "startup observation adopted a different same-PID record"
        );
        assert!(!endpoint.cleanup(&state).unwrap());
        assert_eq!(
            state.read_v5_endpoint_record().unwrap(),
            Some(successor),
            "cleanup adopted and removed the same-PID successor"
        );
    }

    /// rule: INV.SAFETY.DAEMON-ENDPOINT-OWNERSHIP
    #[test]
    fn failed_startup_preserves_a_byte_identical_replacement_endpoint() {
        let (_root, state) = state_directory();
        let record = V5EndpointRecord::new(CoreIdentity::production_v5(), 41_001).unwrap();
        let publication = state.publish_v5_endpoint_record(&record).unwrap();
        let mut endpoint = StartupEndpointObservation::new(record.pid());
        assert!(endpoint.observe(publication));

        let replacement = state.publish_v5_endpoint_record(&record).unwrap();
        assert!(!endpoint.observe(replacement));

        assert!(!endpoint.cleanup(&state).unwrap());
        assert_eq!(state.read_v5_endpoint_record().unwrap(), Some(record));
    }

    #[test]
    fn exit_before_readiness_reports_only_the_childs_own_startup_failure() {
        use unica_process::test_support::line_printing_command;
        let reason = "preexisting handoff Task has no exact prior link reservation";
        for own_record in [true, false] {
            let (_root, state) = state_directory();
            let fixture = line_printing_command(false, &[]);
            let mut command = std::process::Command::new(fixture.program);
            command.args(fixture.args);
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut child =
                ManagedStartupChild::spawn_configured_before(command, deadline).unwrap();
            let pid = child.id();
            // A record of another process is what a stale file looks like.
            let recorded_pid = if own_record { pid } else { pid.wrapping_add(1) };
            state.publish_startup_failure(recorded_pid, reason).unwrap();
            let message = match V5DaemonProcessOwner::await_startup_before(
                &mut child,
                &state,
                &CoreIdentity::production_v5(),
                deadline - Duration::from_secs(5),
                deadline,
            ) {
                Ok(_) => panic!("an exiting child cannot become ready"),
                Err(failure) => failure.to_string(),
            };
            assert!(message.contains("exited before readiness"), "{message}");
            let state_path = state.path().display().to_string();
            assert_eq!(message.contains(reason), own_record, "{message}");
            assert_eq!(message.contains(&state_path), own_record, "{message}");
        }
    }

    #[test]
    #[ignore = "helper process for initial_startup_accepts_delayed_child_readiness"]
    fn delayed_readiness_child_fixture() {
        let root = PathBuf::from(std::env::var_os("UNICA_TEST_DELAYED_READINESS_ROOT").unwrap());
        let deadline = Instant::now() + Duration::from_secs(30);
        let state = DaemonStateDirectory::open(&root, &CoreIdentity::production_v5()).unwrap();
        std::fs::write(root.join("child-ready"), b"ready").unwrap();
        while !root.join("publish").exists() {
            assert!(
                Instant::now() < deadline,
                "parent did not release readiness gate"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let record = V5EndpointRecord::new(
            CoreIdentity::production_v5(),
            listener.local_addr().unwrap().port(),
        )
        .unwrap();
        let _publication = state.publish_v5_endpoint_record(&record).unwrap();
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "parent did not connect");
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accept parent: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut hello = String::new();
        reader.read_line(&mut hello).unwrap();
        let hello: V5ClientRequest = serde_json::from_str(&hello).unwrap();
        let (version, token, identity, lease) = hello.hello_parts().expect("authenticated hello");
        assert_eq!(version, super::super::protocol_v5::DAEMON_PROTOCOL_VERSION);
        assert_eq!(token, record.token());
        assert_eq!(identity, record.core_identity());
        assert!(!lease.is_empty());
        writeln!(
            stream,
            "{}",
            serde_json::to_string(&V5HandshakeServerResponse::ready(&record)).unwrap()
        )
        .unwrap();
        let mut remaining = Vec::new();
        reader.read_to_end(&mut remaining).unwrap();
    }

    #[test]
    fn initial_startup_accepts_delayed_child_readiness() {
        use unica_process::test_support::wait_for_detached_child_exit;
        let (root, state) = state_directory();
        let physical_root = std::fs::canonicalize(root.path()).unwrap();
        let fixture_deadline = Instant::now() + Duration::from_secs(30);
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "client_v5::medium_tests::delayed_readiness_child_fixture",
                "--ignored",
                "--nocapture",
            ])
            .env("UNICA_TEST_DELAYED_READINESS_ROOT", &physical_root);
        let mut child =
            ManagedStartupChild::spawn_configured_before(command, fixture_deadline).unwrap();
        let pid = child.id();
        while !root.path().join("child-ready").exists() {
            assert!(
                Instant::now() < fixture_deadline,
                "child did not reach readiness gate"
            );
            assert!(
                child.try_wait_status().unwrap().is_none(),
                "fixture exited before its gate"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let started = Instant::now();
        let deadline = started + STARTUP_READINESS_TIMEOUT;
        let cleanup_reserve = (STARTUP_READINESS_TIMEOUT / 3).min(STARTUP_CLEANUP_TIMEOUT);
        let result = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_secs(6));
                std::fs::write(root.path().join("publish"), b"publish").unwrap();
            });
            V5DaemonProcessOwner::await_startup_before(
                &mut child,
                &state,
                &CoreIdentity::production_v5(),
                deadline - cleanup_reserve,
                deadline,
            )
        });
        let owner = result.expect("initial startup must accept delayed child readiness");
        assert!(started.elapsed() >= Duration::from_secs(6));
        assert_eq!(owner.daemon_pid(), pid);
        drop(owner);
        assert!(
            wait_for_detached_child_exit(pid, Duration::from_secs(5)),
            "readiness fixture outlived its connection"
        );
    }

    #[test]
    fn failed_readiness_kills_the_child_within_the_original_budget() {
        use unica_process::test_support::{long_running_command, wait_for_process_exit};
        let (_root, state) = state_directory();
        let fixture = long_running_command();
        let mut command = std::process::Command::new(fixture.program);
        command.args(fixture.args);
        let started = Instant::now();
        let deadline = started + Duration::from_millis(900);
        let mut child = ManagedStartupChild::spawn_configured_before(command, deadline).unwrap();
        let pid = child.id();
        let outcome = V5DaemonProcessOwner::await_startup_before(
            &mut child,
            &state,
            &CoreIdentity::production_v5(),
            started + Duration::from_millis(300),
            deadline,
        );
        let Err(V5ConnectFailure::NotInTime {
            stage: "spawn readiness",
            note,
        }) = outcome
        else {
            panic!("unexpected startup outcome");
        };
        // The refusal names what the child had done and where (#3083).
        assert!(
            note.contains(&format!("spawned daemon {pid} was still running after")),
            "{note}"
        );
        assert!(note.contains("had not published its endpoint"), "{note}");
        assert!(note.contains(&state.path().display().to_string()), "{note}");
        assert!(
            Instant::now() < deadline,
            "startup cleanup replenished the deadline"
        );
        assert!(
            wait_for_process_exit(pid, Duration::from_millis(1)),
            "failed startup left its child alive"
        );
        assert!(state.read_v5_endpoint_record().unwrap().is_none());
    }

    /// A spawn lock held by a live process is awaited to the deadline, and
    /// the refusal says so. Once the holder lets go, the lock file left on
    /// disk holds nothing (#3083).
    #[test]
    fn held_spawn_lock_refusal_names_its_cause_and_a_left_file_holds_nothing() {
        let (root, state) = state_directory();
        let state_root = std::fs::canonicalize(root.path()).unwrap();
        let holder = state.acquire_spawn_lock(Duration::from_millis(50)).unwrap();
        let outcome = V5DaemonProcessOwner::connect_or_spawn_before(
            &state_root,
            CoreIdentity::production_v5(),
            PathBuf::from("unused-behind-held-spawn-lock"),
            Duration::from_secs(1),
            Instant::now() + Duration::from_millis(200),
        );
        let Err(V5ConnectFailure::NotInTime {
            stage: "spawn lock",
            note,
        }) = outcome
        else {
            panic!("a held spawn lock must end in the spawn lock stage");
        };
        assert!(
            note.contains("held its spawn lock until the deadline"),
            "{note}"
        );
        assert!(note.contains(&state.path().display().to_string()), "{note}");

        drop(holder);
        // Windows locks this file and leaves it behind; elsewhere the lock is
        // on the directory, so a left file is placed here to the same effect.
        let left = state.path().join(".daemon-spawn.lock");
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&left)
            .unwrap();
        assert!(left.is_file());
        assert!(state
            .acquire_spawn_lock_before(Instant::now() + Duration::from_millis(50))
            .is_ok());
    }

    #[test]
    fn failed_detach_cleanup_never_replenishes_the_request_deadline() {
        let (_root, state) = state_directory();
        for budget in [Duration::ZERO, Duration::from_millis(40)] {
            let (owner, _peer) = connected_owner();
            let mut endpoint = StartupEndpointObservation::new(owner.record.pid());
            assert!(endpoint.observe(state.publish_v5_endpoint_record(&owner.record).unwrap()));
            let mut child = DetachFailingChild::default();
            let result = finish_ready_startup(
                owner,
                &mut child,
                &state,
                &endpoint,
                Instant::now() + budget,
            );
            assert!(result.is_err());
            assert!(child.termination_attempted);
            assert!(child.cleanup_budget.unwrap() <= budget);
        }
    }

    /// rule: INV.SAFETY.DAEMON-ENDPOINT-OWNERSHIP
    #[test]
    fn unknown_handoff_does_not_remove_the_observed_endpoint() {
        struct UnknownHandoff;

        impl V5StartupChildControl for UnknownHandoff {
            fn detach(&mut self, _: Instant) -> Result<(), String> {
                Err("daemon handoff result unknown after recovery".into())
            }

            fn terminate_bounded(&mut self, _: Duration) -> Result<(), String> {
                Err("cannot prove startup termination".into())
            }
        }

        let (_root, state) = state_directory();
        let (owner, _peer) = connected_owner();
        let observed = owner.record.clone();
        let publication = state.publish_v5_endpoint_record(&observed).unwrap();
        let mut endpoint = StartupEndpointObservation::new(observed.pid());
        assert!(endpoint.observe(publication));

        let result = finish_ready_startup(
            owner,
            &mut UnknownHandoff,
            &state,
            &endpoint,
            Instant::now() + CONNECT_TIMEOUT,
        );
        assert!(matches!(result, Err(error) if error.contains("handoff result unknown")));
        assert_eq!(state.read_v5_endpoint_record().unwrap(), Some(observed));
    }

    #[test]
    fn detach_failure_cleanup_is_identity_bound_to_observed_ready_record() {
        let (_root, state) = state_directory();
        let (owner, peer) = connected_owner();
        let observed = owner.record.clone();
        let publication = state.publish_v5_endpoint_record(&observed).unwrap();
        let mut endpoint = StartupEndpointObservation::new(observed.pid());
        assert!(endpoint.observe(publication));
        let mut child = DetachFailingChild::default();

        let error = match finish_ready_startup(
            owner,
            &mut child,
            &state,
            &endpoint,
            Instant::now() + CONNECT_TIMEOUT,
        ) {
            Ok(_) => panic!("injected detach failure unexpectedly succeeded"),
            Err(error) => error,
        };
        drop(peer);

        assert!(error.contains("ownership detach failed"));
        assert!(child.termination_attempted);
        assert_eq!(
            state.read_v5_endpoint_record().unwrap(),
            None,
            "detach failure left the observed ready endpoint published"
        );
    }

    use crate::protocol_v5::task_frame_fixtures::{
        completed_task_response as completed_snapshot_value, frame as frame_of,
        malformed_task_frames,
    };

    /// The daemon side answers the first request with `frame`, then reports
    /// whether the client sent anything more before closing the connection.
    fn answer_once(mut peer: TcpStream, frame: Vec<u8>) -> thread::JoinHandle<Vec<u8>> {
        thread::spawn(move || {
            peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut request = Vec::new();
            let mut reader = BufReader::new(peer.try_clone().unwrap());
            reader.read_until(b'\n', &mut request).unwrap();
            peer.write_all(&frame).unwrap();
            peer.flush().unwrap();
            let mut trailing = Vec::new();
            let _ = reader.read_to_end(&mut trailing);
            trailing
        })
    }

    /// rule: INV.WIRE.TASK-RESPONSE-ERRORS
    #[test]
    fn task_exchange_reports_complete_malformed_frame_as_protocol_and_closes_the_session() {
        let task_id = TaskId::new();
        // Positive control: the same exchange accepts a strict snapshot.
        let (mut owner, peer) = connected_owner();
        let daemon = answer_once(peer, frame_of(&completed_snapshot_value(task_id)));
        let accepted = owner
            .get_task_before(task_id, Instant::now() + Duration::from_secs(5))
            .unwrap();
        assert_eq!(accepted.task_id(), task_id);
        drop(owner);
        assert!(daemon.join().unwrap().is_empty());

        for (case, frame) in malformed_task_frames(task_id) {
            for operation in ["get", "wait", "cancel"] {
                let (mut owner, peer) = connected_owner();
                let daemon = answer_once(peer, frame.clone());
                let deadline = Instant::now() + Duration::from_secs(5);
                let first = match operation {
                    "get" => owner.get_task_before(task_id, deadline),
                    "wait" => owner.wait_task_before(task_id, 0, deadline),
                    _ => owner.cancel_task_before(task_id, deadline),
                };
                let reuse = owner.get_task_before(task_id, deadline);

                assert_eq!(
                    first,
                    Err(V5TaskExchangeError::MalformedResponse),
                    "{case} via {operation}"
                );
                assert_eq!(
                    reuse,
                    Err(V5TaskExchangeError::SessionPoisoned),
                    "{case} via {operation}: the session survived a malformed frame"
                );
                // The client keeps its handle, yet the daemon side already sees
                // the connection closed and no second request on it.
                let trailing = daemon.join().unwrap();
                assert!(
                    trailing.is_empty(),
                    "{case} via {operation}: poisoned session wrote {trailing:?}"
                );
                drop(owner);
            }
        }
    }

    /// rule: INV.WIRE.TASK-RESPONSE-ERRORS
    #[test]
    fn task_exchange_reports_connection_lost_before_a_complete_frame_as_transport() {
        let task_id = TaskId::new();
        let complete = frame_of(&completed_snapshot_value(task_id));
        for cut in [0, complete.len() / 2, complete.len() - 1] {
            let (mut owner, mut peer) = connected_owner();
            let prefix = complete[..cut].to_vec();
            let daemon = thread::spawn(move || {
                let mut request = Vec::new();
                BufReader::new(&peer)
                    .read_until(b'\n', &mut request)
                    .unwrap();
                peer.write_all(&prefix).unwrap();
                peer.shutdown(Shutdown::Both).unwrap();
            });

            let first = owner.get_task_before(task_id, Instant::now() + Duration::from_secs(5));
            daemon.join().unwrap();
            let reuse = owner.get_task_before(task_id, Instant::now() + Duration::from_secs(5));

            let Err(V5TaskExchangeError::Transport(observation)) = first else {
                panic!("connection closed after {cut} response bytes: {first:?}")
            };
            assert_eq!(observation.stage, TaskObservationStage::ReadResponse);
            assert!(!observation.cutoff_expired);
            assert!(observation.endpoint_generation_hash.is_some());
            assert_eq!(reuse, Err(V5TaskExchangeError::SessionPoisoned));
        }
    }

    /// The controlled clock reports the cutoff as passed once the complete
    /// frame has been decoded: the read itself finished well inside it.
    /// rule: CTR.WIRE.COMPATIBILITY-TASK-TOOLS
    /// rule: INV.WIRE.TASK-RESPONSE-ERRORS
    #[test]
    fn task_exchange_post_parse_expiry_wins_for_valid_and_malformed_frames() {
        let task_id = TaskId::new();
        let valid = frame_of(&completed_snapshot_value(task_id));
        let mut cases = vec![("valid", valid)];
        cases.extend(malformed_task_frames(task_id));
        for (case, frame) in cases {
            for expired in [false, true] {
                let (mut owner, peer) = connected_owner();
                let daemon = answer_once(peer, frame.clone());
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut clock_reads = 0;
                let first = owner.task_exchange_observed(
                    V5ClientRequest::GetTask { task_id },
                    "get task",
                    deadline,
                    || {
                        clock_reads += 1;
                        if expired {
                            deadline + Duration::from_millis(1)
                        } else {
                            Instant::now()
                        }
                    },
                );

                assert_eq!(clock_reads, 1, "{case}: one checkpoint after parse");
                if !expired && case == "valid" {
                    assert_eq!(first.unwrap().task_id(), task_id);
                    drop(owner);
                    assert!(daemon.join().unwrap().is_empty());
                    continue;
                }
                if expired {
                    let Err(V5TaskExchangeError::Transport(observation)) = first else {
                        panic!("{case}, expired={expired}: {first:?}")
                    };
                    assert_eq!(observation.stage, TaskObservationStage::DecodeResponse);
                    assert!(observation.cutoff_expired);
                } else {
                    assert_eq!(
                        first,
                        Err(V5TaskExchangeError::MalformedResponse),
                        "{case}, expired={expired}"
                    );
                }
                assert_eq!(
                    owner.get_task_before(task_id, deadline),
                    Err(V5TaskExchangeError::SessionPoisoned),
                    "{case}, expired={expired}: the session survived"
                );
                let trailing = daemon.join().unwrap();
                assert!(
                    trailing.is_empty(),
                    "{case}, expired={expired}: the connection was reused"
                );
                drop(owner);
            }
        }
    }
}
