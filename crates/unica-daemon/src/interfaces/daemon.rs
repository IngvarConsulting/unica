use crate::infrastructure::daemon::server::DaemonServerConfig;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, SystemTime};
use unica_daemon_protocol::client_v5::{V5DaemonClient, V5DaemonProcessOwner};
use unica_daemon_protocol::identity::CoreIdentity;

/// Сколько демон ждёт работы, прежде чем выйти. Тёплый индекс BSL стоит минут,
/// поэтому пауза между задачами не должна стоить пользователю повторной сборки.
// resource-limit: daemon.idle-grace-default
// class: deadline
// unit: ms
// scope: daemon
// value: 900000
// resource: Пауза бездействия демона по умолчанию перед выходом.
// status: unproven
// origin: коммит 38512f013 (feat(daemon): add one versioned user executor)
// problem: Тёплый индекс BSL стоит минут, пауза между задачами не должна стоить повторной сборки (комментарий в daemon.rs).
// on-reach: демон без работы завершается; значение меняется через --idle-grace-ms или UNICA_DAEMON_IDLE_GRACE_MS
const DEFAULT_IDLE_GRACE: Duration = Duration::from_secs(15 * 60);
/// Верхняя граница принимаемого значения. Её проверяет и производственный
/// запуск демона, и тестовый вход, поэтому она обязана быть не меньше
/// `DEFAULT_IDLE_GRACE`.
// resource-limit: daemon.idle-grace-max-ms
// class: deadline
// unit: ms
// scope: daemon
// value: 3600000
// resource: Наибольшая пауза бездействия демона перед выходом, принимаемая из аргумента или окружения.
// status: unproven
// origin: f6e7e5c05
// problem: неизвестно
// on-reach: Отказ запуска «daemon idle grace is outside the supported range».
const MAX_IDLE_GRACE_MS: u128 = 60 * 60 * 1_000;
/// Пауза, назначенная снаружи. Демон переживает процесс, который его поднял,
/// поэтому вызывающему нужен способ не оставлять его после себя на четверть
/// часа: интеграционный тест запускает демона десятками, а живут они до конца
/// всего прогона. Значение проходит ту же проверку, что и `--idle-grace-ms`.
// resource-limit-excluded: имя переменной окружения UNICA_DAEMON_IDLE_GRACE_MS, не предел
const IDLE_GRACE_ENV: &str = "UNICA_DAEMON_IDLE_GRACE_MS";

pub fn run_from_args(args: &[String]) -> Result<(), String> {
    let parsed = parse_daemon_args(args)?;
    let state_root = PathBuf::from(parsed.state_root);
    let core_identity = CoreIdentity::from_str(&parsed.core_identity)?;
    // The frontend passed its own build identity. A daemon started from a
    // replaced executable is another build and must not serve that identity.
    if CoreIdentity::install_build()? != core_identity {
        return Err(unica_daemon_protocol::identity::EXECUTABLE_CHANGED.to_string());
    }
    let idle_grace = parsed.idle_grace;
    // Other builds' daemons leave their state directories behind. Removing
    // them is best effort and never delays this daemon's readiness.
    let collection_root = state_root.clone();
    let own_identity = core_identity.clone();
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = collect_stale_daemon_states_at(&collection_root, &own_identity, SystemTime::now());
    });
    let config = DaemonServerConfig::new(state_root, core_identity, idle_grace);
    unica_daemon_protocol::transport::run_daemon(config.into_transport_config())
}

/// Проверяет чужие сборки после штатного срока простоя и возвращает имена удалённых каталогов.
pub fn collect_stale_daemon_states_at(
    state_root: &Path,
    own: &CoreIdentity,
    now: SystemTime,
) -> Result<Vec<String>, String> {
    use unica_daemon_protocol::state_collection::{
        collect_stale_daemon_states, STALE_DAEMON_STATE_IDLE,
    };
    collect_stale_daemon_states(
        state_root,
        own,
        STALE_DAEMON_STATE_IDLE,
        now,
        crate::infrastructure::capacity_observation::has_recognized_snapshot,
    )
}

/// Print the existing local aggregate without starting the daemon or creating state.
pub fn print_capacity_report_from_args(args: &[String]) -> Result<(), String> {
    if args.len() != 2 || args[1] != "--capacity-report" {
        return Err("usage: unica --capacity-report".to_string());
    }
    let root = default_user_daemon_state_root()?;
    CoreIdentity::install_build()?;
    match capacity_report_at_root(&root)? {
        Some(report) => print!("{report}"),
        None => println!("{{\"status\":\"not-recorded\"}}"),
    }
    Ok(())
}

fn capacity_report_at_root(root: &Path) -> Result<Option<String>, String> {
    let identity = unica_daemon_protocol::identity::DaemonStateDirectory::path_for(
        root,
        &CoreIdentity::production(),
    );
    crate::infrastructure::capacity_observation::read_existing_snapshot_json(&identity)
        .map_err(|_| "cannot read local capacity observations securely".to_string())
}

/// Resolve the persistent state root of the user daemon without mutating the
/// process environment. Packaged hosts supply the provider root explicitly;
/// an interactive user falls back to a private directory beneath their home.
pub(crate) fn default_user_daemon_state_root() -> Result<PathBuf, String> {
    let root = resolve_default_user_daemon_state_root(&|name| std::env::var_os(name))?;
    unica_workspace::state_fs::state_root_with_resolved_ancestors(&root)
        .map_err(|error| format!("cannot resolve the user daemon state root: {error}"))
}

fn resolve_default_user_daemon_state_root(
    read_env: &dyn Fn(&str) -> Option<OsString>,
) -> Result<PathBuf, String> {
    let root = read_env("UNICA_PROVIDER_STATE_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            read_env("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".unica").join("provider-state"))
        })
        .or_else(|| {
            read_env("USERPROFILE")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".unica").join("provider-state"))
        })
        .ok_or_else(|| {
            "UNICA_PROVIDER_STATE_DIR, HOME, or USERPROFILE is required for the user daemon state"
                .to_string()
        })?;
    if !root.is_absolute() {
        return Err("user daemon state root must be absolute".to_string());
    }
    Ok(root)
}

/// Пауза, с которой поднимается демон: назначенная снаружи или та, что по
/// умолчанию. Пустое значение читается как «не назначено», негодное —
/// отказом: назначить паузу и молча получить другую хуже, чем не запуститься.
fn configured_idle_grace(read_env: &dyn Fn(&str) -> Option<OsString>) -> Result<Duration, String> {
    let Some(value) = read_env(IDLE_GRACE_ENV).filter(|value| !value.is_empty()) else {
        return Ok(DEFAULT_IDLE_GRACE);
    };
    let milliseconds = value
        .to_str()
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(|| format!("{IDLE_GRACE_ENV} must be an integer number of milliseconds"))?;
    let duration = Duration::from_millis(milliseconds);
    if duration.is_zero() || duration.as_millis() > MAX_IDLE_GRACE_MS {
        return Err("daemon idle grace is outside the supported range".to_string());
    }
    Ok(duration)
}

/// Connect the stdio MCP door to the user daemon of the default state root,
/// starting it if it is absent. The error is the line the door prints.
pub fn connect_user_daemon() -> Result<V5DaemonClient, String> {
    let state_root = default_user_daemon_state_root()
        .map_err(|error| format!("failed to resolve unica user daemon state: {error}"))?;
    connect_default_user_daemon(&state_root)
        .map_err(|error| format!("failed to connect to unica user daemon: {error}"))
}

/// Connect to the production protocol-v5 user daemon, starting it if it is absent.
pub(crate) fn connect_default_user_daemon(state_root: &Path) -> Result<V5DaemonClient, String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("failed to locate current unica executable: {error}"))?;
    let idle_grace = configured_idle_grace(&|name| std::env::var_os(name))?;
    CoreIdentity::install_build()?;
    V5DaemonClient::connect(
        state_root.to_path_buf(),
        CoreIdentity::production(),
        executable,
        idle_grace,
    )
}

/// Process-level protocol fixture used by the daemon race regression. This is not an MCP tool,
/// is absent from ordinary stdio startup, and requires the caller to provide the exact binary and
/// private state root explicitly.
#[doc(hidden)]
pub fn connect_owner_for_protocol_test(
    state_root: &Path,
    core_identity: &str,
    executable: &Path,
    idle_grace_ms: u64,
) -> Result<DaemonOwnerLease, String> {
    // The fixture connects on behalf of the built binary it names.
    let identity = CoreIdentity::install(CoreIdentity::from_str(core_identity)?)?;
    let idle_grace = Duration::from_millis(idle_grace_ms);
    if idle_grace.is_zero() || idle_grace.as_millis() > MAX_IDLE_GRACE_MS {
        return Err("daemon idle grace is outside the supported range".to_string());
    }
    let inner = V5DaemonProcessOwner::connect_or_spawn(
        state_root,
        identity,
        executable.to_path_buf(),
        idle_grace,
    )?;
    Ok(DaemonOwnerLease { inner })
}

/// The build identity of this binary, for process-level fixtures that start or
/// serve a daemon on its behalf.
#[doc(hidden)]
pub fn print_core_identity() -> Result<(), String> {
    println!("{}", CoreIdentity::install_build()?);
    Ok(())
}

/// Resolve the versioned daemon endpoint used by process-level protocol fixtures without
/// duplicating the protocol generation in integration tests.
#[doc(hidden)]
pub fn endpoint_path_for_protocol_test(state_root: &Path, core_identity: &str) -> PathBuf {
    let identity_path = CoreIdentity::from_str(core_identity).ok().map(|identity| {
        unica_daemon_protocol::identity::DaemonStateDirectory::path_for(state_root, &identity)
    });
    identity_path
        .unwrap_or_else(|| state_root.join(format!("daemon-p5-{core_identity}")))
        .join("endpoint.json")
}

#[doc(hidden)]
pub struct DaemonOwnerLease {
    inner: V5DaemonProcessOwner,
}

impl DaemonOwnerLease {
    #[doc(hidden)]
    pub fn daemon_pid(&self) -> u32 {
        self.inner.daemon_pid()
    }

    #[doc(hidden)]
    pub fn ping(&mut self) -> Result<(), String> {
        self.inner.ping()
    }
}

struct ParsedDaemonArgs {
    state_root: String,
    core_identity: String,
    idle_grace: Duration,
}

fn parse_daemon_args(args: &[String]) -> Result<ParsedDaemonArgs, String> {
    let mut daemon_seen = false;
    let mut state_root = None;
    let mut core_identity = None;
    let mut idle_grace = None;
    let mut position = 1;
    while position < args.len() {
        let argument = args[position].as_str();
        match argument {
            "--daemon" => {
                if daemon_seen {
                    return Err("daemon mode flag must appear exactly once".to_string());
                }
                daemon_seen = true;
                position += 1;
            }
            "--state-root" | "--core-identity" | "--idle-grace-ms" => {
                let value = args
                    .get(position + 1)
                    .ok_or_else(|| format!("daemon argument {argument} requires one value"))?;
                if value.is_empty() || value.starts_with("--") {
                    return Err(format!("daemon argument {argument} requires one value"));
                }
                let target = match argument {
                    "--state-root" => &mut state_root,
                    "--core-identity" => &mut core_identity,
                    "--idle-grace-ms" => &mut idle_grace,
                    _ => unreachable!(),
                };
                if target.replace(value.clone()).is_some() {
                    return Err(format!("daemon argument {argument} must not be duplicated"));
                }
                position += 2;
            }
            _ => return Err(format!("unknown or conflicting daemon argument {argument}")),
        }
    }
    if !daemon_seen {
        return Err("missing daemon mode flag".to_string());
    }
    let state_root =
        state_root.ok_or_else(|| "missing daemon argument --state-root".to_string())?;
    let core_identity =
        core_identity.ok_or_else(|| "missing daemon argument --core-identity".to_string())?;
    let idle_grace = match idle_grace {
        Some(value) => {
            let milliseconds = value
                .parse::<u64>()
                .map_err(|_| "daemon idle grace must be an integer".to_string())?;
            let duration = Duration::from_millis(milliseconds);
            if duration.is_zero() || duration.as_millis() > MAX_IDLE_GRACE_MS {
                return Err("daemon idle grace is outside the supported range".to_string());
            }
            duration
        }
        None => DEFAULT_IDLE_GRACE,
    };
    Ok(ParsedDaemonArgs {
        state_root,
        core_identity,
        idle_grace,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        configured_idle_grace, parse_daemon_args, resolve_default_user_daemon_state_root,
        DEFAULT_IDLE_GRACE, IDLE_GRACE_ENV, MAX_IDLE_GRACE_MS,
    };
    use std::time::Duration;
    use unica_daemon_protocol::identity::CoreIdentity;

    #[test]
    fn capacity_report_does_not_create_state() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("unused");
        assert!(super::capacity_report_at_root(&root).unwrap().is_none());
        assert!(!root.exists());
    }

    fn base_args() -> Vec<String> {
        vec![
            "unica".into(),
            "--daemon".into(),
            "--state-root".into(),
            "/private/state".into(),
            "--core-identity".into(),
            "a".repeat(64),
        ]
    }

    /// Родитель всегда передаёт демону `--idle-grace-ms`, и это же значение
    /// проверяет парсер. Дефолт выше границы означал бы, что демон не
    /// запускается вовсе, а обнаружилось бы это только на живом хосте.
    #[test]
    fn default_idle_grace_is_accepted_by_the_parser_that_receives_it() {
        assert!(DEFAULT_IDLE_GRACE.as_millis() <= MAX_IDLE_GRACE_MS);

        let mut args = base_args();
        args.push("--idle-grace-ms".into());
        args.push(DEFAULT_IDLE_GRACE.as_millis().to_string());
        let parsed = parse_daemon_args(&args).expect("default idle grace must parse");
        assert_eq!(parsed.idle_grace, DEFAULT_IDLE_GRACE);
    }

    /// Демон переживает процесс, который его поднял, поэтому пауза назначается
    /// снаружи — иначе интеграционный тест оставляет за собой демона на всю
    /// четверть часа, и к концу прогона их набирается столько, сколько было
    /// тестов. Негодное значение — отказ, а не тихий возврат к умолчанию.
    #[test]
    fn idle_grace_is_assignable_from_the_environment_and_refuses_junk() {
        let read = |value: Option<&str>| {
            let value = value.map(|value| value.to_string());
            move |name: &str| {
                if name == IDLE_GRACE_ENV {
                    value.clone().map(Into::into)
                } else {
                    None
                }
            }
        };

        assert_eq!(
            Ok(DEFAULT_IDLE_GRACE),
            configured_idle_grace(&read(None)),
            "без назначения демон живёт столько же, сколько и раньше"
        );
        assert_eq!(
            Ok(DEFAULT_IDLE_GRACE),
            configured_idle_grace(&read(Some("")))
        );
        assert_eq!(
            Ok(Duration::from_millis(5_000)),
            configured_idle_grace(&read(Some("5000")))
        );
        for junk in ["", "0", "-1", "5s", "  "].iter().skip(1) {
            assert!(
                configured_idle_grace(&read(Some(junk))).is_err(),
                "негодное значение {junk} обязано быть отказом"
            );
        }
        let above = (MAX_IDLE_GRACE_MS + 1).to_string();
        assert!(configured_idle_grace(&read(Some(&above))).is_err());
    }

    #[test]
    fn hidden_daemon_cli_rejects_unknown_duplicate_and_conflicting_modes() {
        for extra in [
            vec!["--unknown".to_string()],
            vec!["--daemon".to_string()],
            vec!["--workspace-service".to_string()],
            vec!["--state-root".to_string(), "/other".to_string()],
        ] {
            let mut args = base_args();
            args.extend(extra);
            assert!(parse_daemon_args(&args).is_err(), "accepted {args:?}");
        }
    }

    #[test]
    fn default_user_daemon_state_root_is_pure_and_requires_an_absolute_root() {
        let absolute_root = std::env::temp_dir().join("unica-provider-state");
        let alice_home = std::env::temp_dir().join("unica-home-alice");
        let bob_home = std::env::temp_dir().join("unica-home-bob");
        let environment = |name: &str| match name {
            "UNICA_PROVIDER_STATE_DIR" => Some(absolute_root.clone().into_os_string()),
            "HOME" => Some(alice_home.clone().into_os_string()),
            _ => None,
        };
        assert_eq!(
            resolve_default_user_daemon_state_root(&environment).unwrap(),
            absolute_root
        );

        let home_only = |name: &str| (name == "HOME").then(|| alice_home.clone().into_os_string());
        assert_eq!(
            resolve_default_user_daemon_state_root(&home_only).unwrap(),
            alice_home.join(".unica/provider-state")
        );

        let user_profile_only =
            |name: &str| (name == "USERPROFILE").then(|| bob_home.clone().into_os_string());
        assert_eq!(
            resolve_default_user_daemon_state_root(&user_profile_only).unwrap(),
            bob_home.join(".unica/provider-state")
        );

        let relative = |name: &str| (name == "UNICA_PROVIDER_STATE_DIR").then(|| "state".into());
        assert!(resolve_default_user_daemon_state_root(&relative).is_err());
    }

    #[test]
    fn endpoint_fixture_path_uses_the_protocol_owned_by_the_typed_identity() {
        let state_root = std::path::Path::new("/provider-state");
        assert_eq!(
            super::endpoint_path_for_protocol_test(
                state_root,
                CoreIdentity::production_v5().as_str()
            ),
            state_root
                .join(format!(
                    "daemon-p5-{}",
                    CoreIdentity::production_v5().as_str()
                ))
                .join("endpoint.json")
        );
        assert_eq!(
            super::endpoint_path_for_protocol_test(state_root, "legacy-fixture-identity"),
            state_root
                .join("daemon-p5-legacy-fixture-identity")
                .join("endpoint.json"),
            "the fixture helper accepts opaque identities and keeps that ABI"
        );
    }
}
