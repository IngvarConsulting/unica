//! Continuous read/handle oplocks on files already opened by the workspace.
//! Each checkpoint validates the old request's terminal status for every
//! dependency. A queued notification alone cannot certify a clean generation.

use super::{file_identity, windows_file_information, FileIdentity};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{addr_of, addr_of_mut, null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use windows_sys::Win32::Foundation::{
    ERROR_IO_PENDING, INVALID_HANDLE_VALUE, STATUS_OPLOCK_SWITCHED_TO_NEW_HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::{
    ReOpenFile, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_OVERLAPPED, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_REQUEST_OPLOCK, OPLOCK_LEVEL_CACHE_HANDLE, OPLOCK_LEVEL_CACHE_READ,
    REQUEST_OPLOCK_CURRENT_VERSION, REQUEST_OPLOCK_INPUT_BUFFER, REQUEST_OPLOCK_INPUT_FLAG_REQUEST,
    REQUEST_OPLOCK_OUTPUT_BUFFER,
};
use windows_sys::Win32::System::IO::{
    CreateIoCompletionPort, DeviceIoControl, GetQueuedCompletionStatus, PostQueuedCompletionStatus,
    OVERLAPPED,
};

const RH: u32 = OPLOCK_LEVEL_CACHE_READ | OPLOCK_LEVEL_CACHE_HANDLE;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Ord, PartialOrd)]
pub(crate) struct ChangeGuardId(u64);

impl ChangeGuardId {
    fn next() -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .ok()
            .map(Self)
    }
}

// Windows returns the address of the leading OVERLAPPED in each IOCP packet.
#[repr(C)]
struct Request {
    overlapped: OVERLAPPED,
    input: REQUEST_OPLOCK_INPUT_BUFFER,
    output: REQUEST_OPLOCK_OUTPUT_BUFFER,
    id: ChangeGuardId,
}

struct Lease {
    file: File,
    request: usize,
}

#[derive(Default)]
struct State {
    leases: HashMap<ChangeGuardId, Lease>,
    transfers: HashMap<usize, mpsc::Sender<(ChangeGuardId, bool)>>,
    pending: usize,
    stopping: bool,
}

struct Completions {
    port: OwnedHandle,
    state: Mutex<State>,
}

impl Completions {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn run(&self) {
        loop {
            let mut overlap = null_mut();
            let mut bytes = 0;
            let mut key = 0;
            // A finite idle wait also permits shutdown if posting a wake packet fails.
            let idle = std::time::Duration::from_secs(1);
            // SAFETY: this owner holds the port throughout the worker's lifetime.
            let ok = unsafe {
                GetQueuedCompletionStatus(
                    self.port.as_raw_handle(),
                    &mut bytes,
                    &mut key,
                    &mut overlap,
                    idle.as_millis() as u32,
                )
            };
            let mut state = self.lock();
            if !overlap.is_null() {
                // SAFETY: the private port only receives null wakeups and one
                // completion per accepted Request. Its boxed storage stays at
                // this address, owned by the pending I/O, until this dequeue.
                let request = unsafe { Box::from_raw(overlap.cast::<Request>()) };
                state.pending -= 1;
                let switched = ok != 0
                    && request.overlapped.Internal == STATUS_OPLOCK_SWITCHED_TO_NEW_HANDLE as usize
                    && request.output.OriginalOplockLevel == RH
                    && request.output.NewOplockLevel == RH
                    && request.output.Flags == 0;
                if !switched {
                    // Closing the handle releases a rename waiting for its RH break.
                    state.leases.remove(&request.id);
                }
                if let Some(reply) = state.transfers.remove(&(overlap as usize)) {
                    let _ = reply.send((request.id, switched));
                }
            }
            if state.stopping && state.pending == 0 {
                return;
            }
        }
    }
}

pub(crate) struct WindowsChangeGuard {
    completions: Arc<Completions>,
    worker: Option<JoinHandle<()>>,
    limit: usize,
}

impl WindowsChangeGuard {
    pub(crate) fn new(limit: usize) -> io::Result<Self> {
        // SAFETY: INVALID_HANDLE_VALUE and a null port request a fresh private port.
        let port = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, null_mut(), 0, 1) };
        if port.is_null() {
            return Err(io::Error::last_os_error());
        }
        let completions = Arc::new(Completions {
            // SAFETY: the successful call transfers ownership of the new port.
            port: unsafe { OwnedHandle::from_raw_handle(port) },
            state: Mutex::default(),
        });
        let reader = Arc::clone(&completions);
        let worker = thread::Builder::new()
            .name("workspace-file-changes".into())
            .spawn(move || reader.run())?;
        Ok(Self {
            completions,
            worker: Some(worker),
            limit,
        })
    }

    /// Arm before reading this file or enumerating this directory. The caller
    /// retains responsibility for the path binding, ancestors and access policy.
    pub(crate) fn track(&mut self, source: &File, expected: FileIdentity) -> Option<ChangeGuardId> {
        if self.completions.lock().leases.len() >= self.limit {
            return None;
        }
        super::windows_history::verify_local_ntfs(source).ok()?;
        let file = reopen(source, expected)?;
        let id = ChangeGuardId::next()?;
        // SAFETY: both handles are live, and the fresh file has no previous port.
        if unsafe {
            CreateIoCompletionPort(
                file.as_raw_handle(),
                self.completions.port.as_raw_handle(),
                0,
                0,
            )
        }
        .is_null()
        {
            return None;
        }
        let mut state = self.completions.lock();
        if state.pending >= self.limit.saturating_mul(2) {
            return None;
        }
        let request = state.request(&file, id)?;
        state.leases.insert(id, Lease { file, request });
        Some(id)
    }

    /// Returns dependencies whose continuity at the start of this sweep could
    /// not be established. Each source must already have been read under its lease.
    pub(crate) fn checkpoint(&mut self, ids: &[ChangeGuardId]) -> Vec<ChangeGuardId> {
        let (send, replies) = mpsc::channel();
        for &id in ids {
            let mut state = self.completions.lock();
            let Some(mut lease) = state.leases.remove(&id) else {
                continue;
            };
            if state.pending >= self.limit.saturating_mul(2) {
                continue;
            }
            if let Some(next) = state.request(&lease.file, id) {
                state.transfers.insert(lease.request, send.clone());
                lease.request = next;
                state.leases.insert(id, lease);
            }
        }
        drop(send);
        let confirmed: HashSet<_> = replies
            .into_iter()
            .filter_map(|(id, switched)| switched.then_some(id))
            .collect();
        ids.iter()
            .copied()
            .filter(|id| !confirmed.contains(id))
            .collect()
    }

    pub(crate) fn forget(&mut self, id: ChangeGuardId) {
        let (send, receipt) = mpsc::channel();
        {
            let mut state = self.completions.lock();
            let Some(lease) = state.leases.remove(&id) else {
                return;
            };
            state.transfers.insert(lease.request, send);
        }
        let _ = receipt.recv();
    }
}

impl State {
    fn request(&mut self, file: &File, id: ChangeGuardId) -> Option<usize> {
        // A new name outside the watched tree can leave this stream's RH lease intact.
        let info = windows_file_information(file).ok()?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 && info.nNumberOfLinks != 1)
        {
            return None;
        }
        let request = Box::into_raw(Box::new(Request {
            // SAFETY: the API requires a zero-initialized OVERLAPPED and writes the output.
            overlapped: unsafe { zeroed() },
            input: REQUEST_OPLOCK_INPUT_BUFFER {
                StructureVersion: REQUEST_OPLOCK_CURRENT_VERSION as u16,
                StructureLength: size_of::<REQUEST_OPLOCK_INPUT_BUFFER>() as u16,
                RequestedOplockLevel: RH,
                Flags: REQUEST_OPLOCK_INPUT_FLAG_REQUEST,
            },
            // SAFETY: all fields are integers and zero is valid for each.
            output: unsafe { zeroed() },
            id,
        }));
        // SAFETY: all input, output and OVERLAPPED storage belongs to the heap
        // allocation. Only the IOCP worker reclaims it after accepted I/O.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_REQUEST_OPLOCK,
                addr_of!((*request).input).cast(),
                size_of::<REQUEST_OPLOCK_INPUT_BUFFER>() as u32,
                addr_of_mut!((*request).output).cast(),
                size_of::<REQUEST_OPLOCK_OUTPUT_BUFFER>() as u32,
                null_mut(),
                addr_of_mut!((*request).overlapped),
            )
        };
        if ok == 0 && io::Error::last_os_error().raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            // SAFETY: a synchronous error did not submit an I/O completion packet.
            unsafe { drop(Box::from_raw(request)) };
            return None;
        }
        // A synchronous success also posts a packet. Only IO_PENDING grants the lease.
        self.pending += 1;
        (ok == 0).then_some(request as usize)
    }
}

fn reopen(source: &File, expected: FileIdentity) -> Option<File> {
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdType, OpenFileById, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0,
    };
    let original = windows_file_information(source).ok()?;
    if original.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }
    let sharing = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let flags = FILE_FLAG_OVERLAPPED | FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    let raw = if original.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        let id = u64::from(original.nFileIndexHigh) << 32 | u64::from(original.nFileIndexLow);
        let descriptor = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: id as i64 },
        };
        // SAFETY: the directory handle pins its ID and selects its own local volume.
        unsafe {
            OpenFileById(
                source.as_raw_handle(),
                &descriptor,
                0,
                sharing,
                null(),
                flags,
            )
        }
    } else {
        // SAFETY: reopen the same file stream, without resolving an ambient path.
        unsafe { ReOpenFile(source.as_raw_handle(), 0, sharing, flags) }
    };
    if raw == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: both calls return an independently owned handle on success.
    let file = unsafe { File::from_raw_handle(raw) };
    let attributes = windows_file_information(&file).ok()?.dwFileAttributes;
    (attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 && file_identity(&file).ok()? == expected)
        .then_some(file)
}

impl Drop for WindowsChangeGuard {
    fn drop(&mut self) {
        {
            let mut state = self.completions.lock();
            state.stopping = true;
            state.leases.clear();
        }
        // SAFETY: the live port accepts a private null wakeup. The worker
        // also checks for shutdown on timeout and drains every outstanding IRP.
        unsafe { PostQueuedCompletionStatus(self.completions.port.as_raw_handle(), 0, 0, null()) };
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;
    use std::path::Path;

    fn arm(guard: &mut WindowsChangeGuard, file: &File) -> ChangeGuardId {
        guard.track(file, file_identity(file).unwrap()).unwrap()
    }

    fn directory(path: &Path) -> File {
        super::super::open_absolute_directory_path_nofollow(path).unwrap()
    }

    #[test]
    fn ordinary_file_writes_invalidate_only_the_changed_file() {
        let temp = tempfile::tempdir().unwrap();
        let x = temp.path().join("x.xml");
        let y = temp.path().join("y.bsl");
        fs::write(&x, b"old").unwrap();
        fs::write(&y, b"stable").unwrap();
        let mut writer = File::options().write(true).open(&x).unwrap();
        let mut guard = WindowsChangeGuard::new(2).unwrap();
        let x_id = arm(&mut guard, &File::open(&x).unwrap());
        let y_id = arm(&mut guard, &File::open(&y).unwrap());
        assert!(guard.checkpoint(&[x_id, y_id]).is_empty());
        assert!(guard.checkpoint(&[x_id, y_id]).is_empty());
        writer.write_all(b"new").unwrap();
        assert_eq!(fs::read(&x).unwrap(), b"new");
        assert_eq!(guard.checkpoint(&[x_id, y_id]), [x_id]);
    }

    #[test]
    fn first_rename_of_a_watched_tree_and_first_file_replacement_succeed() {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let parent = root.join("Owner");
        let ext = parent.join("Ext");
        let file = ext.join("Form.xml");
        fs::create_dir_all(&ext).unwrap();
        fs::write(&file, b"before").unwrap();
        // Finish opening the fixture before any lease is armed.
        let sources = [
            File::open(&file).unwrap(),
            directory(&ext),
            directory(&parent),
            directory(&root),
        ];
        let mut guard = WindowsChangeGuard::new(sources.len()).unwrap();
        let ids = sources.map(|source| arm(&mut guard, &source));
        let initial = guard.checkpoint(&ids);
        assert!(initial.is_empty(), "{initial:?}");
        let renamed = root.join("Renamed");
        fs::rename(&parent, &renamed).unwrap();
        let dirty = guard.checkpoint(&ids);
        assert!(ids.iter().all(|id| dirty.contains(id)));
        let ext = renamed.join("Ext");
        let file = ext.join("Form.xml");
        let save = ext.join("save.tmp");
        fs::write(&save, b"after").unwrap();
        let ext_id = arm(&mut guard, &directory(&ext));
        let file_id = arm(&mut guard, &File::open(&file).unwrap());
        fs::rename(&save, &file).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"after");
        let dirty = guard.checkpoint(&[ext_id, file_id]);
        assert!(dirty.contains(&ext_id) && dirty.contains(&file_id));
    }

    #[test]
    fn uncovered_id_stays_uncovered_after_replacement_and_budget_reuse() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("a");
        fs::write(&path, b"old").unwrap();
        let old = File::open(&path).unwrap();
        let identity = file_identity(&old).unwrap();
        fs::rename(&path, temp.path().join("former")).unwrap();
        fs::write(&path, b"other").unwrap();
        let new = File::open(&path).unwrap();
        let mut guard = WindowsChangeGuard::new(1).unwrap();
        assert!(guard.track(&new, identity).is_none());
        let a = guard.track(&old, identity).unwrap();
        assert!(guard.track(&new, file_identity(&new).unwrap()).is_none());
        guard.forget(a);
        assert_eq!(guard.checkpoint(&[a]), [a]);
        let b = arm(&mut guard, &new);
        assert_ne!(a, b);
        assert_eq!(guard.checkpoint(&[a, b]), [a]);
        drop(guard);
        drop(old);
        drop(new);
        temp.close().unwrap();
    }
    #[test]
    fn a_new_link_outside_the_source_directory_invalidates_a_read() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("source");
        fs::create_dir(&root).unwrap();
        let path = root.join("module.bsl");
        fs::write(&path, b"source").unwrap();
        let mut guard = WindowsChangeGuard::new(2).unwrap();
        let file = File::open(&path).unwrap();
        let identity = file_identity(&file).unwrap();
        let before = arm(&mut guard, &file);
        assert_eq!(fs::read(&path).unwrap(), b"source");
        assert!(guard.checkpoint(&[before]).is_empty());

        let outside = temp.path().join("other-name.bsl");
        fs::hard_link(&path, &outside).unwrap();
        assert_eq!(guard.checkpoint(&[before]), [before]);
        assert!(guard.track(&file, identity).is_none());

        fs::remove_file(&outside).unwrap();
        let after = arm(&mut guard, &file);
        assert_eq!(guard.checkpoint(&[before, after]), [before]);
    }

    #[test]
    fn writable_mapping_prevents_trusting_old_and_new_coverage() {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_WRITE, PAGE_READWRITE,
        };
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("source.bsl");
        fs::write(&path, b"A").unwrap();
        let writer = File::options().read(true).write(true).open(&path).unwrap();
        let identity = file_identity(&writer).unwrap();
        let mut guard = WindowsChangeGuard::new(2).unwrap();
        let old = arm(&mut guard, &writer);
        // SAFETY: the regular file is writable and contains one byte.
        let raw = unsafe {
            CreateFileMappingW(writer.as_raw_handle(), null(), PAGE_READWRITE, 0, 0, null())
        };
        assert!(!raw.is_null());
        // SAFETY: the new mapping handle is exclusively owned here.
        let mapping = unsafe { OwnedHandle::from_raw_handle(raw) };
        // SAFETY: one byte is within the live mapping and FILE_MAP_WRITE matches its mode.
        let view = unsafe { MapViewOfFile(mapping.as_raw_handle(), FILE_MAP_WRITE, 0, 0, 1) };
        assert!(!view.Value.is_null());
        // SAFETY: this test owns the writable view until UnmapViewOfFile.
        unsafe { view.Value.cast::<u8>().write(b'B') };
        assert_eq!(fs::read(&path).unwrap(), b"B");
        assert_eq!(guard.checkpoint(&[old]), [old]);
        assert!(guard.track(&writer, identity).is_none());
        // SAFETY: the view came from MapViewOfFile above and is no longer used.
        assert_ne!(unsafe { UnmapViewOfFile(view) }, 0);
        drop(mapping);
        drop(writer);
        let new = arm(&mut guard, &File::open(&path).unwrap());
        assert!(guard.checkpoint(&[new]).is_empty());
    }
}
