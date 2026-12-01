use super::{
    check_time, load, location, publish, refusal, verify_committed_seal, Index, RetainedRequest,
};
use crate::identity::CoreIdentity;
use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};
use unica_artifact_delivery::HostTarget;
use unica_execution::retained_history::V5ArchiveReadError;
use unica_workspace::state_fs::{self, HistoryNamespaceFence, StateDirectory, StateFile};

/// The immutable v0.17.0 artifacts from b5c5547f. Only the matching launch
/// form on the current host can nominate a predecessor for automatic archival.
fn predecessor(target: HostTarget, packaged: bool) -> Option<CoreIdentity> {
    use HostTarget::*;
    let core = match (target, packaged) {
        (LinuxX64, true) => "bdd5d9d5cc39208e8ad648364c9303dfdbb52b79e3bc70c99c16234866a7cf18",
        (LinuxX64, false) => "c6c84d393730bf5c4111231a50fc625b079ffbfdb653497c8511ded0e5de2da8",
        (DarwinArm64, true) => "5d038e22f2e64283daa3ca5198dbda11b357471a637d16f897a90f851a009b9e",
        (DarwinArm64, false) => "f3d7f079411679709269c89318a59a5e89940764b0ff30c62b0c6132b0b3bc93",
        (WinX64, true) => "1c64be9ff32acc14a86f9de0cd8e3bc0a52d3676330ca4ce58cc3ff61b398d4b",
        (WinX64, false) => "06b129813a97d46dab0bdbda2c083464eee5eaf7208a0f1cb86f447586e3e4d2",
    };
    core.parse().ok()
}

#[cfg(any(test, feature = "test-support"))]
pub fn official_predecessor_for_test(target: HostTarget, packaged: bool) -> Option<CoreIdentity> {
    predecessor(target, packaged)
}

pub(super) fn official_predecessor(own: &CoreIdentity) -> Option<CoreIdentity> {
    if env!("CARGO_PKG_VERSION_MAJOR") != "0" || env!("CARGO_PKG_VERSION_MINOR") != "18" {
        return None;
    }
    let target = HostTarget::current().ok()?;
    let packaged = crate::identity::packaged_history_origin(own)?;
    let origin = predecessor(target, packaged)?;
    (&origin != own).then_some(origin)
}

fn has_namespace(provider: &StateDirectory, origin: &CoreIdentity) -> io::Result<bool> {
    let name = format!("daemon-p5-{origin}");
    let name = OsStr::new(&name);
    if state_fs::history_namespace_fence()? == HistoryNamespaceFence::InPlaceAcl {
        return match state_fs::observe_in_place_history_origin(provider, name) {
            Ok(_) => {
                state_fs::verify_in_place_history_privileges()?;
                state_fs::verify_in_place_history_parent(provider)?;
                Ok(true)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        };
    }
    match provider.retain_directory_child(name) {
        Ok(source) => source.verify_owner_only()?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => {
            // After the atomic exchange this may instead be the refusal marker.
            // Its complete binding is checked against the committed index.
            let file = provider.retain_regular_child(name)?;
            state_fs::verify_state_owner_only(&file.open_retained_handle()?)?;
        }
    }
    Ok(true)
}

pub fn prepare_official_predecessor(
    root: &Path,
    own: &CoreIdentity,
    instance: &str,
    cutoff: Instant,
    capacity: super::CapacityCheck,
) -> io::Result<()> {
    let Some(origin) = official_predecessor(own) else {
        return Ok(());
    };
    let provider = match StateDirectory::open(root) {
        Ok(provider) => provider,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !has_namespace(&provider, &origin)? {
        return Ok(());
    }
    check_time(cutoff)?;
    let vault = location::vault(&provider, true)?;
    let instance = instance
        .parse()
        .map_err(|_| super::invalid("invalid publisher instance"))?;
    publish(
        &provider,
        &vault,
        &origin,
        cutoff,
        capacity,
        Some(refusal::Publisher { own, instance }),
    )
}

// resource-limit: daemon.retained-publication-read-poll
// class: retry
// unit: ms
// scope: request
// value: 100
// resource: Пауза между чтениями атомарного индекса при обновлении с известной сборки.
// status: unproven
// origin: #3392
// problem: Без паузы ожидание файла удерживает ядро процессора.
// on-reach: Проверяется публикация или достигается исходный срок запроса.
const PUBLICATION_POLL: Duration = Duration::from_millis(100);

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Publication {
    Absent,
    Published,
    Pending,
}

/// The cold reader only observes. A proven candidate remains pending until
/// its index and fence agree or the original request deadline expires.
pub(super) fn wait_for_publication(
    provider: &StateDirectory,
    origin: &CoreIdentity,
    request: &RetainedRequest<'_>,
) -> Result<Publication, V5ArchiveReadError> {
    use V5ArchiveReadError::{DeadlineExceeded, InvalidHistory};
    if !has_namespace(provider, origin).map_err(|_| InvalidHistory)? {
        return Ok(Publication::Absent);
    }
    let cutoff = request.cutoff;
    let mut vault = None;
    let mut inspected: Option<StateFile> = None;
    loop {
        check_time(cutoff).map_err(|_| DeadlineExceeded)?;
        if vault.is_none() {
            match location::vault(provider, false) {
                Ok(root) => vault = Some(root),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Err(InvalidHistory),
            }
        }
        if let Some(root) = &vault {
            root.validate_named_identity().map_err(|_| InvalidHistory)?;
            if committed(root, provider, origin, cutoff, &mut inspected)? {
                return Ok(Publication::Published);
            }
            if let Some(negative) = refusal::observe(provider, root, origin, request)? {
                // A different publisher may have just committed a verified archive.
                if committed(root, provider, origin, cutoff, &mut inspected)? {
                    return Ok(Publication::Published);
                }
                // A complete, current census excluded this Task in this origin.
                // A readable route from a different committed archive may remain.
                if negative == V5ArchiveReadError::NotFound {
                    return Ok(Publication::Absent);
                }
                return Err(negative);
            }
        }
        let now = Instant::now();
        if now >= cutoff {
            return Err(DeadlineExceeded);
        }
        if now >= request.wait_until {
            return Ok(Publication::Pending);
        }
        std::thread::sleep(
            PUBLICATION_POLL.min(
                request
                    .wait_until
                    .min(cutoff)
                    .saturating_duration_since(now),
            ),
        );
    }
}

fn committed(
    vault: &StateDirectory,
    provider: &StateDirectory,
    origin: &CoreIdentity,
    cutoff: Instant,
    inspected: &mut Option<StateFile>,
) -> Result<bool, V5ArchiveReadError> {
    use V5ArchiveReadError::{DeadlineExceeded, InvalidHistory};
    const INDEX: &str = "index-v1.json";
    let file = match vault.retain_regular_child(OsStr::new(INDEX)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(InvalidHistory),
    };
    // Index updates replace the entire file. Pin the last unrelated index:
    // polling must not repeatedly parse it or mistake a recycled inode for it.
    if inspected
        .as_ref()
        .is_some_and(|seen| seen.identity() == file.identity())
    {
        return Ok(false);
    }
    let (index, observed, _) = load::<Index>(vault, INDEX, cutoff).map_err(|error| {
        if error.kind() == io::ErrorKind::TimedOut {
            DeadlineExceeded
        } else {
            InvalidHistory
        }
    })?;
    if observed != file.identity() {
        return Ok(false);
    }
    index.validate(provider).map_err(|_| InvalidHistory)?;
    let Some(entry) = index.archives.iter().find(|s| &s.origin.core == origin) else {
        *inspected = Some(file);
        return Ok(false);
    };
    verify_committed_seal(provider, vault, &entry.origin, &entry.digest, cutoff)
        .map_err(|_| InvalidHistory)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(own: &CoreIdentity, cutoff: Instant) -> RetainedRequest<'_> {
        RetainedRequest {
            own,
            instance: uuid::Uuid::new_v4(),
            task: unica_execution_contract::invocation::TaskId::new(),
            workspace_hint: "test",
            wait_until: cutoff,
            cutoff,
        }
    }

    /// rule: INV.PKG.RETAINED-HISTORY-READER
    #[test]
    fn unrelated_names_do_not_make_a_fresh_reader_wait_or_create_history() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        let provider = StateDirectory::open(&path).unwrap();
        std::fs::create_dir(path.join("daemon-p5-unrelated")).unwrap();
        let origin = predecessor(HostTarget::LinuxX64, true).unwrap();
        // Even an already elapsed wait budget is irrelevant on a clean install.
        assert_eq!(
            wait_for_publication(&provider, &origin, &request(&origin, Instant::now())),
            Ok(Publication::Absent)
        );
        assert_eq!(std::fs::read_dir(&path).unwrap().count(), 1);
    }

    /// rule: INV.PKG.RETAINED-HISTORY-READER
    #[test]
    fn unpublished_known_generation_is_not_reported_as_an_unknown_task_at_cutoff() {
        #[cfg(windows)]
        state_fs::disable_restore_privilege_in_history_test_process().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        let provider = StateDirectory::open(&path).unwrap();
        let provider = if state_fs::history_namespace_fence().unwrap()
            == HistoryNamespaceFence::InPlaceAcl
        {
            state_fs::create_history_directory(&provider, OsStr::new("isolated-provider")).unwrap()
        } else {
            provider
        };
        let origin = predecessor(HostTarget::LinuxX64, false).unwrap();
        let source = crate::identity::DaemonStateDirectory::open(provider.path(), &origin).unwrap();
        let contents = || {
            std::fs::read_dir(source.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<std::collections::BTreeSet<_>>()
        };
        let before = contents();
        assert_eq!(
            wait_for_publication(&provider, &origin, &request(&origin, Instant::now())),
            Err(V5ArchiveReadError::DeadlineExceeded)
        );
        assert_eq!(contents(), before);
        assert_eq!(std::fs::read_dir(provider.path()).unwrap().count(), 1);
    }
}
