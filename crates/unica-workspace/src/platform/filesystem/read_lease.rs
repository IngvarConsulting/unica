//! Read caching on an already admitted object. Never open an ambient path.
use super::{RetainedDirectoryCapability, RetainedRegularFileCapability};

#[cfg(not(windows))]
pub(crate) struct Lease;

#[cfg(not(windows))]
impl Lease {
    pub(crate) fn directory(_: &RetainedDirectoryCapability) -> Option<Self> {
        None
    }
    pub(crate) fn file(_: &RetainedRegularFileCapability) -> Option<Self> {
        None
    }
    pub(crate) fn is_current(&self) -> bool {
        false
    }
}

#[cfg(windows)]
pub(crate) use windows::Lease;

#[cfg(windows)]
mod windows {
    use super::{RetainedDirectoryCapability, RetainedRegularFileCapability};
    use crate::platform::filesystem::{
        open_relative_child_handle, windows_file_identity, FileIdentity,
    };
    use std::cell::UnsafeCell;
    use std::os::windows::io::{AsRawHandle, OwnedHandle};
    use std::ptr::{addr_of_mut, null_mut};
    use std::sync::{
        mpsc::{sync_channel, SyncSender},
        Arc, Mutex, Weak,
    };
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING},
        Storage::FileSystem::{
            FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, SYNCHRONIZE,
        },
        System::{
            Ioctl::{
                FSCTL_REQUEST_OPLOCK, OPLOCK_LEVEL_CACHE_READ, REQUEST_OPLOCK_CURRENT_VERSION,
                REQUEST_OPLOCK_INPUT_BUFFER, REQUEST_OPLOCK_INPUT_FLAG_REQUEST,
                REQUEST_OPLOCK_OUTPUT_BUFFER,
            },
            IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED},
        },
    };

    struct Request {
        io: OVERLAPPED,
        input: REQUEST_OPLOCK_INPUT_BUFFER,
        output: REQUEST_OPLOCK_OUTPUT_BUFFER,
    }

    struct Pending {
        handle: OwnedHandle,
        request: Box<UnsafeCell<Request>>,
    }

    // SAFETY: one owning handle and one stable allocation, accessed only through
    // the Win32 overlapped APIs. CancelIoEx works across issuing threads.
    unsafe impl Send for Pending {}

    // Windows cancels outstanding I/O when its issuing thread exits. A fetch
    // worker can finish before accept, so issue requests on one shared thread.
    // The last lease closes the channel. No tree is read in the background.
    type Issue = (OwnedHandle, SyncSender<Option<Pending>>);
    type Issuer = SyncSender<Issue>;

    fn issuer() -> Option<Arc<Issuer>> {
        static CURRENT: Mutex<Weak<Issuer>> = Mutex::new(Weak::new());
        let mut current = CURRENT.lock().ok()?;
        if let Some(sender) = current.upgrade() {
            return Some(sender);
        }
        let (sender, requests) = sync_channel::<Issue>(0);
        std::thread::Builder::new()
            .name("snapshot-read-leases".into())
            .spawn(move || {
                for (handle, reply) in requests {
                    let _ = reply.send(Pending::issue(handle));
                }
            })
            .ok()?;
        let sender = Arc::new(sender);
        *current = Arc::downgrade(&sender);
        Some(sender)
    }

    pub(crate) struct Lease {
        pending: Pending,
        _issuer: Arc<Issuer>,
    }

    impl Lease {
        pub(crate) fn directory(directory: &RetainedDirectoryCapability) -> Option<Self> {
            let parent = directory.parent.as_ref()?;
            Self::start(&parent.directory, &parent.name, directory.identity())
        }

        pub(crate) fn file(file: &RetainedRegularFileCapability) -> Option<Self> {
            Self::start(&file.parent, &file.name, file.identity)
        }

        fn start(
            parent: &RetainedDirectoryCapability,
            name: &std::ffi::OsStr,
            expected: FileIdentity,
        ) -> Option<Self> {
            const FILE_OPEN: u32 = 1;
            const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            // One overlapped operation per handle. Never convert it to a synchronous File.
            let handle = open_relative_child_handle(
                &parent.retained.directory,
                name,
                FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                0,
                FILE_OPEN,
                FILE_OPEN_REPARSE_POINT,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
            )
            .ok()?;
            if windows_file_identity(&handle).ok()? != expected {
                return None;
            }
            let issuer = issuer()?;
            let (reply, result) = sync_channel(0);
            issuer.send((handle, reply)).ok()?;
            Some(Self {
                pending: result.recv().ok()??,
                _issuer: issuer,
            })
        }

        pub(crate) fn is_current(&self) -> bool {
            self.pending.is_current()
        }
    }

    impl Pending {
        fn issue(handle: OwnedHandle) -> Option<Self> {
            let raw = handle.as_raw_handle();
            let request = Box::new(UnsafeCell::new(Request {
                // SAFETY: zero denotes unused offsets, status and event.
                io: unsafe { std::mem::zeroed() },
                input: REQUEST_OPLOCK_INPUT_BUFFER {
                    StructureVersion: REQUEST_OPLOCK_CURRENT_VERSION as u16,
                    StructureLength: size_of::<REQUEST_OPLOCK_INPUT_BUFFER>() as u16,
                    RequestedOplockLevel: OPLOCK_LEVEL_CACHE_READ,
                    Flags: REQUEST_OPLOCK_INPUT_FLAG_REQUEST,
                },
                // SAFETY: this output structure consists of integers only.
                output: unsafe { std::mem::zeroed() },
            }));
            let p = request.get();
            // SAFETY: all three buffers stay allocated until completion. Only
            // ERROR_IO_PENDING grants read caching. No break needs an ack.
            let granted = unsafe {
                DeviceIoControl(
                    raw,
                    FSCTL_REQUEST_OPLOCK,
                    addr_of_mut!((*p).input).cast(),
                    size_of::<REQUEST_OPLOCK_INPUT_BUFFER>() as u32,
                    addr_of_mut!((*p).output).cast(),
                    size_of::<REQUEST_OPLOCK_OUTPUT_BUFFER>() as u32,
                    null_mut(),
                    addr_of_mut!((*p).io),
                ) == 0
                    && GetLastError() == ERROR_IO_PENDING
            };
            if granted {
                Some(Self { handle, request })
            } else {
                None
            }
        }

        pub(crate) fn is_current(&self) -> bool {
            let mut bytes = 0;
            // SAFETY: a dedicated handle and the original OVERLAPPED. Any
            // completion (including an error) invalidates the observation.
            unsafe {
                GetOverlappedResult(
                    self.handle.as_raw_handle(),
                    addr_of_mut!((*self.request.get()).io),
                    &mut bytes,
                    0,
                ) == 0
                    && GetLastError() == ERROR_IO_INCOMPLETE
            }
        }
    }

    impl Drop for Pending {
        fn drop(&mut self) {
            // SAFETY: cancellation can race completion. Wait in both cases
            // before freeing any memory the kernel could still be writing.
            unsafe {
                let handle = self.handle.as_raw_handle();
                let io = addr_of_mut!((*self.request.get()).io);
                CancelIoEx(handle, io);
                let mut bytes = 0;
                GetOverlappedResult(handle, io, &mut bytes, 1);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::fs;
        /// rule: INV.RUNTIME.FETCH-LEAVES-THE-WORKING-COPY
        #[test]
        fn writes_and_additions_break_optional_read_caching() {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("module");
            fs::write(&path, "old").unwrap();
            let root = RetainedDirectoryCapability::open(temp.path().parent().unwrap())
                .unwrap()
                .retain_directory_child(temp.path().file_name().unwrap())
                .unwrap();
            let file = root.retain_regular_child("module".as_ref()).unwrap();
            let data = std::thread::spawn(move || Lease::file(&file).expect("file read oplock"))
                .join()
                .unwrap();
            assert!(data.is_current());
            fs::write(&path, "new").unwrap();
            assert!(!data.is_current());
            let names = Lease::directory(&root).expect("directory read oplock");
            assert!(names.is_current());
            fs::write(temp.path().join("extra"), "new").unwrap();
            assert!(!names.is_current());
            drop(names);
            drop(data);
            let pending = Lease::directory(&root).unwrap();
            assert!(pending.is_current());
            drop(pending);
            drop(root);
            temp.close().unwrap();
        }
    }
}
