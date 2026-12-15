//! Ссылки живут в демоне текущего пользователя. После его перезапуска
//! право запуска нельзя восстановить по журналу задач или имени проекта.
use super::v13_infobase_exports::{
    digest_optional_workspace_file, digest_required_workspace_file, CONFIG_NAME, LOCAL_CONFIG_NAME,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const LIFETIME: Duration = Duration::from_secs(300);

#[derive(PartialEq, Eq)]
pub(super) struct Target {
    root: PathBuf,
    config: String,
    local: Option<String>,
}

impl Target {
    pub(super) fn new(root: &Path, config: String, local: Option<String>) -> Self {
        Self {
            root: root.to_owned(),
            config,
            local,
        }
    }

    pub(super) fn current(root: &Path) -> Option<Self> {
        let config = digest_required_workspace_file(root, Path::new(CONFIG_NAME)).ok()?;
        let local = digest_optional_workspace_file(root, Path::new(LOCAL_CONFIG_NAME))
            .ok()?
            .map(|(hash, _)| hash);
        Some(Self::new(root, config, local))
    }
}

struct Receipt {
    target: Target,
    ticket: String,
    received: Instant,
}

static RECEIPTS: LazyLock<Mutex<HashMap<String, Receipt>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn issue(target: Target, ticket: &str) -> Option<String> {
    if ticket.trim().is_empty() || ticket.contains(char::is_control) || ticket.starts_with('-') {
        return None;
    }
    let mut receipts = RECEIPTS.lock().ok()?;
    receipts.retain(|_, receipt| receipt.received.elapsed() < LIFETIME);
    let handle = format!("u_{}", uuid::Uuid::new_v4().simple());
    receipts.insert(
        handle.clone(),
        Receipt {
            target,
            ticket: ticket.to_owned(),
            received: Instant::now(),
        },
    );
    Some(handle)
}

/// Исполнение расходует ссылку до передачи команды. Срок от выдачи,
/// поколение ИБ и сеанс исполнителя перед стартом проверяет раннер.
pub(super) fn resolve(root: &Path, handle: &str, preview: bool) -> Option<String> {
    let target = Target::current(root)?;
    let mut receipts = RECEIPTS.lock().ok()?;
    let receipt = receipts.get(handle)?;
    if receipt.received.elapsed() >= LIFETIME {
        receipts.remove(handle);
        return None;
    }
    if receipt.target != target {
        return None;
    }
    if preview {
        Some(receipt.ticket.clone())
    } else {
        receipts.remove(handle).map(|receipt| receipt.ticket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn linked_receipt_binds_workspace_and_profile_and_is_spent_once() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        for root in [a.path(), b.path()] {
            std::fs::write(root.join(CONFIG_NAME), "format: DESIGNER").unwrap();
        }
        let root = a.path();
        let handle = issue(Target::current(root).unwrap(), "r_private").unwrap();
        assert!(resolve(b.path(), &handle, false).is_none());
        std::fs::write(root.join("Module.bsl"), "later edit").unwrap();
        assert_eq!(resolve(root, &handle, true).as_deref(), Some("r_private"));
        std::thread::scope(|scope| {
            let attempts = [0, 1].map(|_| scope.spawn(|| resolve(root, &handle, false)));
            assert_eq!(
                attempts
                    .into_iter()
                    .filter_map(|a| a.join().unwrap())
                    .count(),
                1
            );
        });
        assert!(resolve(root, &handle, true).is_none());
        let expired = issue(Target::current(root).unwrap(), "r_old").unwrap();
        RECEIPTS.lock().unwrap().get_mut(&expired).unwrap().received -= LIFETIME;
        assert!(resolve(root, &expired, true).is_none());
        let changed = issue(Target::current(root).unwrap(), "r_moved").unwrap();
        std::fs::write(root.join(LOCAL_CONFIG_NAME), "infobases: {}").unwrap();
        assert!(resolve(root, &changed, false).is_none());
    }
}
