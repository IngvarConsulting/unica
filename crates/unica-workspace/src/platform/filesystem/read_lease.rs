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
    pub(crate) fn renew(&mut self) -> bool {
        false
    }
}

#[cfg(not(windows))]
pub(crate) struct Guard<T>(std::marker::PhantomData<T>);

#[cfg(not(windows))]
impl<T> Guard<T> {
    pub(crate) fn new(_: &RetainedRegularFileCapability, _: T) -> Option<Self> {
        None
    }
    pub(crate) fn check(&self, _: impl FnOnce(&mut T) -> bool) -> bool {
        false
    }
}

#[cfg(windows)]
pub(crate) use windows::{Guard, Lease};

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
        Foundation::{
            GetLastError, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING,
            STATUS_OPLOCK_SWITCHED_TO_NEW_HANDLE,
        },
        Storage::FileSystem::{
            FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, SYNCHRONIZE,
        },
        System::{
            Ioctl::{
                FSCTL_REQUEST_OPLOCK, OPLOCK_LEVEL_CACHE_HANDLE, OPLOCK_LEVEL_CACHE_READ,
                REQUEST_OPLOCK_CURRENT_VERSION, REQUEST_OPLOCK_INPUT_BUFFER,
                REQUEST_OPLOCK_INPUT_FLAG_REQUEST, REQUEST_OPLOCK_OUTPUT_BUFFER,
            },
            Threading::{
                CloseThreadpoolWait, CreateThreadpoolWait, SetThreadpoolWait,
                WaitForThreadpoolWaitCallbacks, PTP_CALLBACK_INSTANCE, PTP_WAIT,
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
    enum Operation {
        Start(OwnedHandle, u32),
        Renew(Pending),
    }
    type Issue = (Operation, SyncSender<Option<Pending>>);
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
                for (operation, reply) in requests {
                    let _ = reply.send(match operation {
                        Operation::Start(handle, level) => Pending::issue(handle, level),
                        Operation::Renew(request) => request.renew(),
                    });
                }
            })
            .ok()?;
        let sender = Arc::new(sender);
        *current = Arc::downgrade(&sender);
        Some(sender)
    }

    pub(crate) struct Lease {
        pending: Option<Pending>,
        issuer: Arc<Issuer>,
    }

    impl Lease {
        pub(crate) fn directory(directory: &RetainedDirectoryCapability) -> Option<Self> {
            let parent = directory.parent.as_ref()?;
            Self::start(&parent.directory, &parent.name, directory.identity(), false)
        }

        pub(crate) fn file(file: &RetainedRegularFileCapability) -> Option<Self> {
            Self::start(&file.parent, &file.name, file.identity, false)
        }

        fn start(
            parent: &RetainedDirectoryCapability,
            name: &std::ffi::OsStr,
            expected: FileIdentity,
            owner: bool,
        ) -> Option<Self> {
            const FILE_OPEN: u32 = 1;
            const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            // Only the private owner record needs a break before a delete
            // open can proceed. All snapshot objects share all three modes.
            let (access, share, level) = if owner {
                (
                    FILE_READ_DATA,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    OPLOCK_LEVEL_CACHE_READ | OPLOCK_LEVEL_CACHE_HANDLE,
                )
            } else {
                (
                    0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    OPLOCK_LEVEL_CACHE_READ,
                )
            };
            let handle = open_relative_child_handle(
                &parent.retained.directory,
                name,
                access | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                0,
                FILE_OPEN,
                FILE_OPEN_REPARSE_POINT,
                share,
                None,
            )
            .ok()?;
            if windows_file_identity(&handle).ok()? != expected {
                return None;
            }
            let issuer = issuer()?;
            let (reply, result) = sync_channel(0);
            issuer.send((Operation::Start(handle, level), reply)).ok()?;
            Some(Self {
                pending: Some(result.recv().ok()??),
                issuer,
            })
        }

        pub(crate) fn renew(&mut self) -> bool {
            let Some(old) = self.pending.take() else {
                return false;
            };
            let (reply, result) = sync_channel(0);
            if self.issuer.send((Operation::Renew(old), reply)).is_err() {
                return false;
            }
            self.pending = result.recv().ok().flatten();
            self.pending.is_some()
        }
    }

    impl Pending {
        fn issue(handle: OwnedHandle, level: u32) -> Option<Self> {
            let request = Self::submit(&handle, level)?;
            Some(Self { handle, request })
        }

        fn submit(handle: &OwnedHandle, level: u32) -> Option<Box<UnsafeCell<Request>>> {
            let raw = handle.as_raw_handle();
            let request = Box::new(UnsafeCell::new(Request {
                // SAFETY: zero denotes unused offsets, status and event.
                io: unsafe { std::mem::zeroed() },
                input: REQUEST_OPLOCK_INPUT_BUFFER {
                    StructureVersion: REQUEST_OPLOCK_CURRENT_VERSION as u16,
                    StructureLength: size_of::<REQUEST_OPLOCK_INPUT_BUFFER>() as u16,
                    RequestedOplockLevel: level,
                    Flags: REQUEST_OPLOCK_INPUT_FLAG_REQUEST,
                },
                // SAFETY: this output structure consists of integers only.
                output: unsafe { std::mem::zeroed() },
            }));
            let p = request.get();
            // SAFETY: all three buffers stay allocated until completion. Only
            // ERROR_IO_PENDING grants caching. For the private owner record,
            // closing the handle acknowledges a break after releasing the tree.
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
            granted.then_some(request)
        }

        fn renew(mut self) -> Option<Self> {
            // A completed write can precede delivery of the break. Pending
            // status is not proof. Require the filesystem to transfer the
            // still-live oplock to a fresh request on the same handle.
            let next = Self::submit(&self.handle, OPLOCK_LEVEL_CACHE_READ)?;
            let old = std::mem::replace(&mut self.request, next);
            // SAFETY: old owns the stable buffer until completion below.
            let io = unsafe { addr_of_mut!((*old.get()).io) };
            let raw = self.handle.as_raw_handle();
            let mut bytes = 0;
            // SAFETY: both requests are alive. The handle is shared during
            // handoff, so query this exact OVERLAPPED, never the handle signal.
            let switched = unsafe {
                if GetOverlappedResult(raw, io, &mut bytes, 0) != 0 {
                    (*io).Internal == STATUS_OPLOCK_SWITCHED_TO_NEW_HANDLE as usize
                } else {
                    if GetLastError() == ERROR_IO_INCOMPLETE {
                        Self::cancel(&self.handle, &old);
                    }
                    false
                }
            };
            switched.then_some(self)
        }

        fn pending(&self) -> bool {
            let mut bytes = 0;
            // SAFETY: the owner request is never reissued.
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

        fn cancel(handle: &OwnedHandle, request: &UnsafeCell<Request>) {
            // SAFETY: the buffer stays alive until this exact request is
            // complete. A signal on the handle may belong to the previous
            // request, including when cancellation races a handoff.
            unsafe {
                let raw = handle.as_raw_handle();
                let io = addr_of_mut!((*request.get()).io);
                CancelIoEx(raw, io);
                let mut bytes = 0;
                while GetOverlappedResult(raw, io, &mut bytes, 0) == 0
                    && GetLastError() == ERROR_IO_INCOMPLETE
                {
                    std::thread::yield_now();
                }
            }
        }
    }

    impl Drop for Pending {
        fn drop(&mut self) {
            Self::cancel(&self.handle, &self.request);
        }
    }

    // The value must be destroyed before acknowledging the break by closing
    // the RH handle. Tuple field order also enforces this on normal eviction.
    type Held<T> = Mutex<Option<(T, Lease)>>;

    pub(crate) struct Guard<T> {
        wait: PTP_WAIT,
        held: Arc<Held<T>>,
    }

    unsafe extern "system" fn release<T>(
        _: PTP_CALLBACK_INSTANCE,
        context: *mut std::ffi::c_void,
        _: PTP_WAIT,
        _: u32,
    ) {
        // SAFETY: the owning Guard disarms and drains this one-shot wait
        // before releasing the Arc. No workspace or cache lock is needed.
        let held = unsafe { &*context.cast::<Held<T>>() };
        drop(held.lock().unwrap_or_else(|e| e.into_inner()).take());
    }

    impl<T: Send + 'static> Guard<T> {
        pub(crate) fn new(file: &RetainedRegularFileCapability, value: T) -> Option<Self> {
            let lease = Lease::start(&file.parent, &file.name, file.identity, true)?;
            let handle = lease.pending.as_ref()?.handle.as_raw_handle();
            let held = Arc::new(Mutex::new(Some((value, lease))));
            // SAFETY: the only request on this asynchronous handle is the
            // owner oplock. The callback closes it only after the wait fires.
            let wait = unsafe {
                let wait = CreateThreadpoolWait(
                    Some(release::<T>),
                    Arc::as_ptr(&held).cast_mut().cast(),
                    std::ptr::null(),
                );
                if wait == 0 {
                    return None;
                }
                SetThreadpoolWait(wait, handle, std::ptr::null());
                wait
            };
            Some(Self { wait, held })
        }

        pub(crate) fn check(&self, check: impl FnOnce(&mut T) -> bool) -> bool {
            let Ok(mut held) = self.held.lock() else {
                return false;
            };
            let Some((value, owner)) = held.as_mut() else {
                return false;
            };
            check(value) && owner.pending.as_ref().is_some_and(Pending::pending)
        }
    }

    impl<T> Drop for Guard<T> {
        fn drop(&mut self) {
            // SAFETY: disarm before draining. No callback can outlive held.
            unsafe {
                SetThreadpoolWait(self.wait, null_mut(), std::ptr::null());
                WaitForThreadpoolWaitCallbacks(self.wait, 1);
                CloseThreadpoolWait(self.wait);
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
            let mut data =
                std::thread::spawn(move || Lease::file(&file).expect("file read oplock"))
                    .join()
                    .unwrap();
            assert!(data.renew());
            fs::write(&path, "new").unwrap();
            assert!(!data.renew());
            let mut names = Lease::directory(&root).expect("directory read oplock");
            assert!(names.renew());
            fs::write(temp.path().join("extra"), "new").unwrap();
            assert!(!names.renew());
            drop(names);
            drop(data);
            let mut pending = Lease::directory(&root).unwrap();
            assert!(pending.renew());
            drop(pending);
            drop(root);
            temp.close().unwrap();
        }
    }
}
