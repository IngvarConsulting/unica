//! A v5 namespace can be discarded only when it consists of unused store scaffolding.
//! A single record, including an ACK or a handoff intent, keeps the original bytes.
use std::collections::BTreeSet;
use std::io::{self, Read};
use unica_workspace::state_fs::{
    is_file_lock_contended, open_state_directory_child, open_state_regular_child,
    state_ownership_locks_pin_their_directory, verify_state_owner_only, StateHandle,
    StateRemovalInventory,
};

pub(super) type CapacitySnapshotCheck = fn(&StateHandle) -> io::Result<bool>;

#[derive(Clone, Copy)]
pub(super) enum Location {
    Namespace,
    Trash,
}

#[derive(Clone, Copy)]
enum Directory {
    Root,
    Authority,
    Receipts,
    Empty,
    Tasks,
    Lifecycle,
    Capacity,
}

pub(super) fn vacant_inventory(
    root: &StateHandle,
    capacity: CapacitySnapshotCheck,
    location: Location,
) -> io::Result<Option<StateRemovalInventory>> {
    let mut inventory = StateRemovalInventory::default();
    match inspect(root, Directory::Root, capacity, location, &mut inventory) {
        Ok(()) => Ok(Some(inventory)),
        Err(Stop::InUse) => Ok(None),
        Err(Stop::Inspect(error)) => Err(error),
    }
}

enum Stop {
    InUse,
    Inspect(io::Error),
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self::Inspect(error)
    }
}

fn inspect(
    dir: &StateHandle,
    kind: Directory,
    capacity: CapacitySnapshotCheck,
    location: Location,
    inventory: &mut StateRemovalInventory,
) -> Result<(), Stop> {
    use Directory::*;
    verify_state_owner_only(dir)?;
    // In particular a timed-out startup can release the stable authority before
    // its ledger actor exits. The stores lock their inode or their Windows file.
    let independent_owner = matches!(kind, Receipts | Tasks | Lifecycle | Capacity);
    if independent_owner && !state_ownership_locks_pin_their_directory() && !claim_idle_store(dir)?
    {
        return Err(Stop::InUse);
    }
    let mut roles = BTreeSet::new();
    dir.visit_immediate_names(|name| -> Result<(), Stop> {
        let interrupted = match location {
            Location::Trash => StateRemovalInventory::original_name(&name),
            Location::Namespace => None,
        };
        let role = interrupted.or(name.to_str()).ok_or(Stop::InUse)?;
        if !roles.insert(role.to_owned()) {
            // A new entry already occupies the place of an interrupted removal.
            return Err(Stop::InUse);
        }
        let child = match (kind, role) {
            (Root, ".receipt-authority") => Authority,
            (Root, "receipts") => Receipts,
            (Root, "tasks") => Tasks,
            (Root, "task-lifecycle-links") => Lifecycle,
            (Root, "capacity-observation") => Capacity,
            (Root, "project-health") | (Receipts, "active") => Empty,
            (Receipts, "generation") => {
                // Even an empty active set after execution may have lost its dedup trace.
                let mut file = open_state_regular_child(dir, &name)?;
                inventory.observe(dir, &name, &file)?;
                verify_state_owner_only(&file)?;
                if file.metadata()?.len() == 2 {
                    let mut bytes = [0; 2];
                    file.read_exact(&mut bytes)?;
                    if &bytes == b"0\n" {
                        return Ok(());
                    }
                }
                return Err(Stop::InUse);
            }
            (Capacity, "snapshot-v1.json") => {
                let file = open_state_regular_child(dir, &name)?;
                inventory.observe(dir, &name, &file)?;
                return if capacity(&file)? {
                    Ok(())
                } else {
                    Err(Stop::InUse)
                };
            }
            (Root, ".daemon-spawn.lock")
            | (Authority, ".receipt-authority.lock")
            | (Receipts, ".receipt-ledger.lock")
            | (Tasks, ".task-store-v5.lock")
            | (Lifecycle, ".task-lifecycle-link-v5.lock")
            | (Capacity, ".capacity-writer.lock") => {
                let lock = open_state_regular_child(dir, &name)?;
                inventory.observe(dir, &name, &lock)?;
                verify_state_owner_only(&lock)?;
                if independent_owner
                    && state_ownership_locks_pin_their_directory()
                    && !claim_idle_store(&lock)?
                {
                    return Err(Stop::InUse);
                }
                return if lock.metadata()?.len() == 0 {
                    Ok(())
                } else {
                    Err(Stop::InUse)
                };
            }
            _ => return Err(Stop::InUse),
        };
        let directory = open_state_directory_child(dir, &name)?;
        inventory.observe(dir, &name, &directory)?;
        // A nested directory is staged only after its last child has been removed.
        let child = if interrupted.is_some() { Empty } else { child };
        inspect(&directory, child, capacity, location, inventory)
    })
}

fn claim_idle_store(object: &StateHandle) -> io::Result<bool> {
    match object.try_lock_exclusive() {
        Ok(()) => Ok(true),
        Err(error) if is_file_lock_contended(&error) => Ok(false),
        Err(error) => Err(error),
    }
}
