//! Persistent parsing history for references in Git source snapshots.
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::Path;
use unica_metadata_designer::remove::reference_query::ReferenceIndex;
use unica_workspace::state_fs::{self, StateDirectory};

// resource-limit: reference-index.history-bytes
// class: retention
// unit: bytes
// scope: source-set
// value: 134217728
// resource: Дисковый снимок разобранных ссылок одного набора исходников.
// status: unproven
// origin: #2168
// problem: произвольный кеш не должен требовать неограниченной памяти
// on-reach: заново извлекаем ссылки из подтверждённых входов
const MAX_HISTORY_BYTES: usize = 128 * 1024 * 1024;

pub(crate) struct IndexHistory {
    directory: StateDirectory,
    name: String,
}

impl IndexHistory {
    pub(crate) fn open(source_root: &Path) -> Option<Self> {
        let path = unica_bootstrap::provider_state_root().ok()?;
        let path = state_fs::state_root_with_resolved_ancestors(&path).ok()?;
        if path.starts_with(source_root) {
            return None;
        }
        let parent = StateDirectory::open_or_create(&path).ok()?;
        let label = OsStr::new("source-reference-index");
        let directory = parent
            .retain_directory_child(label)
            .or_else(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    let _ = state_fs::create_state_directory_child(
                        &parent.open_retained_handle()?,
                        label,
                    );
                    parent.retain_directory_child(label)
                } else {
                    Err(error)
                }
            })
            .ok()?;
        directory.verify_owner_only().ok()?;
        let path_key = unica_workspace::paths::stable_path_identity_bytes(source_root).ok()?;
        let name = format!(
            "git-v2-{}-{:x}.index",
            env!("CARGO_PKG_VERSION"),
            Sha256::digest(path_key)
        );
        Some(Self { directory, name })
    }

    pub(crate) fn read(&self) -> Option<ReferenceIndex> {
        let file = self
            .directory
            .retain_regular_child(OsStr::new(&self.name))
            .ok()?;
        if file.hard_link_count().ok()? != 1 {
            return None;
        }
        state_fs::verify_state_owner_only(&file.open_retained_handle().ok()?).ok()?;
        let bytes = file.read_bounded(MAX_HISTORY_BYTES).ok()?;
        let (checksum, payload) = bytes.split_at_checked(32)?;
        if &Sha256::digest(payload)[..] != checksum {
            return None;
        }
        Some(ReferenceIndex::from_history(payload))
    }

    pub(crate) fn save(&self, index: &ReferenceIndex) {
        let Ok(bytes) = index.snapshot() else {
            return;
        };
        if bytes.len() > MAX_HISTORY_BYTES - 32 || self.directory.verify_owner_only().is_err() {
            return;
        }
        let Ok(parent) = self.directory.open_retained_handle() else {
            return;
        };
        let name = format!(".stage-{}", uuid::Uuid::new_v4());
        let name = OsStr::new(&name);
        let Ok(mut stage) = state_fs::create_state_file_child(&parent, name) else {
            return;
        };
        let Ok(identity) = state_fs::state_file_identity(&stage) else {
            return;
        };
        let written = stage
            .write_all(&Sha256::digest(&bytes))
            .and_then(|()| stage.write_all(&bytes))
            .and_then(|()| stage.sync_all());
        if written
            .and_then(|()| {
                state_fs::replace_state_regular_child(
                    &parent,
                    name,
                    identity,
                    &stage,
                    OsStr::new(&self.name),
                )
            })
            .is_err()
        {
            let _ = state_fs::remove_state_regular_child(&parent, name, identity, &stage);
        }
    }
}

#[cfg(test)]
#[test]
fn index_history_reopens_without_admitting_unverified_edges() {
    let tmp = tempfile::tempdir().unwrap();
    let parent = StateDirectory::open(&tmp.path().canonicalize().unwrap()).unwrap();
    let label = OsStr::new("reference-cache");
    state_fs::create_state_directory_child(&parent.open_retained_handle().unwrap(), label).unwrap();
    let directory = parent.retain_directory_child(label).unwrap();
    let history = IndexHistory {
        directory,
        name: "fixture.json".to_owned(),
    };
    let path = Path::new("CommonModules/Calls/Ext/Module.bsl");
    let bytes = b"Catalogs.Item.EmptyRef();";
    let mut before = ReferenceIndex::default();
    before.replace(path, bytes);
    history.save(&before);
    let mut after = history.read().expect("published history must be reusable");
    assert!(after
        .candidates_for("Catalog", "Item", &[])
        .unwrap()
        .is_empty());
    after.replace(path, bytes);
    assert_eq!(
        after.candidates_for("Catalog", "Item", &[]).unwrap(),
        [path].into()
    );
}
