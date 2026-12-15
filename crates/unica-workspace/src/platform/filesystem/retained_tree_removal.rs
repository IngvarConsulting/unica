use super::{
    create_owner_only_directory_child, file_identity, file_stamp, FileIdentity, FileStamp,
    RetainedChildCapability, RetainedDirectoryCapability, RetainedDirectoryCapabilityInner,
    RetainedDirectoryParent,
};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const QUARANTINE_NAME: &str = ".fetch-cleanup";
const INSPECTED_STAGE_PREFIX: &str = ".unica-gc-";

// A stage names the physical object moved into it and the semantic role the
// owner must check again on restart. The nonce is fresh for every move.
fn stage_fields(name: &OsStr) -> Option<(&str, &str)> {
    let fields = name.to_str()?.strip_prefix(INSPECTED_STAGE_PREFIX)?;
    let (identity, rest) = fields.split_once('-')?;
    if identity.len() != 32
        || !identity
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let nonce = rest.get(..36)?;
    let uuid = uuid::Uuid::parse_str(nonce).ok()?;
    if uuid.get_variant() != uuid::Variant::RFC4122
        || uuid.get_version_num() != 4
        || uuid.to_string() != nonce
    {
        return None;
    }
    let role = rest.get(36..)?.strip_prefix('-')?;
    valid_role(role).then_some((identity, role))
}

fn valid_role(role: &str) -> bool {
    !matches!(role, "" | "." | "..")
        && !role.starts_with(INSPECTED_STAGE_PREFIX)
        && role
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

pub(crate) fn original_name(name: &OsStr) -> Option<&str> {
    stage_fields(name).map(|(_, role)| role)
}

#[cfg(unix)]
fn inspected_stage_name(actual: &OsStr, identity: FileIdentity) -> io::Result<OsString> {
    let role = original_name(actual)
        .or_else(|| actual.to_str().filter(|role| valid_role(role)))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid inspected cleanup name",
            )
        })?;
    let identity = uuid::Uuid::from_bytes(identity.stable_bytes()).simple();
    Ok(format!(
        "{INSPECTED_STAGE_PREFIX}{identity}-{}-{role}",
        uuid::Uuid::new_v4()
    )
    .into())
}

#[derive(Debug)]
pub struct StateTreeRemovalError {
    error: io::Error,
    preserved_path: Option<PathBuf>,
}

impl StateTreeRemovalError {
    pub(crate) fn new(error: io::Error, retained: &RetainedDirectoryCapability) -> Self {
        Self {
            error,
            preserved_path: retained
                .validate_named_identity()
                .ok()
                .map(|()| retained.path().to_path_buf()),
        }
    }

    pub fn preserved_path(&self) -> Option<&Path> {
        self.preserved_path.as_deref()
    }
}

impl From<io::Error> for StateTreeRemovalError {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            preserved_path: None,
        }
    }
}

impl std::fmt::Display for StateTreeRemovalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(formatter)
    }
}

impl std::error::Error for StateTreeRemovalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

pub(crate) fn remove(
    parent: &RetainedDirectoryCapability,
    name: &OsStr,
    expected: &RetainedDirectoryCapability,
) -> Result<(), StateTreeRemovalError> {
    parent
        .validate_named_identity()
        .and_then(|()| expected.validate_named_identity())
        .map_err(|error| StateTreeRemovalError::new(error, expected))?;

    let quarantine =
        open_quarantine(parent).map_err(|error| StateTreeRemovalError::new(error, expected))?;
    let payload =
        match parent.move_directory_child_no_replace_observed(name, expected, &quarantine, name) {
            Ok(payload) => payload,
            Err(failure) => {
                let (error, artifact) = failure.into_parts();
                if let Some((artifact, _, _)) = artifact {
                    if artifact.identity() == expected.identity() {
                        return Err(StateTreeRemovalError::new(error, &artifact));
                    }
                    // An observed successor belongs to someone else. Leave its
                    // containing quarantine alone when restoration was uncertain.
                    return Err(StateTreeRemovalError::new(error, expected));
                }
                return Err(StateTreeRemovalError::new(error, expected));
            }
        };

    // A stage's creation descriptor on Windows cannot enumerate its entries.
    // Reopening the already-moved directory does not confer new authority.
    remove_payload(&quarantine, name, &payload, None)
}

fn remove_payload(
    quarantine: &RetainedDirectoryCapability,
    name: &OsStr,
    expected: &RetainedDirectoryCapability,
    inspected: Option<InspectedChildren>,
) -> Result<(), StateTreeRemovalError> {
    quarantine
        .retain_directory_child(name)
        .and_then(|reopened| {
            if reopened.identity() != expected.identity() {
                return Err(io::Error::other(
                    "retained cleanup directory changed after moving",
                ));
            }
            remove_quarantined_tree(reopened, inspected)
        })
        .map_err(|error| StateTreeRemovalError::new(error, expected))
}

pub(crate) fn remove_inspected(
    parent: &RetainedDirectoryCapability,
    name: &OsStr,
    expected: &RetainedDirectoryCapability,
    inspected: InspectedChildren,
) -> io::Result<()> {
    super::verify_owner_only_acl(&expected.retained.directory)?;
    remove_payload(parent, name, expected, Some(inspected)).map_err(|failure| failure.error)
}

pub(crate) fn resume(
    parent: &RetainedDirectoryCapability,
    name: &OsStr,
    expected: &RetainedDirectoryCapability,
) -> Result<(), StateTreeRemovalError> {
    let quarantine =
        retain_quarantine(parent).map_err(|error| StateTreeRemovalError::new(error, expected))?;
    remove_payload(&quarantine, name, expected, None)
}

pub(crate) fn retain_quarantine(
    parent: &RetainedDirectoryCapability,
) -> io::Result<RetainedDirectoryCapability> {
    let quarantine = parent.retain_directory_child(OsStr::new(QUARANTINE_NAME))?;
    verify_quarantine(&quarantine)?;
    Ok(quarantine)
}

pub(crate) fn open_quarantine(
    parent: &RetainedDirectoryCapability,
) -> io::Result<RetainedDirectoryCapability> {
    let name = OsStr::new(QUARANTINE_NAME);
    let quarantine = match create_quarantine(parent, name) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return retain_quarantine(parent)
        }
        result => result?,
    };
    verify_quarantine(&quarantine)?;
    Ok(quarantine)
}

fn verify_quarantine(quarantine: &RetainedDirectoryCapability) -> io::Result<()> {
    quarantine.validate_named_identity()?;
    super::verify_owner_only_acl(&quarantine.retained.directory)
}

fn create_quarantine(
    parent: &RetainedDirectoryCapability,
    name: &OsStr,
) -> io::Result<RetainedDirectoryCapability> {
    let directory = create_owner_only_directory_child(&parent.retained.directory, name)?;
    let identity = super::file_identity(&directory)?;
    Ok(RetainedDirectoryCapability {
        path: parent.path().join(name),
        retained: Arc::new(RetainedDirectoryCapabilityInner {
            directory,
            identity,
        }),
        parent: Some(Arc::new(RetainedDirectoryParent {
            directory: parent.clone(),
            name: name.to_os_string(),
        })),
    })
}

#[derive(Debug, Default)]
pub(crate) struct InspectedChildren(BTreeMap<FileIdentity, BTreeMap<OsString, InspectedChild>>);

impl InspectedChildren {
    pub(crate) fn observe(&mut self, parent: &File, name: &OsStr, child: &File) -> io::Result<()> {
        let identity = file_identity(child)?;
        let role = if let Some((encoded, role)) = stage_fields(name) {
            if uuid::Uuid::from_bytes(identity.stable_bytes())
                .simple()
                .to_string()
                != encoded
            {
                return Err(io::Error::other(
                    "inspected cleanup stage refers to another object",
                ));
            }
            OsStr::new(role)
        } else {
            name
        };
        let stamp = if child.metadata()?.is_file() {
            Some(file_stamp(child)?)
        } else {
            None
        };
        let children = self.0.entry(file_identity(parent)?).or_default();
        if children
            .keys()
            .any(|other| original_name(other).map(OsStr::new).unwrap_or(other) == role)
        {
            return Err(io::Error::other(
                "duplicate entry in the inspected cleanup directory",
            ));
        }
        children.insert(
            name.to_owned(),
            InspectedChild {
                identity,
                _anchor: child.try_clone()?,
                stamp,
            },
        );
        Ok(())
    }
}

#[derive(Debug)]
struct InspectedChild {
    identity: FileIdentity,
    // Keep the approved object alive so an inode or file index cannot be reused.
    _anchor: File,
    stamp: Option<FileStamp>,
}

impl InspectedChild {
    fn verify_file(&self, file: &File) -> io::Result<()> {
        if Some(file_stamp(file)?) != self.stamp {
            return Err(io::Error::other("inspected cleanup file was modified"));
        }
        Ok(())
    }
}

struct OpenDirectory {
    directory: RetainedDirectoryCapability,
    children: std::vec::IntoIter<(OsString, FileIdentity)>,
}

impl OpenDirectory {
    fn open(
        directory: RetainedDirectoryCapability,
        inspected: Option<&InspectedChildren>,
    ) -> io::Result<Self> {
        directory.validate_named_identity()?;
        let expected = inspected.and_then(|seen| seen.0.get(&directory.identity()));
        let mut children = Vec::new();
        directory.visit_immediate_names(|name| {
            if inspected.is_some() {
                let child = expected
                    .and_then(|entries| entries.get(&name))
                    .ok_or_else(|| {
                        io::Error::other("uninspected entry in the cleanup directory")
                    })?;
                children.push((name, child.identity));
                return Ok(());
            }
            let child = directory.retain_immediate_child_nofollow(&name)?;
            let identity = match child {
                RetainedChildCapability::Directory(child) => child.identity(),
                RetainedChildCapability::RegularFile(file) => file.identity,
                RetainedChildCapability::ReparsePoint | RetainedChildCapability::Unsupported => {
                    return Err(io::Error::other(format!(
                        "unexpected entry {} in the retained cleanup directory",
                        Path::new(&name).display()
                    )));
                }
            };
            children.push((name, identity));
            Ok::<_, io::Error>(())
        })?;
        if expected.is_some_and(|entries| entries.len() != children.len()) {
            return Err(io::Error::other("an inspected cleanup entry is missing"));
        }
        Ok(Self {
            directory,
            children: children.into_iter(),
        })
    }
}

fn remove_quarantined_tree(
    directory: RetainedDirectoryCapability,
    mut inspected: Option<InspectedChildren>,
) -> io::Result<()> {
    let mut parents = vec![OpenDirectory::open(directory, inspected.as_ref())?];
    while let Some(parent) = parents.last_mut() {
        parent.directory.validate_named_identity()?;
        let Some((name, expected)) = parent.children.next() else {
            let finished = parents.pop().expect("cleanup has a current directory");
            if parents.is_empty() {
                // The payload name is already inside the owner-only directory.
                finished.directory.remove_empty_named_identity_relative()?;
            } else {
                #[cfg(unix)]
                if inspected.is_some() {
                    let directory = finished.directory;
                    let name = directory
                        .path()
                        .file_name()
                        .ok_or_else(|| io::Error::other("cleanup directory has no child name"))?;
                    let stage = inspected_stage_name(name, directory.identity())?;
                    directory.remove_empty_named_identity_relative_for_retained_apply(&stage)?;
                    continue;
                }
                finished
                    .directory
                    .remove_empty_named_identity_relative_for_retained_apply(&private_name())?;
            }
            continue;
        };
        let named = parent.directory.retain_immediate_child_nofollow(&name)?;
        let observed = if let Some(seen) = &mut inspected {
            Some(
                seen.0
                    .get_mut(&parent.directory.identity())
                    .and_then(|children| children.remove(&name))
                    .ok_or_else(|| io::Error::other("missing cleanup approval"))?,
            )
        } else {
            None
        };
        match named {
            RetainedChildCapability::Directory(child) if child.identity() == expected => {
                parents.push(OpenDirectory::open(child, inspected.as_ref())?);
            }
            RetainedChildCapability::RegularFile(file) if file.identity == expected => {
                if let Some(item) = observed {
                    item.verify_file(&file.file)?;
                    #[cfg(unix)]
                    {
                        let stage = inspected_stage_name(&name, file.identity)?;
                        super::remove_regular_child_via_quarantine(
                            &parent.directory.retained.directory,
                            &name,
                            file.identity,
                            &file.file,
                            &stage,
                        )?;
                        continue;
                    }
                }
                file.remove_named_identity_relative_for_retained_apply(&private_name())?;
            }
            _ => {
                return Err(io::Error::other(format!(
                    "entry {} changed in the retained cleanup directory",
                    Path::new(&name).display()
                )));
            }
        }
    }
    Ok(())
}

fn private_name() -> OsString {
    format!(".cleanup-{}", uuid::Uuid::new_v4().simple()).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::filesystem::set_after_retained_directory_move_hook;
    use std::fs;

    fn fixture() -> (
        tempfile::TempDir,
        RetainedDirectoryCapability,
        RetainedDirectoryCapability,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        fs::create_dir_all(root.join("snapshot/nested")).unwrap();
        fs::write(root.join("snapshot/nested/Module.bsl"), b"module").unwrap();
        let parent = RetainedDirectoryCapability::open(&root).unwrap();
        let snapshot = parent
            .retain_directory_child(OsStr::new("snapshot"))
            .unwrap();
        (temp, parent, snapshot)
    }

    #[test]
    fn a_successor_at_the_public_name_survives_quarantined_cleanup() {
        let (_temp, parent, snapshot) = fixture();
        let public = snapshot.path().to_path_buf();
        let successor = public.clone();
        set_after_retained_directory_move_hook(move || {
            fs::create_dir(&successor)?;
            fs::write(successor.join("foreign.txt"), b"keep")
        });

        remove(&parent, OsStr::new("snapshot"), &snapshot).unwrap();

        assert_eq!(fs::read(public.join("foreign.txt")).unwrap(), b"keep");
        assert_eq!(
            fs::read_dir(parent.path().join(QUARANTINE_NAME))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn a_late_failure_reports_the_verified_quarantine_without_deleting_the_tree() {
        let (_temp, parent, snapshot) = fixture();
        set_after_retained_directory_move_hook(|| Err(io::Error::other("observation failed")));

        let error = remove(&parent, OsStr::new("snapshot"), &snapshot).unwrap_err();

        let location = error.preserved_path().unwrap();
        assert_ne!(location, snapshot.path());
        assert!(location.starts_with(parent.path()));
        assert!(!snapshot.path().exists());
        assert_eq!(
            fs::read(location.join("nested/Module.bsl")).unwrap(),
            b"module"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let private = location.parent().unwrap();
            assert_eq!(
                fs::metadata(private).unwrap().permissions().mode() & 0o077,
                0
            );
        }
    }

    #[test]
    fn a_stale_admission_cannot_remove_a_foreign_directory_or_report_its_path() {
        let (_temp, parent, snapshot) = fixture();
        let original = parent.path().join("original");
        fs::rename(snapshot.path(), &original).unwrap();
        fs::create_dir(snapshot.path()).unwrap();
        fs::write(snapshot.path().join("foreign.txt"), b"keep").unwrap();

        let error = remove(&parent, OsStr::new("snapshot"), &snapshot).unwrap_err();

        assert!(error.preserved_path().is_none());
        assert_eq!(
            fs::read(snapshot.path().join("foreign.txt")).unwrap(),
            b"keep"
        );
        assert_eq!(
            fs::read(original.join("nested/Module.bsl")).unwrap(),
            b"module"
        );
    }

    /// rule: INV.RUNTIME.DAEMON-STATE-COLLECTION
    #[test]
    fn inspected_trash_keeps_successors_late_names_and_changed_bytes() -> io::Result<()> {
        use crate::state_fs::{
            create_state_directory_child, create_state_file_child, StateDirectory,
            StateRemovalInventory,
        };

        let temp = tempfile::tempdir()?;
        let parent = StateDirectory::open(&temp.path().canonicalize()?)?;
        let parent_handle = parent.open_retained_handle()?;
        for change in ["root", "file", "new-name", "new-bytes", "unchanged"] {
            let name = OsStr::new(change);
            let root = create_state_directory_child(&parent_handle, name)?;
            let expected = parent.retain_directory_child(name)?;
            let mut inventory = StateRemovalInventory::default();
            let file_name = OsStr::new("record");
            let record = expected.path().join(file_name);
            if change != "root" {
                let file = create_state_file_child(&root, file_name)?;
                inventory.observe(&root, file_name, &file)?;
            }
            drop(root);
            match change {
                "root" => {
                    fs::rename(expected.path(), parent.path().join("original"))?;
                    fs::create_dir(expected.path())?;
                    fs::write(&record, b"successor")?;
                }
                "file" => {
                    fs::rename(&record, parent.path().join("original-record"))?;
                    fs::write(&record, b"successor")?;
                }
                "new-name" => fs::write(expected.path().join("late"), b"successor")?,
                "new-bytes" => fs::write(&record, b"successor")?,
                _ => (),
            }
            let result = parent.remove_inspected_child(name, &expected, inventory);
            if change == "unchanged" {
                result?;
                assert!(!expected.path().exists());
            } else {
                assert!(result.is_err(), "{change}");
                let kept = if change == "new-name" {
                    expected.path().join("late")
                } else {
                    record
                };
                assert_eq!(fs::read(kept)?, b"successor", "{change}");
            }
        }
        assert!(!parent.path().join(QUARANTINE_NAME).exists());
        Ok(())
    }

    #[cfg(unix)]
    /// rule: INV.RUNTIME.DAEMON-STATE-COLLECTION
    #[test]
    fn interrupted_inspected_file_resumes_with_one_private_move() -> io::Result<()> {
        use crate::platform::filesystem::{
            create_owner_only_file_child, move_regular_child_to_quarantine,
            run_before_identity_bound_cleanup_mutation_hook,
            set_before_identity_bound_cleanup_mutation_hook,
        };
        use std::cell::Cell;
        use std::rc::Rc;

        let temp = tempfile::tempdir()?;
        let parent = RetainedDirectoryCapability::open(&temp.path().canonicalize()?)?;
        let trash = OsStr::new("trash");
        let root = create_owner_only_directory_child(&parent.retained.directory, trash)?;
        let expected = parent.retain_directory_child(trash)?;
        let role = OsStr::new("generation");
        let file = create_owner_only_file_child(&root, role)?;
        let identity = file_identity(&file)?;
        let stage = inspected_stage_name(role, identity)?;

        // Stop at the production boundary immediately after moving and observing the file.
        drop(move_regular_child_to_quarantine(
            &root, role, identity, &file, &stage,
        )?);
        drop(file);
        let names = fs::read_dir(expected.path())?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        assert_eq!(names.as_slice(), std::slice::from_ref(&stage));
        assert_eq!(original_name(&stage), Some("generation"));
        let next = inspected_stage_name(&stage, identity)?;
        assert_ne!(stage, next);
        assert_eq!(original_name(&next), Some("generation"));

        let mut inspected = InspectedChildren::default();
        inspected.observe(
            &root,
            &stage,
            &super::super::open_regular_child_nofollow(&root, &stage)?,
        )?;
        let moves = Rc::new(Cell::new(0));
        let counted = Rc::clone(&moves);
        set_before_identity_bound_cleanup_mutation_hook(move || {
            counted.set(1);
            set_before_identity_bound_cleanup_mutation_hook(move || counted.set(2));
        });
        let result = remove_inspected(&parent, trash, &expected, inspected);
        let actual_moves = moves.get();
        run_before_identity_bound_cleanup_mutation_hook(); // clear any remaining one-shot hook
        result?;
        assert_eq!(actual_moves, 1);
        assert!(!expected.path().exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_shared_quarantine_is_refused_without_moving_the_snapshot() {
        use std::os::unix::fs::PermissionsExt;

        let (_temp, parent, snapshot) = fixture();
        let location = parent.path().join(QUARANTINE_NAME);
        fs::create_dir(&location).unwrap();
        fs::set_permissions(&location, fs::Permissions::from_mode(0o777)).unwrap();
        fs::write(location.join("foreign.txt"), b"keep").unwrap();

        let error = remove(&parent, OsStr::new("snapshot"), &snapshot).unwrap_err();

        assert_eq!(error.preserved_path(), Some(snapshot.path()));
        assert_eq!(
            fs::read(snapshot.path().join("nested/Module.bsl")).unwrap(),
            b"module"
        );
        assert_eq!(fs::read(location.join("foreign.txt")).unwrap(), b"keep");
    }
}
