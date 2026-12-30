use std::fs;
#[cfg(unix)]
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) mod execution_store;
pub(crate) mod history;
pub(crate) mod namespace_exchange;
pub(crate) mod read_lease;
pub(crate) mod retained_tree_removal;
#[cfg(windows)]
pub(crate) mod windows_history;

/// The runner treats repository control files as reserved on Windows
/// regardless of the individual directory's case policy.
pub(crate) fn matches_control_file(name: &str, reserved: &str) -> bool {
    if cfg!(windows) {
        name.eq_ignore_ascii_case(reserved)
    } else {
        name == reserved
    }
}

#[cfg(target_os = "macos")]
mod macos_acl;

#[cfg(test)]
mod retained_directory_moves;

/// A nonblocking fs2 lock refusal is expected contention. Other I/O errors
/// remain failures, including a Windows file-sharing violation.
pub fn is_file_lock_contended(error: &io::Error) -> bool {
    let expected = fs2::lock_contended_error();
    error.kind() == io::ErrorKind::WouldBlock
        || error
            .raw_os_error()
            .zip(expected.raw_os_error())
            .is_some_and(|(actual, expected)| actual == expected)
}

#[cfg(windows)]
pub fn is_file_sharing_violation(error: &io::Error) -> bool {
    error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32)
}

#[cfg(not(windows))]
pub fn is_file_sharing_violation(_error: &io::Error) -> bool {
    false
}

/// A Windows access-denied error does not distinguish permissions from a
/// directory rename blocked by an open descendant.
#[cfg(windows)]
pub(crate) fn is_windows_access_denied(error: &io::Error) -> bool {
    error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED as i32)
}

#[cfg(not(windows))]
pub(crate) fn is_windows_access_denied(_error: &io::Error) -> bool {
    false
}

/// Тестовый наблюдатель файловой работы через удерживаемые каталоги.
///
/// Записывает каждое открытие файла (относительный путь, удержание дочернего
/// файла) и каждое перечисление каталога, выполненные через
/// `RetainedDirectoryCapability` под наблюдаемым корнем,
/// в любом потоке процесса. Чтение исходников идёт через этот примитив,
/// поэтому обход дерева виден по числу открытых описаний и перечислений.
#[cfg(any(test, feature = "test-support"))]
pub(crate) mod retained_read_probe {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, MutexGuard};

    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
    pub enum RetainedRead {
        Opened(PathBuf),
        Listed(PathBuf),
    }

    impl RetainedRead {
        fn path(&self) -> &Path {
            match self {
                Self::Opened(path) | Self::Listed(path) => path,
            }
        }

        /// The same event with its path relative to `root`.
        pub fn relative_to(&self, root: &Path) -> Self {
            let relative = self.path().strip_prefix(root).unwrap_or(self.path());
            match self {
                Self::Opened(_) => Self::Opened(relative.to_path_buf()),
                Self::Listed(_) => Self::Listed(relative.to_path_buf()),
            }
        }
    }

    struct Watch {
        id: usize,
        root: PathBuf,
        events: Vec<RetainedRead>,
        validations: usize,
        directory_opens: usize,
    }

    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
    static WATCHES: Mutex<Vec<Watch>> = Mutex::new(Vec::new());

    fn watches() -> MutexGuard<'static, Vec<Watch>> {
        WATCHES.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn canonical(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    /// One observation window over every retained read below `root`.
    pub struct RetainedReadProbe {
        id: usize,
        root: PathBuf,
    }

    impl RetainedReadProbe {
        /// Directory identity checks are independent of descriptor reads.
        pub fn take_validations(&self) -> usize {
            watches()
                .iter_mut()
                .find(|w| w.id == self.id)
                .map(|w| std::mem::take(&mut w.validations))
                .unwrap_or_default()
        }

        /// Counts successful typed directory opens, including confirmation.
        pub fn take_directory_opens(&self) -> usize {
            watches()
                .iter_mut()
                .find(|watch| watch.id == self.id)
                .map(|w| std::mem::take(&mut w.directory_opens))
                .unwrap_or_default()
        }

        pub fn watch(root: &Path) -> Self {
            let root = canonical(root);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            watches().push(Watch {
                id,
                root: root.clone(),
                events: Vec::new(),
                validations: 0,
                directory_opens: 0,
            });
            ACTIVE.fetch_add(1, Ordering::AcqRel);
            Self { id, root }
        }

        /// Drains the events recorded since the previous call, sorted and with
        /// paths relative to the watched root.
        pub fn take(&self) -> Vec<RetainedRead> {
            let mut events = watches()
                .iter_mut()
                .find(|watch| watch.id == self.id)
                .map(|watch| std::mem::take(&mut watch.events))
                .unwrap_or_default()
                .iter()
                .map(|event| event.relative_to(&self.root))
                .collect::<Vec<_>>();
            events.sort();
            events
        }
    }

    impl Drop for RetainedReadProbe {
        fn drop(&mut self) {
            watches().retain(|watch| watch.id != self.id);
            ACTIVE.fetch_sub(1, Ordering::AcqRel);
        }
    }

    pub(super) fn record_directory_open(parent: &Path, name: &std::ffi::OsStr) {
        if ACTIVE.load(Ordering::Acquire) == 0 {
            return;
        }
        let path = canonical(parent).join(name);
        for watch in watches().iter_mut() {
            if path.starts_with(&watch.root) {
                watch.directory_opens += 1;
            }
        }
    }

    pub(crate) fn record_validation(path: &Path) {
        if ACTIVE.load(Ordering::Acquire) == 0 {
            return;
        }
        let path = canonical(path);
        for watch in watches().iter_mut() {
            if path.starts_with(&watch.root) {
                watch.validations += 1;
            }
        }
    }

    pub(super) fn record(event: impl FnOnce() -> RetainedRead) {
        if ACTIVE.load(Ordering::Acquire) == 0 {
            return;
        }
        let event = event();
        let path = match event.path().parent() {
            Some(parent) if matches!(event, RetainedRead::Opened(_)) => {
                canonical(parent).join(event.path().file_name().unwrap_or_default())
            }
            _ => canonical(event.path()),
        };
        let event = match event {
            RetainedRead::Opened(_) => RetainedRead::Opened(path),
            RetainedRead::Listed(_) => RetainedRead::Listed(path),
        };
        for watch in watches().iter_mut() {
            if event.path().starts_with(&watch.root) {
                watch.events.push(event.clone());
            }
        }
    }
}

#[cfg(test)]
type DirectoryMoveTestHook = Box<dyn FnOnce() -> io::Result<()>>;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_POST_RENAME_SYNC_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
#[cfg(test)]
thread_local! {
    static TEST_BEFORE_IDENTITY_BOUND_DIRECTORY_CLEANUP_MUTATION: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static TEST_AFTER_RETAINED_DIRECTORY_MOVE: std::cell::RefCell<Option<DirectoryMoveTestHook>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_BEFORE_IDENTITY_BOUND_NO_REPLACE_RENAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static TEST_BEFORE_IDENTITY_BOUND_CLEANUP_MUTATION: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn set_after_retained_directory_move_hook(hook: impl FnOnce() -> io::Result<()> + 'static) {
    TEST_AFTER_RETAINED_DIRECTORY_MOVE.with(|slot| {
        assert!(slot.borrow().is_none(), "directory move test seam is busy");
        slot.replace(Some(Box::new(hook)));
    });
}

#[cfg(test)]
fn run_after_retained_directory_move_hook() -> io::Result<()> {
    match TEST_AFTER_RETAINED_DIRECTORY_MOVE.with(|slot| slot.borrow_mut().take()) {
        Some(hook) => hook(),
        None => Ok(()),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn inject_post_rename_sync_failure_for_test() {
    TEST_POST_RENAME_SYNC_FAILURE.with(|slot| slot.set(true));
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn set_before_identity_bound_no_replace_rename_hook(hook: impl FnOnce() + 'static) {
    TEST_BEFORE_IDENTITY_BOUND_NO_REPLACE_RENAME.with(|slot| {
        slot.replace(Some(Box::new(hook)));
    });
}

#[cfg(any(test, feature = "test-support"))]
fn run_before_identity_bound_no_replace_rename_hook() {
    if let Some(hook) =
        TEST_BEFORE_IDENTITY_BOUND_NO_REPLACE_RENAME.with(|slot| slot.borrow_mut().take())
    {
        hook();
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn set_before_identity_bound_cleanup_mutation_hook(hook: impl FnOnce() + 'static) {
    TEST_BEFORE_IDENTITY_BOUND_CLEANUP_MUTATION.with(|slot| {
        slot.replace(Some(Box::new(hook)));
    });
}

#[cfg(any(test, feature = "test-support"))]
fn run_before_identity_bound_cleanup_mutation_hook() {
    if let Some(hook) =
        TEST_BEFORE_IDENTITY_BOUND_CLEANUP_MUTATION.with(|slot| slot.borrow_mut().take())
    {
        hook();
    }
}

#[cfg(test)]
pub(crate) fn set_before_identity_bound_directory_cleanup_mutation_hook(
    hook: impl FnOnce() + 'static,
) {
    TEST_BEFORE_IDENTITY_BOUND_DIRECTORY_CLEANUP_MUTATION.with(|slot| {
        slot.replace(Some(Box::new(hook)));
    });
}

#[cfg(test)]
fn run_before_identity_bound_directory_cleanup_mutation_hook() {
    if let Some(hook) =
        TEST_BEFORE_IDENTITY_BOUND_DIRECTORY_CLEANUP_MUTATION.with(|slot| slot.borrow_mut().take())
    {
        hook();
    }
}

/// Returns a short, private directory suitable as a child process' Unix runtime
/// directory.  It deliberately lives below `/tmp`: macOS's `TMPDIR` and a
/// caller's `XDG_RUNTIME_DIR` can both be too long once a Unix socket name is
/// appended.
pub fn short_private_runtime_dir() -> io::Result<Option<PathBuf>> {
    #[cfg(unix)]
    {
        short_private_runtime_dir_unix().map(Some)
    }
    #[cfg(not(unix))]
    {
        Ok(None)
    }
}

#[cfg(unix)]
fn short_private_runtime_dir_unix() -> io::Result<PathBuf> {
    // SAFETY: `geteuid` has no preconditions and only reads the effective UID
    // of this process.
    let uid = unsafe { libc::geteuid() };
    let path = PathBuf::from("/tmp").join(format!("unica-bsl-{uid}"));
    ensure_short_private_runtime_dir_unix(&path, uid)
}

#[cfg(unix)]
fn runtime_directory_permissions_error(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "short runtime directory {} must be owned by the current user and have mode 0700",
            path.display()
        ),
    )
}

#[cfg(unix)]
fn runtime_directory_metadata_is_ready(
    path: &Path,
    metadata: &fs::Metadata,
    uid: libc::uid_t,
) -> io::Result<bool> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("short runtime path {} is not a directory", path.display()),
        ));
    }
    if metadata.uid() != uid {
        return Err(runtime_directory_permissions_error(path));
    }

    Ok(metadata.permissions().mode() & 0o777 == 0o700)
}

#[cfg(unix)]
fn ensure_short_private_runtime_dir_unix(path: &Path, uid: libc::uid_t) -> io::Result<PathBuf> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::os::unix::io::FromRawFd;
    use std::time::Duration;

    // resource-limit: workspace.runtime-dir-setup-attempts
    // class: retry
    // unit: count
    // scope: directory
    // value: 8
    // resource: Число попыток подготовить короткий частный каталог исполнения Unix.
    // status: unproven
    // origin: #308
    // problem: неизвестно
    // on-reach: после попыток каталог проверяется последний раз; неготовый даёт ошибку прав или отсутствия каталога
    const SETUP_ATTEMPTS: usize = 8;
    // resource-limit: workspace.runtime-dir-retry-delay
    // class: retry
    // unit: ms
    // scope: directory
    // value: 1
    // resource: Пауза между попытками подготовить частный каталог исполнения при гонке с другим процессом того же пользователя.
    // status: unproven
    // origin: #308
    // problem: неизвестно
    // on-reach: после паузы следующая попытка в пределах числа попыток
    const RETRY_DELAY: Duration = Duration::from_millis(1);

    for _ in 0..SETUP_ATTEMPTS {
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                if runtime_directory_metadata_is_ready(path, &metadata, uid)? {
                    return Ok(path.to_path_buf());
                }

                // Another process with the same UID can observe a directory
                // between its creation and the creator's permission
                // normalization. Give that bounded race time to settle.
                std::thread::sleep(RETRY_DELAY);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match fs::DirBuilder::new().mode(0o700).create(path) {
                    Ok(()) => {
                        // `DirBuilder::mode` is filtered through the caller's
                        // umask. The directory is part of an authentication
                        // boundary for the local socket, so normalize it before
                        // accepting the newly created path.
                        let encoded =
                            CString::new(path.as_os_str().as_bytes()).map_err(|error| {
                                io::Error::new(
                                    io::ErrorKind::InvalidInput,
                                    format!("short runtime path contains an embedded NUL: {error}"),
                                )
                            })?;
                        // SAFETY: `encoded` is NUL-terminated and remains live for
                        // the call. `O_NOFOLLOW` prevents a raced symlink from being
                        // opened before the directory descriptor is owned below.
                        let descriptor = unsafe {
                            libc::open(
                                encoded.as_ptr(),
                                libc::O_RDONLY
                                    | libc::O_DIRECTORY
                                    | libc::O_CLOEXEC
                                    | libc::O_NOFOLLOW,
                            )
                        };
                        if descriptor < 0 {
                            return Err(io::Error::last_os_error());
                        }
                        // SAFETY: `open` returned a new owned descriptor.
                        let directory = unsafe { File::from_raw_fd(descriptor) };
                        directory.set_permissions(fs::Permissions::from_mode(0o700))?;
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        std::thread::sleep(RETRY_DELAY);
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }

    // Always validate once after the retry budget. In particular, a successful
    // creation on the last iteration must not be reported as disappeared.
    match fs::symlink_metadata(path) {
        Ok(metadata) if runtime_directory_metadata_is_ready(path, &metadata, uid)? => {
            Ok(path.to_path_buf())
        }
        Ok(_) => Err(runtime_directory_permissions_error(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "short runtime directory {} disappeared during setup",
                path.display()
            ),
        )),
        Err(error) => Err(error),
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn create_test_directory_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(any(test, feature = "test-support"))]
pub fn supports_retained_root_replacement_test() -> bool {
    cfg!(unix)
}

#[cfg(all(any(test, feature = "test-support"), windows))]
pub fn create_test_directory_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_dir(target, link)
}

#[cfg(all(test, windows))]
thread_local! {
    static TEST_CASE_SENSITIVITY_QUERY_ERROR: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
type RetainedDirectoryCasePolicyForTest = Box<dyn Fn(FileIdentity) -> Option<bool>>;

#[cfg(test)]
thread_local! {
    static TEST_RETAINED_DIRECTORY_CASE_POLICY: std::cell::RefCell<Option<RetainedDirectoryCasePolicyForTest>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct RetainedDirectoryCasePolicyTestGuard;

#[cfg(test)]
impl Drop for RetainedDirectoryCasePolicyTestGuard {
    fn drop(&mut self) {
        TEST_RETAINED_DIRECTORY_CASE_POLICY.with(|slot| slot.borrow_mut().take());
    }
}

#[cfg(test)]
pub(crate) fn set_retained_directory_case_policy_for_test(
    policy: impl Fn(FileIdentity) -> Option<bool> + 'static,
) -> RetainedDirectoryCasePolicyTestGuard {
    TEST_RETAINED_DIRECTORY_CASE_POLICY.with(|slot| {
        assert!(
            slot.borrow().is_none(),
            "retained case-policy test seam is busy"
        );
        *slot.borrow_mut() = Some(Box::new(policy));
    });
    RetainedDirectoryCasePolicyTestGuard
}

#[cfg(all(test, windows))]
fn with_case_sensitivity_query_error<T>(error: u32, action: impl FnOnce() -> T) -> T {
    struct Reset(Option<u32>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_CASE_SENSITIVITY_QUERY_ERROR.with(|slot| slot.set(self.0));
        }
    }

    let previous = TEST_CASE_SENSITIVITY_QUERY_ERROR.with(|slot| slot.replace(Some(error)));
    let _reset = Reset(previous);
    action()
}

#[cfg(all(any(test, feature = "test-support"), not(any(unix, windows))))]
pub fn create_test_directory_link(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "test directory links are unavailable on this host",
    ))
}

#[derive(Debug, Clone)]
pub(crate) struct PortablePermissions {
    permissions: fs::Permissions,
    key: u32,
}

pub use unica_source_contract::read::{FileIdentity, FileStamp};

pub(crate) fn file_stamp(file: &fs::File) -> io::Result<FileStamp> {
    stamp_for_identity(file, file_identity(file)?)
}

// The identity belongs to this open handle. Always sample mutable metadata
// again, even if the caller is checking the same handle after a read.
fn stamp_for_identity(file: &fs::File, identity: FileIdentity) -> io::Result<FileStamp> {
    let metadata = file.metadata()?;
    Ok(FileStamp::from_observation(
        identity,
        metadata.len(),
        metadata.modified().ok(),
        file_change_time(file, &metadata)
            .ok()
            .and_then(change_time_as_system_time),
    ))
}

// Observe all mutable fields on the retained object in one query. On a
// filesystem without this information class, use the ordinary handle queries.
//
// Only pass synchronous files owned by RetainedRegularFileCapability or
// RetainedDirectoryCapability. Keep the general file_stamp path independent:
// an arbitrary borrowed handle has no such synchronous I/O guarantee.
#[cfg(windows)]
fn windows_retained_stamp(
    file: &fs::File,
    identity: FileIdentity,
    kind: OpenedChildKind,
) -> Option<FileStamp> {
    use std::{
        mem::{size_of, MaybeUninit},
        os::windows::io::AsRawHandle,
    };
    use windows_sys::Wdk::Storage::FileSystem::{
        FileNetworkOpenInformation, NtQueryInformationFile, FILE_NETWORK_OPEN_INFORMATION,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    let mut status = MaybeUninit::<IO_STATUS_BLOCK>::uninit();
    // SAFETY: this structure contains only integer fields. Initialize the
    // whole value so a short reply can be discarded without reading uninitialized data.
    let mut info: FILE_NETWORK_OPEN_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: retained handles use synchronous I/O. Both output buffers
    // are aligned, correctly sized, and live until the call completes.
    let result = unsafe {
        NtQueryInformationFile(
            file.as_raw_handle(),
            status.as_mut_ptr(),
            std::ptr::from_mut(&mut info).cast(),
            size_of::<FILE_NETWORK_OPEN_INFORMATION>() as u32,
            FileNetworkOpenInformation,
        )
    };
    if result != 0 {
        return None;
    }
    // SAFETY: a successful query initialized the status block.
    let written = unsafe { status.assume_init() }.Information;
    stamp_from_network_info(&info, written, identity, kind)
}

#[cfg(windows)]
fn stamp_from_network_info(
    info: &windows_sys::Wdk::Storage::FileSystem::FILE_NETWORK_OPEN_INFORMATION,
    written: usize,
    identity: FileIdentity,
    kind: OpenedChildKind,
) -> Option<FileStamp> {
    if written != std::mem::size_of_val(info) || windows_child_kind(info.FileAttributes) != kind {
        return None;
    }
    Some(FileStamp::from_observation(
        identity,
        u64::try_from(info.EndOfFile).ok()?,
        Some(change_time_as_system_time((info.LastWriteTime, 0))?),
        Some(change_time_as_system_time((info.ChangeTime, 0))?),
    ))
}

#[cfg(windows)]
fn change_time_as_system_time((ticks, _): (i64, i64)) -> Option<std::time::SystemTime> {
    // FILETIME counts 100 ns ticks since 1601-01-01.
    const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
    let since_epoch = u64::try_from(ticks.checked_sub(UNIX_EPOCH_TICKS)?).ok()?;
    std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_nanos(
        since_epoch.checked_mul(100)?,
    ))
}

#[cfg(not(windows))]
fn change_time_as_system_time((seconds, nanoseconds): (i64, i64)) -> Option<std::time::SystemTime> {
    std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(
        u64::try_from(seconds).ok()?,
        u32::try_from(nanoseconds).ok()?,
    ))
}

/// Retained, no-follow capability for one named absolute directory.
///
/// The descriptor keeps the originally admitted directory available for
/// descriptor-relative reads. `validate_named_identity` separately proves
/// that the current namespace entry still names that same physical object;
/// callers must check it both before and after ambient path-based work.
#[derive(Clone)]
pub(crate) struct RetainedDirectoryCapability {
    path: PathBuf,
    retained: Arc<RetainedDirectoryCapabilityInner>,
    parent: Option<Arc<RetainedDirectoryParent>>,
}

pub(crate) struct RetainedChildNameComparator {
    case_sensitive: bool,
}

impl RetainedChildNameComparator {
    pub(crate) fn names_equivalent(
        &self,
        left: &std::ffi::OsStr,
        right: &std::ffi::OsStr,
    ) -> io::Result<bool> {
        if left == right {
            return Ok(true);
        }
        host_component_names_equivalent(left, right, self.case_sensitive)
    }
}

/// Retained no-follow authority for one regular child of an admitted directory.
/// The open descriptor is the physical identity; validation proves the current
/// name still resolves to that exact object before a caller publishes or joins.
#[derive(Debug)]
pub(crate) struct RetainedRegularFileCapability {
    parent: RetainedDirectoryCapability,
    name: std::ffi::OsString,
    file: fs::File,
    identity: FileIdentity,
}

/// A retained publication can fail after its destination name has already
/// changed (for example while flushing the renamed file).  The optional
/// capability makes that namespace mutation journalable by the caller instead
/// of reducing it to an `io::Error` that cannot be rolled back.
#[derive(Debug)]
pub(crate) struct RetainedPublicationError {
    error: io::Error,
    published: Option<RetainedRegularFileCapability>,
    unexpected_artifact: bool,
}

/// Directory publication mirrors regular-file publication: a reported error
/// may still own an exact private or already-published directory that the
/// caller must put in its rollback journal.
#[derive(Debug)]
pub(crate) struct RetainedDirectoryPublicationError {
    error: io::Error,
    artifact: Option<(RetainedDirectoryCapability, std::ffi::OsString, bool)>,
}

impl RetainedDirectoryPublicationError {
    fn without_artifact(error: io::Error) -> Self {
        Self {
            error,
            artifact: None,
        }
    }

    fn with_artifact(
        error: io::Error,
        directory: RetainedDirectoryCapability,
        name: std::ffi::OsString,
        published: bool,
    ) -> Self {
        Self {
            error,
            artifact: Some((directory, name, published)),
        }
    }

    pub(crate) fn into_parts(
        self,
    ) -> (
        io::Error,
        Option<(RetainedDirectoryCapability, std::ffi::OsString, bool)>,
    ) {
        (self.error, self.artifact)
    }
}

impl std::fmt::Display for RetainedDirectoryPublicationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(formatter)
    }
}

impl std::error::Error for RetainedDirectoryPublicationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

#[derive(Debug)]
enum RetainedMoveOutcome {
    Expected(RetainedRegularFileCapability),
    Different(RetainedRegularFileCapability),
}

impl RetainedPublicationError {
    fn before_rename(error: io::Error) -> Self {
        Self {
            error,
            published: None,
            unexpected_artifact: false,
        }
    }

    fn after_rename(error: io::Error, published: RetainedRegularFileCapability) -> Self {
        Self {
            error,
            published: Some(published),
            unexpected_artifact: false,
        }
    }

    fn with_unexpected_artifact(error: io::Error, artifact: RetainedRegularFileCapability) -> Self {
        Self {
            error,
            published: Some(artifact),
            unexpected_artifact: true,
        }
    }

    pub(crate) fn into_observation(
        self,
    ) -> (io::Error, Option<RetainedRegularFileCapability>, bool) {
        (self.error, self.published, self.unexpected_artifact)
    }

    pub(crate) fn into_parts(self) -> (io::Error, Option<RetainedRegularFileCapability>) {
        (self.error, self.published)
    }

    pub(crate) fn io_error(&self) -> &io::Error {
        &self.error
    }
}

impl std::fmt::Display for RetainedPublicationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(formatter)
    }
}

impl std::error::Error for RetainedPublicationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// One immediate child classified and retained relative to an exact directory
/// capability. Directory and regular-file variants own the same physical
/// handles used for classification; reparse and unsupported entries are never
/// promoted into a readable tree authority.
#[derive(Debug)]
pub(crate) enum RetainedChildCapability {
    Directory(RetainedDirectoryCapability),
    RegularFile(RetainedRegularFileCapability),
    ReparsePoint,
    Unsupported,
}

struct RetainedDirectoryCapabilityInner {
    directory: fs::File,
    identity: FileIdentity,
}

struct RetainedDirectoryParent {
    directory: RetainedDirectoryCapability,
    name: std::ffi::OsString,
}

impl std::fmt::Debug for RetainedDirectoryCapability {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RetainedDirectoryCapability")
            .field("path", &self.path)
            .field("identity", &self.retained.identity)
            .finish()
    }
}

impl RetainedDirectoryCapability {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let directory = open_absolute_directory_path_nofollow(path)?;
        let identity = file_identity(&directory)?;
        Ok(Self {
            path: path.to_path_buf(),
            retained: Arc::new(RetainedDirectoryCapabilityInner {
                directory,
                identity,
            }),
            parent: None,
        })
    }

    pub(crate) fn open_or_create(path: &Path) -> io::Result<Self> {
        let directory = open_or_create_absolute_directory_path_nofollow(path)?;
        let identity = file_identity(&directory)?;
        Ok(Self {
            path: path.to_path_buf(),
            retained: Arc::new(RetainedDirectoryCapabilityInner {
                directory,
                identity,
            }),
            parent: None,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn identity(&self) -> FileIdentity {
        self.retained.identity
    }

    pub(crate) fn stamp(&self) -> io::Result<FileStamp> {
        #[cfg(windows)]
        if let Some(stamp) = windows_retained_stamp(
            &self.retained.directory,
            self.retained.identity,
            OpenedChildKind::Directory,
        ) {
            return Ok(stamp);
        }
        stamp_for_identity(&self.retained.directory, self.retained.identity)
    }

    /// Clones the already-retained physical directory handle without
    /// rediscovering it through an ambient path. Store owners use the clone for
    /// descriptor-relative platform operations while this capability remains
    /// the authority that validates the directory's current namespace name.
    pub(crate) fn try_clone_directory(&self) -> io::Result<fs::File> {
        self.retained.directory.try_clone()
    }

    /// Compares two absent immediate-child names using the lookup semantics of
    /// this exact retained directory. The directory descriptor, not its
    /// ambient path, supplies the filesystem case policy.
    pub(crate) fn child_names_equivalent(
        &self,
        left: &std::ffi::OsStr,
        right: &std::ffi::OsStr,
    ) -> io::Result<bool> {
        self.child_name_comparator()?.names_equivalent(left, right)
    }

    pub(crate) fn child_name_comparator(&self) -> io::Result<RetainedChildNameComparator> {
        Ok(RetainedChildNameComparator {
            case_sensitive: self.case_sensitive_child_names()?,
        })
    }

    fn case_sensitive_child_names(&self) -> io::Result<bool> {
        #[cfg(test)]
        {
            if let Some(policy) = TEST_RETAINED_DIRECTORY_CASE_POLICY.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .and_then(|policy| policy(self.identity()))
            }) {
                return Ok(policy);
            }
        }
        filesystem_case_sensitive_for_directory(&self.retained.directory)
    }

    /// Проверяет, указывает ли имя на удерживаемый каталог.
    ///
    /// `false` означает только завершённое сравнение двух разных физических
    /// идентичностей. Ошибка открытия или чтения метаданных остаётся `Err`,
    /// потому что по ней нельзя заключать, что имя было подменено.
    pub(crate) fn named_identity_matches(&self) -> io::Result<bool> {
        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record_validation(self.path());
        let rebound = if let Some(parent) = &self.parent {
            if !parent.directory.named_identity_matches()? {
                return Ok(false);
            }
            open_directory_child_nofollow(&parent.directory.retained.directory, &parent.name)?
        } else {
            open_absolute_directory_path_nofollow(&self.path)?
        };
        let rebound_identity = file_identity(&rebound)?;
        Ok(rebound_identity == self.retained.identity)
    }

    pub(crate) fn validate_named_identity(&self) -> io::Result<()> {
        if !self.named_identity_matches()? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "named directory identity changed after capability admission",
            ));
        }
        Ok(())
    }

    pub(crate) fn check_directory_child(&self, name: &std::ffi::OsStr) -> io::Result<()> {
        #[cfg(unix)]
        let _child = open_identified_directory_child(&self.retained.directory, name)?;
        #[cfg(windows)]
        {
            let child = open_directory_child_handle(&self.retained.directory, name)?;
            validate_checked_directory(
                &child,
                windows_basic_info(&child).map(|info| info.FileAttributes),
            )?;
        }
        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record_directory_open(self.path(), name);
        Ok(())
    }

    /// Retains one no-follow child directory relative to this exact directory
    /// descriptor. Its later validation also walks through the retained parent
    /// descriptor rather than reopening the child through an ambient path.
    pub(crate) fn retain_directory_child(&self, name: &std::ffi::OsStr) -> io::Result<Self> {
        let (directory, identity) =
            open_identified_directory_child(&self.retained.directory, name)?;
        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record_directory_open(self.path(), name);
        Ok(Self {
            path: self.path.join(name),
            retained: Arc::new(RetainedDirectoryCapabilityInner {
                directory,
                identity,
            }),
            parent: Some(Arc::new(RetainedDirectoryParent {
                directory: self.clone(),
                name: name.to_os_string(),
            })),
        })
    }

    /// Creates one new immediate directory through this retained parent and
    /// returns authority over the exact directory handle created by the
    /// platform primitive. Existing children are never opened or adopted.
    pub(crate) fn create_directory_child(&self, name: &std::ffi::OsStr) -> io::Result<Self> {
        let directory = create_new_directory_child(&self.retained.directory, name)?;
        let identity = file_identity(&directory)?;
        Ok(Self {
            path: self.path.join(name),
            retained: Arc::new(RetainedDirectoryCapabilityInner {
                directory,
                identity,
            }),
            parent: Some(Arc::new(RetainedDirectoryParent {
                directory: self.clone(),
                name: name.to_os_string(),
            })),
        })
    }

    /// Creates a transaction-private directory, retains its exact handle, and
    /// publishes that handle to an absent public name with a no-replace move.
    /// A concurrent public child is never opened as authority.
    pub(crate) fn create_directory_child_atomically(
        &self,
        private_name: &std::ffi::OsStr,
        destination_name: &std::ffi::OsStr,
    ) -> Result<Self, RetainedDirectoryPublicationError> {
        let private = self
            .create_directory_child(private_name)
            .map_err(RetainedDirectoryPublicationError::without_artifact)?;
        if let Err(error) = rename_identity_bound_directory_child_no_replace(
            &self.retained.directory,
            private_name,
            private.identity(),
            &private.retained.directory,
            &self.retained.directory,
            destination_name,
        ) {
            return match private.remove_empty_named_identity_relative() {
                Ok(()) => Err(RetainedDirectoryPublicationError::without_artifact(error)),
                Err(cleanup) => Err(RetainedDirectoryPublicationError::with_artifact(
                    io::Error::new(
                        error.kind(),
                        format!(
                            "{error}; transaction-private directory was preserved after cleanup failed: {cleanup}"
                        ),
                    ),
                    private,
                    private_name.to_os_string(),
                    false,
                )),
            };
        }
        let published = match self.retain_directory_child(destination_name) {
            Ok(published) if published.identity() == private.identity() => published,
            Ok(different) => {
                let restoration = rename_identity_bound_directory_child_no_replace(
                    &self.retained.directory,
                    destination_name,
                    different.identity(),
                    &different.retained.directory,
                    &self.retained.directory,
                    private_name,
                );
                let message = match restoration {
                    Ok(()) => "published directory identity changed at observation boundary; unexpected directory was restored to the private name and preserved".to_string(),
                    Err(error) => format!(
                        "published directory identity changed at observation boundary; unexpected directory was preserved because restoration failed: {error}"
                    ),
                };
                return Err(RetainedDirectoryPublicationError::without_artifact(
                    io::Error::other(message),
                ));
            }
            Err(error) => {
                let published = Self {
                    path: self.path.join(destination_name),
                    retained: Arc::clone(&private.retained),
                    parent: Some(Arc::new(RetainedDirectoryParent {
                        directory: self.clone(),
                        name: destination_name.to_os_string(),
                    })),
                };
                return Err(RetainedDirectoryPublicationError::with_artifact(
                    error,
                    published,
                    destination_name.to_os_string(),
                    true,
                ));
            }
        };
        if let Err(error) = sync_directory(&self.retained.directory)
            .and_then(|()| published.validate_named_identity())
        {
            return Err(RetainedDirectoryPublicationError::with_artifact(
                error,
                published,
                destination_name.to_os_string(),
                true,
            ));
        }
        Ok(published)
    }

    /// Displaces an existing, exact child into an unoccupied recovery name in
    /// this same retained parent. The original directory object, including its
    /// permissions and ACL, is moved rather than recreated. An error after a
    /// successful rename carries the retained artifact for the caller's
    /// rollback journal; its current name must still be validated before use.
    ///
    /// If Unix moved a raced successor, it is restored without replacement.
    /// When that restoration fails, the error carries the observed successor,
    /// whose identity differs from `expected`: it must be preserved, never
    /// adopted as an owned recovery tree by the caller.
    pub(crate) fn displace_directory_child_no_replace(
        &self,
        source_name: &std::ffi::OsStr,
        expected: &Self,
        recovery_name: &std::ffi::OsStr,
    ) -> Result<Self, RetainedDirectoryPublicationError> {
        self.move_directory_child_no_replace_observed(source_name, expected, self, recovery_name)
    }

    /// Restores an exact displaced child through the retained parent without
    /// replacing a concurrent public child. Returns the same physical object
    /// rebound to its restored name, including on a journalable late failure.
    pub(crate) fn restore_displaced_directory_child_no_replace(
        &self,
        displaced: &Self,
        destination_name: &std::ffi::OsStr,
    ) -> Result<Self, RetainedDirectoryPublicationError> {
        let parent = displaced.parent.as_ref().ok_or_else(|| {
            RetainedDirectoryPublicationError::without_artifact(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source-root directory is not a displaced child",
            ))
        })?;
        self.move_directory_child_no_replace_observed(
            &parent.name,
            displaced,
            self,
            destination_name,
        )
    }

    fn rebound_directory_child(&self, retained: &Self, name: &std::ffi::OsStr) -> Self {
        Self {
            path: self.path.join(name),
            retained: Arc::clone(&retained.retained),
            parent: Some(Arc::new(RetainedDirectoryParent {
                directory: self.clone(),
                name: name.to_os_string(),
            })),
        }
    }

    fn move_directory_child_no_replace_observed(
        &self,
        source_name: &std::ffi::OsStr,
        expected: &Self,
        destination: &Self,
        destination_name: &std::ffi::OsStr,
    ) -> Result<Self, RetainedDirectoryPublicationError> {
        let before = RetainedDirectoryPublicationError::without_artifact;
        let parent = expected.parent.as_ref().ok_or_else(|| {
            before(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source-root directory cannot be moved as a child",
            ))
        })?;
        if parent.directory.identity() != self.identity() || parent.name != source_name {
            return Err(before(io::Error::new(
                io::ErrorKind::InvalidInput,
                "retained directory belongs to another parent or child name",
            )));
        }
        let same_parent = self.identity() == destination.identity();
        if same_parent
            && self
                .child_name_comparator()
                .and_then(|comparator| comparator.names_equivalent(source_name, destination_name))
                .map_err(before)?
        {
            return Err(before(io::Error::new(
                io::ErrorKind::InvalidInput,
                "directory move requires distinct child names",
            )));
        }
        rename_identity_bound_directory_child_no_replace(
            &self.retained.directory,
            source_name,
            expected.identity(),
            &expected.retained.directory,
            &destination.retained.directory,
            destination_name,
        )
        .map_err(before)?;

        // Keep the original descriptor even when observation or a later sync
        // fails. Reopening the destination is evidence, not new authority.
        let rebound = destination.rebound_directory_child(expected, destination_name);
        let after = |error, artifact: Self, name: &std::ffi::OsStr| {
            RetainedDirectoryPublicationError::with_artifact(
                error,
                artifact,
                name.to_os_string(),
                true,
            )
        };
        #[cfg(test)]
        if let Err(error) = run_after_retained_directory_move_hook() {
            return Err(after(error, rebound, destination_name));
        }
        let observed = destination
            .retain_directory_child(destination_name)
            .map_err(|error| after(error, rebound.clone(), destination_name))?;
        if observed.identity() != expected.identity() {
            return Err(match destination.restore_unexpected_directory_move(
                destination_name,
                &observed,
                self,
                source_name,
            ) {
                Ok(()) => before(io::Error::other(
                    "directory identity changed at mutation boundary; unexpected directory was restored and preserved",
                )),
                Err((error, artifact, name)) => {
                    after(
                        io::Error::new(
                            error.kind(),
                            format!(
                                "directory identity changed at mutation boundary; unexpected directory was preserved because restoration failed: {error}"
                            ),
                        ),
                        artifact,
                        &name,
                    )
                }
            });
        }
        drop(observed);
        sync_directory(&self.retained.directory)
            .and_then(|()| {
                if same_parent {
                    Ok(())
                } else {
                    sync_directory(&destination.retained.directory)
                }
            })
            .and_then(|()| rebound.validate_named_identity())
            .map_err(|error| after(error, rebound.clone(), destination_name))?;
        Ok(rebound)
    }

    /// One bounded restoration attempt for a successor moved by a Unix name
    /// race. A second race is reported with the actually observed artifact;
    /// it never recurses, overwrites, or deletes either directory.
    fn restore_unexpected_directory_move(
        &self,
        moved_name: &std::ffi::OsStr,
        moved: &Self,
        original_parent: &Self,
        source_name: &std::ffi::OsStr,
    ) -> Result<(), (io::Error, Self, std::ffi::OsString)> {
        rename_identity_bound_directory_child_no_replace(
            &self.retained.directory,
            moved_name,
            moved.identity(),
            &moved.retained.directory,
            &original_parent.retained.directory,
            source_name,
        )
        .map_err(|error| (error, moved.clone(), moved_name.to_os_string()))?;
        let restored = original_parent.rebound_directory_child(moved, source_name);
        let observed = original_parent
            .retain_directory_child(source_name)
            .map_err(|error| (error, restored.clone(), source_name.to_os_string()))?;
        if observed.identity() != moved.identity() {
            return Err((
                io::Error::other(
                    "a second directory identity change raced restoration; observed directory was preserved",
                ),
                observed,
                source_name.to_os_string(),
            ));
        }
        sync_directory(&self.retained.directory)
            .and_then(|()| {
                if self.identity() == original_parent.identity() {
                    Ok(())
                } else {
                    sync_directory(&original_parent.retained.directory)
                }
            })
            .map_err(|error| (error, restored, source_name.to_os_string()))
    }

    /// Removes this retained directory only while its admitted parent/name
    /// still resolves to the retained identity and the directory is empty.
    pub(crate) fn remove_empty_named_identity_relative(&self) -> io::Result<()> {
        let parent = self.parent.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "source-root directory cannot be removed as a created child",
            )
        })?;
        remove_identity_bound_empty_directory_child(
            &parent.directory.retained.directory,
            &parent.name,
            self.retained.identity,
            &self.retained.directory,
        )
    }

    /// Removes one batch-created retained-apply directory without unlinking
    /// its admitted public name on Unix. The public entry is first moved to a
    /// fresh transaction-private quarantine with no replacement, then the
    /// moved identity is observed. If a concurrent directory was moved, it is
    /// restored to the public name when possible and never deleted here.
    /// Windows deletes through the verified handle with POSIX semantics, so
    /// the name leaves the parent even while another handle stays open.
    pub(crate) fn remove_empty_named_identity_relative_for_retained_apply(
        &self,
        quarantine_name: &std::ffi::OsStr,
    ) -> io::Result<()> {
        let parent = self.parent.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "source-root directory cannot be removed as a created child",
            )
        })?;
        #[cfg(unix)]
        {
            rename_identity_bound_directory_child_no_replace_after_cleanup_hook(
                &parent.directory.retained.directory,
                &parent.name,
                self.retained.identity,
                &self.retained.directory,
                &parent.directory.retained.directory,
                quarantine_name,
            )?;
            let moved = parent.directory.retain_directory_child(quarantine_name)?;
            if moved.identity() != self.identity() {
                let restoration = rename_identity_bound_directory_child_no_replace(
                    &parent.directory.retained.directory,
                    quarantine_name,
                    moved.identity(),
                    &moved.retained.directory,
                    &parent.directory.retained.directory,
                    &parent.name,
                );
                return Err(match restoration {
                    Ok(()) => io::Error::other(
                        "directory cleanup target identity changed at quarantine boundary; concurrent public directory was restored and batch-owned directory left untouched",
                    ),
                    Err(error) => io::Error::other(format!(
                        "directory cleanup target identity changed at quarantine boundary; unexpected directory was preserved in quarantine because restoration failed: {error}"
                    )),
                });
            }
            let cleanup = moved
                .validate_named_identity()
                .and_then(|()| moved.remove_empty_named_identity_relative());
            if let Err(error) = cleanup {
                let restoration = rename_identity_bound_directory_child_no_replace(
                    &parent.directory.retained.directory,
                    quarantine_name,
                    moved.identity(),
                    &moved.retained.directory,
                    &parent.directory.retained.directory,
                    &parent.name,
                );
                return Err(match restoration {
                    Ok(()) => io::Error::new(
                        error.kind(),
                        format!(
                            "verified directory cleanup quarantine {} could not be deleted and was restored to its public name: {error}",
                            Path::new(quarantine_name).display()
                        ),
                    ),
                    Err(restoration) => io::Error::new(
                        error.kind(),
                        format!(
                            "verified directory cleanup quarantine {} in retained parent {:?} could not be deleted and was preserved because public-name restoration failed: {error}; restoration: {restoration}",
                            Path::new(quarantine_name).display(),
                            parent.directory.identity()
                        ),
                    ),
                });
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            let _ = quarantine_name;
            remove_identity_bound_empty_directory_child(
                &parent.directory.retained.directory,
                &parent.name,
                self.retained.identity,
                &self.retained.directory,
            )
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = quarantine_name;
            remove_identity_bound_empty_directory_child(
                &parent.directory.retained.directory,
                &parent.name,
                self.retained.identity,
                &self.retained.directory,
            )
        }
    }

    /// Publishes bytes atomically inside this retained directory. Both the
    /// staging child and rename destination are resolved through the retained
    /// directory handle, so replacing the lexical path cannot redirect bytes.
    pub(crate) fn replace_regular_child_atomically(
        &self,
        stage_name: &std::ffi::OsStr,
        destination_name: &std::ffi::OsStr,
        bytes: &[u8],
    ) -> Result<RetainedRegularFileCapability, RetainedPublicationError> {
        use std::io::Write;

        let mut stage = create_new_regular_child(&self.retained.directory, stage_name)
            .map_err(RetainedPublicationError::before_rename)?;
        let identity = file_identity(&stage).map_err(RetainedPublicationError::before_rename)?;
        if let Err(error) = stage.write_all(bytes).and_then(|()| stage.sync_data()) {
            let _ = remove_identity_bound_regular_child(
                &self.retained.directory,
                stage_name,
                identity,
                &stage,
            );
            return Err(RetainedPublicationError::before_rename(error));
        }
        let staged = RetainedRegularFileCapability {
            parent: self.clone(),
            name: stage_name.to_os_string(),
            file: stage,
            identity,
        };
        if let Err(error) = replace_identity_bound_regular_child(
            &self.retained.directory,
            stage_name,
            identity,
            &staged.file,
            destination_name,
        ) {
            let _ = staged.remove_named_identity_relative();
            return Err(RetainedPublicationError::before_rename(error));
        }
        let published = match self.observe_moved_regular_child(destination_name, identity) {
            Ok(RetainedMoveOutcome::Expected(published)) => published,
            Ok(RetainedMoveOutcome::Different(different)) => {
                let error = self.restore_unexpected_regular_child_move(
                    destination_name,
                    &different,
                    stage_name,
                );
                return Err(match error {
                    Ok(()) => RetainedPublicationError::before_rename(io::Error::other(
                        "staged source identity changed at replacement boundary; moved child restored to its source name",
                    )),
                    Err(restore) => RetainedPublicationError::with_unexpected_artifact(
                        io::Error::other(format!(
                            "staged source identity changed at replacement boundary; moved child could not be restored: {restore}"
                        )),
                        different,
                    ),
                });
            }
            Err(error) => {
                return Err(RetainedPublicationError::after_rename(
                    error,
                    RetainedRegularFileCapability {
                        parent: self.clone(),
                        name: destination_name.to_os_string(),
                        file: staged.file,
                        identity,
                    },
                ));
            }
        };
        if let Err(error) = sync_renamed_regular_child(&staged.file)
            .and_then(|()| sync_directory(&self.retained.directory))
            .and_then(|()| published.validate_named_identity())
        {
            return Err(RetainedPublicationError::after_rename(error, published));
        }
        Ok(published)
    }

    /// Publishes a new regular child without replacing a concurrently-created
    /// destination. Staging and the final no-replace rename are both relative
    /// to this retained directory descriptor.
    pub(crate) fn create_regular_child_atomically(
        &self,
        stage_name: &std::ffi::OsStr,
        destination_name: &std::ffi::OsStr,
        bytes: &[u8],
    ) -> Result<RetainedRegularFileCapability, RetainedPublicationError> {
        use std::io::Write;

        let mut stage = create_new_regular_child(&self.retained.directory, stage_name)
            .map_err(RetainedPublicationError::before_rename)?;
        let identity = file_identity(&stage).map_err(RetainedPublicationError::before_rename)?;
        if let Err(error) = stage.write_all(bytes).and_then(|()| stage.sync_data()) {
            let _ = remove_identity_bound_regular_child(
                &self.retained.directory,
                stage_name,
                identity,
                &stage,
            );
            return Err(RetainedPublicationError::before_rename(error));
        }
        let staged = RetainedRegularFileCapability {
            parent: self.clone(),
            name: stage_name.to_os_string(),
            file: stage,
            identity,
        };
        let published = match self.move_regular_child_no_replace_observed(
            stage_name,
            &staged,
            destination_name,
        ) {
            Ok(RetainedMoveOutcome::Expected(published)) => published,
            Ok(RetainedMoveOutcome::Different(different)) => {
                let error = self.restore_unexpected_regular_child_move(
                    destination_name,
                    &different,
                    stage_name,
                );
                return Err(match error {
                    Ok(()) => RetainedPublicationError::before_rename(io::Error::other(
                        "staged source identity changed at create boundary; moved child restored to its source name",
                    )),
                    Err(restore) => RetainedPublicationError::with_unexpected_artifact(
                        io::Error::other(format!(
                            "staged source identity changed at create boundary; moved child could not be restored: {restore}"
                        )),
                        different,
                    ),
                });
            }
            Err(error) => {
                let _ = staged.remove_named_identity_relative();
                return Err(RetainedPublicationError::before_rename(error));
            }
        };
        if let Err(error) = sync_renamed_regular_child(&staged.file)
            .and_then(|()| sync_directory(&self.retained.directory))
            .and_then(|()| published.validate_named_identity_relative())
        {
            return Err(RetainedPublicationError::after_rename(error, published));
        }
        Ok(published)
    }

    /// Moves the exact retained destination to an unoccupied recovery name.
    /// The destination is never overwritten: if its name no longer resolves to
    /// `expected`, the move is refused (or a raced move is restored) and the
    /// concurrent child remains authoritative.
    pub(crate) fn displace_regular_child_no_replace(
        &self,
        destination_name: &std::ffi::OsStr,
        expected: &RetainedRegularFileCapability,
        recovery_name: &std::ffi::OsStr,
    ) -> io::Result<RetainedRegularFileCapability> {
        if expected.parent.identity() != self.identity() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "retained destination belongs to another parent",
            ));
        }
        match self.move_regular_child_no_replace_observed(
            destination_name,
            expected,
            recovery_name,
        )? {
            RetainedMoveOutcome::Expected(displaced) => Ok(displaced),
            RetainedMoveOutcome::Different(different) => {
                let restore = self.restore_unexpected_regular_child_move(
                    recovery_name,
                    &different,
                    destination_name,
                );
                Err(match restore {
                    Ok(()) => io::Error::other(
                        "retained destination identity changed at mutation boundary; moved child restored",
                    ),
                    Err(restore) => io::Error::other(format!(
                        "retained destination identity changed at mutation boundary; moved child was preserved because restore failed: {restore}"
                    )),
                })
            }
        }
    }

    /// Restores one previously displaced child without replacing any child
    /// that appeared concurrently at the destination.
    pub(crate) fn restore_displaced_regular_child_no_replace(
        &self,
        displaced: &RetainedRegularFileCapability,
        destination_name: &std::ffi::OsStr,
    ) -> io::Result<()> {
        if displaced.parent.identity() != self.identity() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "retained recovery child belongs to another parent",
            ));
        }
        match self.move_regular_child_no_replace_observed(
            &displaced.name,
            displaced,
            destination_name,
        )? {
            RetainedMoveOutcome::Expected(_) => sync_directory(&self.retained.directory),
            RetainedMoveOutcome::Different(different) => {
                let restore = self.restore_unexpected_regular_child_move(
                    destination_name,
                    &different,
                    &displaced.name,
                );
                Err(match restore {
                    Ok(()) => io::Error::other(
                        "retained recovery identity changed at restore boundary; moved child restored to recovery name",
                    ),
                    Err(restore) => io::Error::other(format!(
                        "retained recovery identity changed at restore boundary; moved child could not be restored: {restore}"
                    )),
                })
            }
        }
    }

    fn move_regular_child_no_replace_observed(
        &self,
        source_name: &std::ffi::OsStr,
        expected: &RetainedRegularFileCapability,
        destination_name: &std::ffi::OsStr,
    ) -> io::Result<RetainedMoveOutcome> {
        rename_identity_bound_regular_child_no_replace(
            &self.retained.directory,
            source_name,
            expected.identity,
            &expected.file,
            &self.retained.directory,
            destination_name,
        )?;
        self.observe_moved_regular_child(destination_name, expected.identity)
    }

    fn observe_moved_regular_child(
        &self,
        destination_name: &std::ffi::OsStr,
        expected_identity: FileIdentity,
    ) -> io::Result<RetainedMoveOutcome> {
        let observed = self.retain_regular_child(destination_name)?;
        if observed.identity == expected_identity {
            Ok(RetainedMoveOutcome::Expected(observed))
        } else {
            Ok(RetainedMoveOutcome::Different(observed))
        }
    }

    fn restore_unexpected_regular_child_move(
        &self,
        moved_name: &std::ffi::OsStr,
        moved: &RetainedRegularFileCapability,
        source_name: &std::ffi::OsStr,
    ) -> io::Result<()> {
        match self.move_regular_child_no_replace_observed(moved_name, moved, source_name)? {
            RetainedMoveOutcome::Expected(_) => Ok(()),
            RetainedMoveOutcome::Different(_) => Err(io::Error::other(
                "a second identity change raced restoration; an observed child may remain preserved outside its original name",
            )),
        }
    }

    pub(crate) fn read_relative_regular_bounded(
        &self,
        relative: &Path,
        max_bytes: usize,
    ) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.visit_relative_regular_chunks(
            relative,
            || Ok(()),
            |chunk| {
                if chunk.len() > max_bytes.saturating_sub(bytes.len()) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("relative file exceeds the {max_bytes}-byte read limit"),
                    ));
                }
                bytes.extend_from_slice(chunk);
                Ok(())
            },
        )?;
        Ok(bytes)
    }

    /// Visits the opened, no-follow regular file without retaining its total
    /// contents. Each callback sees at most one 64 KiB chunk, and a checkpoint
    /// runs before every read. The caller chooses whether to retain bytes or
    /// compare a concrete plan input; this primitive does not scan a source tree.
    pub(crate) fn visit_relative_regular_chunks(
        &self,
        relative: &Path,
        mut checkpoint: impl FnMut() -> io::Result<()>,
        mut visit: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<u64> {
        use std::io::Read;

        let mut file = self.open_relative_regular_nofollow(relative)?;
        let mut buffer = [0_u8; 64 * 1024];
        let mut total = 0_u64;
        loop {
            checkpoint()?;
            let count = match file.read(&mut buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            if count == 0 {
                break;
            }
            total = total.checked_add(count as u64).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "file length overflow")
            })?;
            visit(&buffer[..count])?;
        }
        checkpoint()?;
        Ok(total)
    }

    /// Read only the descriptor head, even when the file itself is larger.
    /// Keep the same retained, no-follow traversal as a complete bounded read.
    pub(crate) fn read_relative_regular_prefix(
        &self,
        relative: &Path,
        max_bytes: usize,
    ) -> io::Result<Vec<u8>> {
        use std::io::Read;

        let file = self.open_relative_regular_nofollow(relative)?;
        let mut bytes = Vec::new();
        file.take(u64::try_from(max_bytes).unwrap_or(u64::MAX))
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// The stamp of a relative regular file, or `None` when it is absent.
    /// Opening it is the only work: no content is read.
    pub(crate) fn relative_file_stamp(&self, relative: &Path) -> io::Result<Option<FileStamp>> {
        match self.open_relative_regular_nofollow(relative) {
            Ok(file) => file_stamp(&file).map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The stamps of the regular files directly in a relative directory,
    /// taken in one pass over its retained descriptor; `None` when the
    /// directory is absent. On Unix `fstatat` reads each inode, so every
    /// stamp equals [`Self::relative_file_stamp`] of that file.
    #[cfg(unix)]
    pub(crate) fn relative_directory_file_stamps(
        &self,
        relative: &Path,
    ) -> io::Result<Option<Vec<(std::ffi::OsString, FileStamp)>>> {
        self.relative_directory_file_stamps_matching(relative, |_| true)
    }

    #[cfg(unix)]
    pub(crate) fn relative_directory_file_stamps_with_extension(
        &self,
        relative: &Path,
        extension: &std::ffi::OsStr,
    ) -> io::Result<Option<Vec<(std::ffi::OsString, FileStamp)>>> {
        self.relative_directory_file_stamps_matching(relative, |name| {
            Path::new(name).extension() == Some(extension)
        })
    }

    #[cfg(unix)]
    fn relative_directory_file_stamps_matching(
        &self,
        relative: &Path,
        selected: impl Fn(&std::ffi::OsStr) -> bool,
    ) -> io::Result<Option<Vec<(std::ffi::OsString, FileStamp)>>> {
        use std::path::Component;

        let mut directory = self.retained.directory.try_clone()?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "relative directory path contains a non-normal component",
                ));
            };
            directory = match open_directory_child_nofollow(&directory, name) {
                Ok(child) => child,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
        }
        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record(|| {
            retained_read_probe::RetainedRead::Listed(self.path.join(relative))
        });
        directory_regular_file_stamps(&directory, selected).map(Some)
    }

    /// Elsewhere stamps are taken from each opened file. On Windows a
    /// directory enumeration reports the length and times of the directory
    /// entry, which NTFS updates lazily (on close, for the name written
    /// through) and SMB caches: they need not match the file.
    #[cfg(not(unix))]
    pub(crate) fn relative_directory_file_stamps(
        &self,
        _relative: &Path,
    ) -> io::Result<Option<Vec<(std::ffi::OsString, FileStamp)>>> {
        Ok(None)
    }

    #[cfg(not(unix))]
    pub(crate) fn relative_directory_file_stamps_with_extension(
        &self,
        _relative: &Path,
        _extension: &std::ffi::OsStr,
    ) -> io::Result<Option<Vec<(std::ffi::OsString, FileStamp)>>> {
        Ok(None)
    }

    pub(crate) fn open_relative_regular_nofollow(&self, relative: &Path) -> io::Result<fs::File> {
        use std::path::Component;

        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record(|| {
            retained_read_probe::RetainedRead::Opened(self.path.join(relative))
        });

        let mut components = relative.components().peekable();
        if components.peek().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "relative file path must not be empty",
            ));
        }
        let mut directory = self.retained.directory.try_clone()?;
        let mut file = None;
        while let Some(component) = components.next() {
            let Component::Normal(name) = component else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "relative file path contains a non-normal component",
                ));
            };
            if components.peek().is_some() {
                directory = open_directory_child_nofollow(&directory, name)?;
            } else {
                file = Some(open_regular_child_nofollow(&directory, name)?);
            }
        }
        Ok(file.expect("non-empty relative path has a final component"))
    }

    /// Enumerates the immediate members of this exact retained directory.
    /// Names are bounded and resolved from the retained descriptor, never by
    /// reopening the ambient path.
    pub(crate) fn read_immediate_names_bounded(
        &self,
        maximum_entries: usize,
        checkpoint: impl FnMut() -> io::Result<()>,
    ) -> io::Result<Vec<std::ffi::OsString>> {
        self.read_immediate_names_with_limit(Some(maximum_entries), checkpoint)
    }

    /// Enumerates the retained directory with no entry quota when the owner
    /// supplies None. Identity checks belong to the observation pass.
    pub(crate) fn read_immediate_names_with_limit(
        &self,
        maximum_entries: Option<usize>,
        checkpoint: impl FnMut() -> io::Result<()>,
    ) -> io::Result<Vec<std::ffi::OsString>> {
        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record(|| {
            retained_read_probe::RetainedRead::Listed(self.path.clone())
        });
        read_directory_names_with_limit(&self.retained.directory, maximum_entries, checkpoint)
    }

    /// Visits names through the retained handle without accumulating the
    /// directory. The visitor supplies its own cancellation checkpoint.
    pub(crate) fn visit_immediate_names<E: From<io::Error>>(
        &self,
        visitor: impl FnMut(std::ffi::OsString) -> Result<(), E>,
    ) -> Result<(), E> {
        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record(|| {
            retained_read_probe::RetainedRead::Listed(self.path.clone())
        });
        visit_directory_names(&self.retained.directory, visitor)
    }

    /// Classifies and retains one immediate child through this directory
    /// descriptor. The typed reopen on Windows is identity-checked against the
    /// classification handle; Unix keeps the original `openat(O_NOFOLLOW)`
    /// handle. No ambient path is consulted.
    pub(crate) fn retain_immediate_child_nofollow(
        &self,
        name: &std::ffi::OsStr,
    ) -> io::Result<RetainedChildCapability> {
        let child = open_classified_child(&self.retained.directory, name)?;
        match child.kind {
            OpenedChildKind::Directory => {
                let (directory, identity) = open_identified_child_for_secure_tree_use(
                    &self.retained.directory,
                    name,
                    child,
                )?;
                Ok(RetainedChildCapability::Directory(Self {
                    path: self.path.join(name),
                    retained: Arc::new(RetainedDirectoryCapabilityInner {
                        directory,
                        identity,
                    }),
                    parent: Some(Arc::new(RetainedDirectoryParent {
                        directory: self.clone(),
                        name: name.to_os_string(),
                    })),
                }))
            }
            OpenedChildKind::RegularFile => {
                #[cfg(any(test, feature = "test-support"))]
                retained_read_probe::record(|| {
                    retained_read_probe::RetainedRead::Opened(self.path.join(name))
                });
                let (file, identity) = open_identified_child_for_secure_tree_use(
                    &self.retained.directory,
                    name,
                    child,
                )?;
                Ok(RetainedChildCapability::RegularFile(
                    RetainedRegularFileCapability {
                        parent: self.clone(),
                        name: name.to_os_string(),
                        file,
                        identity,
                    },
                ))
            }
            OpenedChildKind::ReparsePoint => Ok(RetainedChildCapability::ReparsePoint),
            OpenedChildKind::Unsupported => Ok(RetainedChildCapability::Unsupported),
        }
    }

    pub(crate) fn retain_regular_child(
        &self,
        name: &std::ffi::OsStr,
    ) -> io::Result<RetainedRegularFileCapability> {
        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record(|| {
            retained_read_probe::RetainedRead::Opened(self.path.join(name))
        });
        let (file, identity) = open_identified_regular_child(&self.retained.directory, name)?;
        Ok(RetainedRegularFileCapability {
            parent: self.clone(),
            name: name.to_os_string(),
            file,
            identity,
        })
    }

    pub(crate) fn retain_or_create_regular_child(
        &self,
        name: &std::ffi::OsStr,
    ) -> io::Result<RetainedRegularFileCapability> {
        let file =
            open_or_create_regular_child_read_write_nofollow(&self.retained.directory, name)?;
        let identity = file_identity(&file)?;
        Ok(RetainedRegularFileCapability {
            parent: self.clone(),
            name: name.to_os_string(),
            file,
            identity,
        })
    }
}

/// Compares two path components using the native lookup identity for a proven
/// filesystem case policy. Callers obtain that policy from a retained or
/// canonical host directory; no consumer performs its own Unicode folding.
#[cfg(target_vendor = "apple")]
pub(crate) fn host_component_names_equivalent(
    left: &std::ffi::OsStr,
    right: &std::ffi::OsStr,
    case_sensitive: bool,
) -> io::Result<bool> {
    use objc2_core_foundation::{CFComparisonResult, CFString, CFStringCompareFlags};

    if left == right {
        return Ok(true);
    }
    let left = left.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "left child name is not valid Unicode",
        )
    })?;
    let right = right.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "right child name is not valid Unicode",
        )
    })?;
    let mut flags = CFStringCompareFlags::CompareNonliteral;
    if !case_sensitive {
        flags |= CFStringCompareFlags::CompareCaseInsensitive;
    }
    let left = CFString::from_str(left);
    let right = CFString::from_str(right);
    Ok(left.compare(Some(&right), flags) == CFComparisonResult::CompareEqualTo)
}

#[cfg(not(target_vendor = "apple"))]
pub(crate) fn host_component_names_equivalent(
    left: &std::ffi::OsStr,
    right: &std::ffi::OsStr,
    case_sensitive: bool,
) -> io::Result<bool> {
    host_path_components_equal(left, right, case_sensitive)
}

fn sync_renamed_regular_child(file: &fs::File) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    if TEST_POST_RENAME_SYNC_FAILURE.with(|slot| slot.replace(false)) {
        return Err(io::Error::other(
            "injected post-rename regular-file sync failure",
        ));
    }
    file.sync_all()
}

/// The portion a checked read takes between two checkpoints.
// resource-limit: apply.checked-read-chunk-bytes
// class: step
// unit: bytes
// scope: file
// value: 65536
// resource: Размер одной порции чтения или сравнения входа apply между проверками срока и отмены.
// status: unproven
// origin: #1119
// problem: неизвестно
// on-reach: файл читается следующей порцией после проверки срока и отмены
const CHECKED_READ_CHUNK_BYTES: usize = 64 * 1024;

/// A checked read either failed on the filesystem or was stopped by its
/// checkpoint, whose own error is kept.
#[derive(Debug)]
pub(crate) enum CheckedReadError<E> {
    Io(io::Error),
    Stopped(E),
}

impl<E> From<io::Error> for CheckedReadError<E> {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl RetainedRegularFileCapability {
    pub(crate) fn stamp(&self) -> io::Result<FileStamp> {
        #[cfg(windows)]
        if let Some(stamp) =
            windows_retained_stamp(&self.file, self.identity, OpenedChildKind::RegularFile)
        {
            return Ok(stamp);
        }
        stamp_for_identity(&self.file, self.identity)
    }

    pub(crate) fn identity(&self) -> FileIdentity {
        self.identity
    }

    pub(crate) fn read_bounded(&self, max_bytes: usize) -> io::Result<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};

        let mut file = self.file.try_clone()?;
        file.seek(SeekFrom::Start(0))?;
        let limit = u64::try_from(max_bytes)
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        let mut bytes = Vec::new();
        file.by_ref().take(limit).read_to_end(&mut bytes)?;
        if bytes.len() > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("regular file exceeds the {max_bytes}-byte read limit"),
            ));
        }
        Ok(bytes)
    }

    /// Reads the file in chunks, at most `max_bytes`, and asks `checkpoint`
    /// before each one, so a large input stops at the operation's deadline
    /// or cancellation.
    pub(crate) fn read_checked<E>(
        &self,
        max_bytes: usize,
        mut checkpoint: impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<u8>, CheckedReadError<E>> {
        let mut bytes = Vec::new();
        self.visit_checked(&mut checkpoint, |chunk| {
            if bytes.len().saturating_add(chunk.len()) > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("regular file exceeds the {max_bytes}-byte read limit"),
                ));
            }
            bytes.extend_from_slice(chunk);
            Ok(true)
        })?;
        Ok(bytes)
    }

    /// The length and SHA-256 of the file, read in chunks with `checkpoint`
    /// before each one, without holding the file in memory.
    pub(crate) fn sha256_checked<E>(
        &self,
        mut checkpoint: impl FnMut() -> Result<(), E>,
    ) -> Result<(usize, [u8; 32]), CheckedReadError<E>> {
        use sha2::Digest;

        let mut hash = sha2::Sha256::new();
        let mut len = 0usize;
        self.visit_checked(&mut checkpoint, |chunk| {
            len = len.saturating_add(chunk.len());
            hash.update(chunk);
            Ok(true)
        })?;
        Ok((len, hash.finalize().into()))
    }

    /// Reads the file from its start in chunks and hands each to `visit`,
    /// asking `checkpoint` before every read. `visit` answers whether to go on.
    fn visit_checked<E>(
        &self,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
        mut visit: impl FnMut(&[u8]) -> io::Result<bool>,
    ) -> Result<(), CheckedReadError<E>> {
        use std::io::{Read, Seek, SeekFrom};

        let mut file = self.file.try_clone()?;
        file.seek(SeekFrom::Start(0))?;
        let mut chunk = [0u8; CHECKED_READ_CHUNK_BYTES];
        loop {
            checkpoint().map_err(CheckedReadError::Stopped)?;
            let read = match file.read(&mut chunk) {
                Ok(0) => return Ok(()),
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            };
            if !visit(&chunk[..read])? {
                return Ok(());
            }
        }
    }

    /// Whether the file holds exactly `expected`. It compares chunk by chunk
    /// without a second copy of the file and asks `checkpoint` before each one.
    pub(crate) fn matches_checked<E>(
        &self,
        expected: &[u8],
        mut checkpoint: impl FnMut() -> Result<(), E>,
    ) -> Result<bool, CheckedReadError<E>> {
        let mut offset = 0;
        let mut matches = true;
        self.visit_checked(&mut checkpoint, |chunk| {
            let end = offset + chunk.len();
            if end > expected.len() || chunk != &expected[offset..end] {
                matches = false;
                return Ok(false);
            }
            offset = end;
            Ok(true)
        })?;
        Ok(matches && offset == expected.len())
    }

    pub(crate) fn try_clone_file(&self) -> io::Result<fs::File> {
        self.file.try_clone()
    }

    pub(crate) fn hard_link_count(&self) -> io::Result<u64> {
        hard_link_count(&self.file)
    }

    pub(crate) fn validate_named_identity(&self) -> io::Result<()> {
        self.parent.validate_named_identity()?;
        self.validate_named_identity_relative()
    }

    /// Reopen the retained name with an independent file offset, while proving
    /// that it still names the admitted regular file. A cloned descriptor
    /// shares its offset on supported hosts and is unsafe for concurrent
    /// streaming readers.
    pub(crate) fn open_named_identity_for_read(&self) -> io::Result<fs::File> {
        self.parent.validate_named_identity()?;
        let reopened = open_regular_child_nofollow(&self.parent.retained.directory, &self.name)?;
        if file_identity(&reopened)? != self.identity {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "named regular-file identity changed after capability admission",
            ));
        }
        Ok(reopened)
    }

    pub(crate) fn validate_named_identity_relative(&self) -> io::Result<()> {
        let (_rebound, identity) =
            open_identified_regular_child(&self.parent.retained.directory, &self.name)?;
        if identity != self.identity {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "named regular-file identity changed after capability admission",
            ));
        }
        Ok(())
    }

    pub(crate) fn remove_named_identity(&self) -> io::Result<()> {
        self.parent.validate_named_identity()?;
        self.remove_named_identity_relative()
    }

    pub(crate) fn remove_named_identity_relative(&self) -> io::Result<()> {
        remove_identity_bound_regular_child(
            &self.parent.retained.directory,
            &self.name,
            self.identity,
            &self.file,
        )
    }

    /// Removes this retained apply child without exposing the admitted public
    /// name to Unix's validate-then-`unlinkat` race. Unix first moves the
    /// identity to a unique transaction-owned quarantine name, verifies the
    /// move outcome, and only then performs best-effort artifact deletion.
    /// Windows keeps its stronger handle-based delete, with POSIX semantics so
    /// that no delete-pending name stays behind while another handle to the
    /// file is open (issue #1463). Portable Unix has no
    /// unlink-by-descriptor operation: the final unlink of the verified,
    /// transaction-unique quarantine is still name-based. A hostile same-user
    /// process that discovers and swaps that internal name in the final gap can
    /// redirect artifact deletion, but it cannot redirect deletion at the
    /// admitted public/recovery name because that name is never unlinked.
    pub(crate) fn remove_named_identity_relative_for_retained_apply(
        &self,
        quarantine_name: &std::ffi::OsStr,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            rename_identity_bound_regular_child_no_replace_after_cleanup_hook(
                &self.parent.retained.directory,
                &self.name,
                self.identity,
                &self.file,
                &self.parent.retained.directory,
                quarantine_name,
            )?;
            let outcome = self
                .parent
                .observe_moved_regular_child(quarantine_name, self.identity)?;
            let quarantined = match outcome {
                RetainedMoveOutcome::Expected(quarantined) => quarantined,
                RetainedMoveOutcome::Different(different) => {
                    let restore = self.parent.restore_unexpected_regular_child_move(
                        quarantine_name,
                        &different,
                        &self.name,
                    );
                    return Err(match restore {
                        Ok(()) => io::Error::other(
                            "cleanup target identity changed at quarantine boundary; concurrent child restored and retained child left untouched",
                        ),
                        Err(restore) => io::Error::other(format!(
                            "cleanup target identity changed at quarantine boundary; concurrent child could not be restored: {restore}"
                        )),
                    });
                }
            };
            quarantined
                .validate_named_identity_relative()
                .and_then(|()| quarantined.remove_named_identity_relative())
                .map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!(
                            "verified cleanup quarantine {} in retained parent {:?} could not be deleted: {error}",
                            Path::new(quarantine_name).display(),
                            self.parent.identity()
                        ),
                    )
                })
        }
        #[cfg(windows)]
        {
            // A saved plan, a cache participant or another reader of this
            // workspace may still hold the file. Its name must leave the
            // source tree now, not when the last handle closes (issue #1463).
            let _ = quarantine_name;
            remove_identity_bound_regular_child(
                &self.parent.retained.directory,
                &self.name,
                self.identity,
                &self.file,
            )
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = quarantine_name;
            self.remove_named_identity_relative()
        }
    }
}

impl PortablePermissions {
    pub(crate) fn stable_bytes(&self) -> [u8; 4] {
        self.key.to_be_bytes()
    }

    pub(crate) fn readonly(&self) -> bool {
        self.permissions.readonly()
    }

    pub(crate) fn matches(&self, metadata: &fs::Metadata) -> bool {
        self.key == portable_permission_key(metadata)
    }

    pub(crate) fn apply_to(&self, file: &fs::File) -> io::Result<()> {
        file.set_permissions(self.permissions.clone())
    }
}

pub(crate) fn portable_permissions(metadata: &fs::Metadata) -> PortablePermissions {
    PortablePermissions {
        permissions: metadata.permissions(),
        key: portable_permission_key(metadata),
    }
}

#[cfg(unix)]
fn portable_permission_key(metadata: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;

    metadata.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn portable_permission_key(metadata: &fs::Metadata) -> u32 {
    u32::from(metadata.permissions().readonly())
}

#[cfg(unix)]
pub(crate) fn restrict_stage_to_owner(file: &fs::File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    file.set_permissions(fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
pub(crate) fn restrict_stage_to_owner(_file: &fs::File) -> io::Result<()> {
    Ok(())
}

/// Закрыт ли каталог от группы и остальных; без режима доступа — да.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn directory_is_owner_only(path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::PermissionsExt;

    Ok(fs::metadata(path)?.permissions().mode() & 0o077 == 0)
}

#[cfg(all(any(test, feature = "test-support"), not(unix)))]
pub fn directory_is_owner_only(_path: &Path) -> io::Result<bool> {
    Ok(true)
}

#[cfg(unix)]
pub(crate) fn hard_link_count(file: &fs::File) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;

    Ok(file.metadata()?.nlink())
}

#[cfg(unix)]
pub(crate) fn file_identity(file: &fs::File) -> io::Result<FileIdentity> {
    Ok(identity_from_metadata(&file.metadata()?))
}

#[cfg(unix)]
fn identity_from_metadata(metadata: &fs::Metadata) -> FileIdentity {
    use std::os::unix::fs::MetadataExt;
    FileIdentity::from_observation(metadata.dev(), metadata.ino())
}

/// When the metadata of an entry last changed (`ctime`), where the platform
/// reports it with the metadata itself. It cannot be set by hand, so a
/// restored content time does not hide an edit. Windows keeps it only behind
/// an open handle: `None` there.
#[cfg(unix)]
pub(crate) fn metadata_change_time(metadata: &fs::Metadata) -> Option<std::time::SystemTime> {
    use std::os::unix::fs::MetadataExt;

    let seconds = u64::try_from(metadata.ctime()).ok()?;
    let nanos = u32::try_from(metadata.ctime_nsec()).ok()?;
    std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(seconds, nanos))
}

#[cfg(not(unix))]
pub(crate) fn metadata_change_time(_metadata: &fs::Metadata) -> Option<std::time::SystemTime> {
    None
}

#[cfg(unix)]
pub(crate) fn file_change_time(
    _file: &fs::File,
    metadata: &fs::Metadata,
) -> io::Result<(i64, i64)> {
    use std::os::unix::fs::MetadataExt;

    Ok((metadata.ctime(), metadata.ctime_nsec()))
}

#[cfg(windows)]
pub(crate) fn file_change_time(
    file: &fs::File,
    _metadata: &fs::Metadata,
) -> io::Result<(i64, i64)> {
    Ok((windows_basic_info(file)?.ChangeTime, 0))
}

#[cfg(windows)]
fn windows_basic_info(
    file: &fs::File,
) -> io::Result<windows_sys::Win32::Storage::FileSystem::FILE_BASIC_INFO> {
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO,
    };

    let mut information = FILE_BASIC_INFO {
        CreationTime: 0,
        LastAccessTime: 0,
        LastWriteTime: 0,
        ChangeTime: 0,
        FileAttributes: 0,
    };
    // SAFETY: the file handle remains open and `information` has the Win32 layout and size.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&mut information as *mut FILE_BASIC_INFO).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(information)
}

#[cfg(windows)]
pub(crate) fn hard_link_count(file: &fs::File) -> io::Result<u64> {
    Ok(u64::from(windows_file_information(file)?.nNumberOfLinks))
}

#[cfg(windows)]
pub(crate) fn file_identity(file: &fs::File) -> io::Result<FileIdentity> {
    windows_file_identity(file)
}

#[cfg(windows)]
fn windows_file_identity(
    file: &impl std::os::windows::io::AsRawHandle,
) -> io::Result<FileIdentity> {
    Ok(identity_from_information(&windows_file_information(file)?))
}

#[cfg(windows)]
fn identity_from_information(
    information: &windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION,
) -> FileIdentity {
    FileIdentity::from_observation(
        u64::from(information.dwVolumeSerialNumber),
        (u64::from(information.nFileIndexHigh) << 32) | u64::from(information.nFileIndexLow),
    )
}

#[cfg(windows)]
fn windows_file_information(
    file: &impl std::os::windows::io::AsRawHandle,
) -> io::Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::mem::MaybeUninit;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    let mut information = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: the file owns a valid handle, and the pointer provides writable storage that the
    // API fully initializes before returning a nonzero result.
    let succeeded =
        unsafe { GetFileInformationByHandle(file.as_raw_handle(), information.as_mut_ptr()) };
    if succeeded == 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: a nonzero result guarantees that GetFileInformationByHandle initialized the
        // entire BY_HANDLE_FILE_INFORMATION value.
        Ok(unsafe { information.assume_init() })
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn hard_link_count(_file: &fs::File) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "hard-link count is not available on this host",
    ))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn file_identity(_file: &fs::File) -> io::Result<FileIdentity> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "file identity is not available on this host",
    ))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn file_change_time(
    _file: &fs::File,
    _metadata: &fs::Metadata,
) -> io::Result<(i64, i64)> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "file change time is not available on this host",
    ))
}

#[cfg(unix)]
fn unix_child_name(name: &std::ffi::OsStr) -> io::Result<std::ffi::CString> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;

    let mut components = Path::new(name).components();
    if !matches!(components.next(), Some(Component::Normal(component)) if component == name)
        || components.next().is_some()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "child name must be exactly one normal relative component",
        ));
    }
    CString::new(name.as_bytes()).map_err(Into::into)
}

#[cfg(unix)]
fn open_unix_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    flags: libc::c_int,
) -> io::Result<fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};

    let encoded_name = unix_child_name(name)?;
    // SAFETY: parent owns a live descriptor, name is a NUL-terminated single component, and a
    // successful openat result transfers one newly owned descriptor to this function.
    let descriptor = unsafe { libc::openat(parent.as_raw_fd(), encoded_name.as_ptr(), flags) };
    if descriptor < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: descriptor is a newly owned successful openat result.
        Ok(unsafe { fs::File::from_raw_fd(descriptor) })
    }
}

#[cfg(unix)]
pub(crate) fn create_new_regular_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};

    let encoded_name = unix_child_name(name)?;
    // SAFETY: parent owns a live descriptor, name is one NUL-terminated child component, and a
    // successful openat result transfers one newly owned descriptor to this function. Mode 0666
    // preserves the process-umask default captured by the publication protocol before the file is
    // restricted to owner-only while its bytes are initialized.
    let descriptor = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            encoded_name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            0o666,
        )
    };
    if descriptor < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: descriptor is a newly owned successful openat result.
        Ok(unsafe { fs::File::from_raw_fd(descriptor) })
    }
}

#[cfg(unix)]
pub(crate) fn create_new_directory_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;

    let name_c = unix_child_name(name)?;
    // SAFETY: parent and the validated NUL-terminated child name remain live for the call. Mode
    // 0777 matches std::fs::create_dir before the process umask is applied.
    let status = unsafe { libc::mkdirat(parent.as_raw_fd(), name_c.as_ptr(), 0o777) };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    match open_directory_child_nofollow(parent, name) {
        Ok(directory) => Ok(directory),
        Err(primary) => Err(io::Error::new(
            primary.kind(),
            format!(
                "{primary}; newly created directory identity could not be captured and was left untouched"
            ),
        )),
    }
}

#[cfg(unix)]
pub(crate) fn open_directory_nofollow(path: &Path) -> io::Result<fs::File> {
    use std::ffi::CString;
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;

    let path = CString::new(path.as_os_str().as_bytes())?;
    // This ambient entry point is used only for a filesystem namespace root. Callers which open
    // an arbitrary absolute path walk its components with open_directory_child_nofollow.
    let descriptor = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if descriptor < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: descriptor is a newly owned successful open result.
        Ok(unsafe { fs::File::from_raw_fd(descriptor) })
    }
}

#[cfg(unix)]
pub(crate) fn open_absolute_directory_path_nofollow(path: &Path) -> io::Result<fs::File> {
    use std::path::Component;

    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "secure directory path must be absolute",
        ));
    }
    let mut current = open_directory_nofollow(Path::new("/"))?;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => {
                current = open_directory_child_nofollow(&current, name)?;
            }
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "secure directory path contains a non-normal component",
                ));
            }
        }
    }
    Ok(current)
}

/// `root` with its existing ancestors canonicalized and the rest kept as
/// given; the final component is never resolved here.
#[cfg(unix)]
pub(crate) fn resolve_ancestor_links(root: &Path) -> io::Result<PathBuf> {
    let Some(name) = root.file_name() else {
        return Ok(root.to_path_buf());
    };
    let mut pending = vec![name.to_os_string()];
    let mut ancestor = root.parent();
    while let Some(directory) = ancestor {
        match fs::canonicalize(directory) {
            Ok(mut resolved) => {
                resolved.extend(pending.iter().rev());
                return Ok(resolved);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // A missing `..` cannot be carried over without changing
                // which directory the path names.
                let Some(name) = directory.file_name() else {
                    return Ok(root.to_path_buf());
                };
                pending.push(name.to_os_string());
                ancestor = directory.parent();
            }
            Err(error) => return Err(error),
        }
    }
    Ok(root.to_path_buf())
}

#[cfg(not(unix))]
pub(crate) fn resolve_ancestor_links(root: &Path) -> io::Result<PathBuf> {
    Ok(root.to_path_buf())
}

/// Opens an absolute directory path component-by-component and creates only absent directory
/// components relative to an already-retained parent. Existing links are never followed and no
/// ambient write occurs before the parent descriptor is verified.
#[cfg(unix)]
pub(crate) fn open_or_create_absolute_directory_path_nofollow(path: &Path) -> io::Result<fs::File> {
    use std::path::Component;

    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "secure directory path must be absolute",
        ));
    }
    let mut current = open_directory_nofollow(Path::new("/"))?;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => {
                current = match open_directory_child_nofollow(&current, name) {
                    Ok(directory) => directory,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        match create_new_directory_child(&current, name) {
                            Ok(directory) => {
                                sync_directory(&current)?;
                                directory
                            }
                            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                                open_directory_child_nofollow(&current, name)?
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    Err(error) => return Err(error),
                };
            }
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "secure directory path contains a non-normal component",
                ));
            }
        }
    }
    Ok(current)
}

#[cfg(unix)]
pub(crate) fn open_directory_child_nofollow(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    open_unix_child(
        parent,
        name,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
    )
}

#[cfg(unix)]
fn open_identified_regular_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<(fs::File, FileIdentity)> {
    let file = open_unix_child(
        parent,
        name,
        libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
    )?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "entry is not a regular file",
        ));
    }
    Ok((file, identity_from_metadata(&metadata)))
}

#[cfg(unix)]
fn open_or_create_regular_child_read_write_nofollow(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};

    let encoded_name = unix_child_name(name)?;
    // SAFETY: parent is a retained directory descriptor and name is one
    // NUL-terminated component. The returned descriptor is newly owned.
    let descriptor = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            encoded_name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            0o666,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: descriptor is the owned successful openat result above.
    let file = unsafe { fs::File::from_raw_fd(descriptor) };
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "descriptor-relative lifecycle lock is not a regular file",
        ));
    }
    Ok(file)
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenedChildKind {
    Directory,
    RegularFile,
    #[allow(
        dead_code,
        reason = "Unix rejects links at open; Windows classifies reparse handles"
    )]
    ReparsePoint,
    Unsupported,
}

#[cfg(unix)]
fn unix_child_kind(metadata: &fs::Metadata) -> OpenedChildKind {
    if metadata.is_dir() {
        OpenedChildKind::Directory
    } else if metadata.is_file() {
        OpenedChildKind::RegularFile
    } else {
        OpenedChildKind::Unsupported
    }
}

// Keep the classification handle live until the typed open has been
// checked against the identity from the same observation as the kind.
struct ClassifiedChild {
    file: fs::File,
    kind: OpenedChildKind,
    identity: FileIdentity,
}

pub(crate) fn open_any_child_nofollow(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<(fs::File, OpenedChildKind)> {
    let child = open_classified_child(parent, name)?;
    Ok((child.file, child.kind))
}

#[cfg(unix)]
fn open_classified_child(parent: &fs::File, name: &std::ffi::OsStr) -> io::Result<ClassifiedChild> {
    let file = open_unix_child(
        parent,
        name,
        libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
    )?;
    let metadata = file.metadata()?;
    Ok(ClassifiedChild {
        file,
        kind: unix_child_kind(&metadata),
        identity: identity_from_metadata(&metadata),
    })
}

#[cfg(unix)]
pub(crate) fn open_child_for_secure_tree_use(
    _parent: &fs::File,
    _name: &std::ffi::OsStr,
    classification_anchor: fs::File,
    _kind: OpenedChildKind,
) -> io::Result<fs::File> {
    Ok(classification_anchor)
}

#[cfg(unix)]
pub(crate) fn read_directory_names_bounded(
    directory: &fs::File,
    maximum_entries: usize,
    checkpoint: impl FnMut() -> io::Result<()>,
) -> io::Result<Vec<std::ffi::OsString>> {
    read_directory_names_with_limit(directory, Some(maximum_entries), checkpoint)
}

#[cfg(unix)]
pub(crate) fn read_directory_names_with_limit(
    directory: &fs::File,
    maximum_entries: Option<usize>,
    mut checkpoint: impl FnMut() -> io::Result<()>,
) -> io::Result<Vec<std::ffi::OsString>> {
    let mut entries = cap_primitives::fs::read_base_dir(directory)?;
    let mut names = Vec::new();
    loop {
        checkpoint()?;
        let Some(entry) = entries.next() else {
            break;
        };
        let name = entry?.file_name();
        if maximum_entries.is_some_and(|limit| names.len() >= limit) {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "directory exceeds the retained enumeration entry limit",
            ));
        }
        names.push(name);
    }
    names.sort();
    Ok(names)
}

/// The stamps of the regular files in `directory`: `fstatat` without
/// following links for each name of one `readdir` pass.
#[cfg(unix)]
fn directory_regular_file_stamps(
    directory: &fs::File,
    selected: impl Fn(&std::ffi::OsStr) -> bool,
) -> io::Result<Vec<(std::ffi::OsString, FileStamp)>> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::AsRawFd;

    let mut stamps = Vec::new();
    for entry in cap_primitives::fs::read_base_dir(directory)? {
        let name = entry?.file_name();
        if !selected(&name) {
            continue;
        }
        let Ok(c_name) = std::ffi::CString::new(name.as_bytes()) else {
            continue;
        };
        let mut status = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: the directory descriptor stays open, the name is NUL-terminated and
        // `status` is writable storage that fstatat fully initializes on success.
        let result = unsafe {
            libc::fstatat(
                directory.as_raw_fd(),
                c_name.as_ptr(),
                status.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::NotFound {
                continue;
            }
            return Err(error);
        }
        // SAFETY: fstatat returned success, so it initialized `status`.
        let status = unsafe { status.assume_init() };
        if status.st_mode & libc::S_IFMT != libc::S_IFREG {
            continue;
        }
        #[allow(clippy::unnecessary_cast)]
        let stamp = FileStamp::from_observation(
            FileIdentity::from_observation(status.st_dev as u64, status.st_ino as u64),
            status.st_size as u64,
            change_time_as_system_time((status.st_mtime as i64, status.st_mtime_nsec as i64)),
            change_time_as_system_time((status.st_ctime as i64, status.st_ctime_nsec as i64)),
        );
        stamps.push((name, stamp));
    }
    Ok(stamps)
}

#[cfg(unix)]
pub(crate) fn visit_directory_names<E: From<io::Error>>(
    directory: &fs::File,
    mut visitor: impl FnMut(std::ffi::OsString) -> Result<(), E>,
) -> Result<(), E> {
    let entries = cap_primitives::fs::read_base_dir(directory)?;
    for entry in entries {
        visitor(entry?.file_name())?;
    }
    Ok(())
}

#[cfg(any(test, windows))]
fn windows_api_path_from_utf16(mut path: Vec<u16>, absolute: bool) -> Vec<u16> {
    const BACKSLASH: u16 = b'\\' as u16;
    const FORWARD_SLASH: u16 = b'/' as u16;
    const QUESTION_MARK: u16 = b'?' as u16;
    const DOT: u16 = b'.' as u16;

    let has_device_prefix = path.starts_with(&[BACKSLASH, BACKSLASH, QUESTION_MARK, BACKSLASH])
        || path.starts_with(&[BACKSLASH, BACKSLASH, DOT, BACKSLASH]);
    if absolute && !has_device_prefix {
        for unit in &mut path {
            if *unit == FORWARD_SLASH {
                *unit = BACKSLASH;
            }
        }
        let mut extended = if path.starts_with(&[BACKSLASH, BACKSLASH]) {
            r"\\?\UNC\".encode_utf16().collect::<Vec<_>>()
        } else {
            r"\\?\".encode_utf16().collect::<Vec<_>>()
        };
        if path.starts_with(&[BACKSLASH, BACKSLASH]) {
            extended.extend_from_slice(&path[2..]);
        } else {
            extended.extend_from_slice(&path);
        }
        path = extended;
    }
    path.push(0);
    path
}

#[cfg(windows)]
fn windows_api_path(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;

    let path = std::path::absolute(path)?;
    let encoded = path.as_os_str().encode_wide().collect::<Vec<_>>();
    if encoded.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows path contains NUL",
        ));
    }
    Ok(windows_api_path_from_utf16(encoded, true))
}

#[cfg(unix)]
pub(crate) fn verify_owner_only_acl(file: &fs::File) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let metadata = file.metadata()?;
    // SAFETY: geteuid has no preconditions and reads only process credentials.
    let current_uid = unsafe { libc::geteuid() };
    if metadata.uid() != current_uid || metadata.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "state object must be owned by the current user and owner-only",
        ));
    }
    #[cfg(target_os = "macos")]
    macos_acl::verify_owner_only_acl(file, current_uid)?;
    Ok(())
}

#[cfg(windows)]
#[allow(
    dead_code,
    reason = "DirectoryAnchor callers are introduced by the following Windows full-dump task"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EffectiveTokenSource {
    Thread,
    Process,
}

#[cfg(windows)]
fn verify_thread_token_fallback_error(error: u32) -> io::Result<()> {
    use windows_sys::Win32::Foundation::ERROR_NO_TOKEN;

    if error == ERROR_NO_TOKEN {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(error as i32))
    }
}

#[cfg(windows)]
#[allow(
    dead_code,
    reason = "DirectoryAnchor callers are introduced by the following Windows full-dump task"
)]
struct ProcessToken {
    handle: windows_sys::Win32::Foundation::HANDLE,
    user: Vec<u8>,
    source: EffectiveTokenSource,
}

#[cfg(windows)]
impl ProcessToken {
    fn current_user() -> io::Result<Self> {
        use std::ptr;
        use windows_sys::Win32::Foundation::{CloseHandle, ERROR_NO_TOKEN};
        use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY};
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
        };

        let mut handle = ptr::null_mut();
        // SAFETY: GetCurrentThread returns a valid pseudo-handle; handle is writable storage and
        // OpenAsSelf is true so an impersonating caller can inspect its effective token.
        let source =
            if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut handle) } != 0 {
                EffectiveTokenSource::Thread
            } else {
                let error = io::Error::last_os_error();
                let error_code = error.raw_os_error().unwrap_or_default() as u32;
                verify_thread_token_fallback_error(error_code)?;
                debug_assert_eq!(error_code, ERROR_NO_TOKEN);
                // SAFETY: GetCurrentProcess returns a valid pseudo-handle; handle is writable storage.
                if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                EffectiveTokenSource::Process
            };

        let mut length = 0;
        // SAFETY: the first call requests the buffer size without supplying a buffer.
        unsafe {
            GetTokenInformation(handle, TokenUser, ptr::null_mut(), 0, &mut length);
        }
        if length == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: OpenProcessToken returned this owned handle.
            unsafe { CloseHandle(handle) };
            return Err(error);
        }

        let mut user = vec![0; length as usize];
        // SAFETY: user provides the byte capacity requested by the preceding call.
        if unsafe {
            GetTokenInformation(
                handle,
                TokenUser,
                user.as_mut_ptr().cast(),
                length,
                &mut length,
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            // SAFETY: OpenProcessToken returned this owned handle.
            unsafe { CloseHandle(handle) };
            return Err(error);
        }

        Ok(Self {
            handle,
            user,
            source,
        })
    }

    fn user_sid(&self) -> windows_sys::Win32::Security::PSID {
        use windows_sys::Win32::Security::TOKEN_USER;

        // SAFETY: GetTokenInformation initialized the buffer as TOKEN_USER, including the SID
        // pointer, and the buffer remains owned by self for this borrow.
        unsafe {
            std::ptr::read_unaligned(self.user.as_ptr().cast::<TOKEN_USER>())
                .User
                .Sid
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessToken {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;

        // SAFETY: self.handle is an owned token handle returned by OpenThreadToken or
        // OpenProcessToken.
        unsafe { CloseHandle(self.handle) };
    }
}

#[cfg(windows)]
#[allow(
    dead_code,
    reason = "DirectoryAnchor callers are introduced by the following Windows full-dump task"
)]
struct OwnerOnlySecurityAttributes {
    token: ProcessToken,
    sid_string: windows_sys::core::PWSTR,
    security_descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
    attributes: windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
}

#[cfg(windows)]
impl OwnerOnlySecurityAttributes {
    fn current_user() -> io::Result<Self> {
        Self::for_current_user(|sid| format!("D:P(A;;FA;;;{sid})"))
    }

    fn for_current_user(dacl: impl FnOnce(&str) -> String) -> io::Result<Self> {
        use std::mem::size_of;
        use std::ptr;
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        };
        use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;

        let token = ProcessToken::current_user()?;
        let mut sid_string = ptr::null_mut();
        // SAFETY: token.user_sid() is valid while token is live, and sid_string is writable.
        if unsafe { ConvertSidToStringSidW(token.user_sid(), &mut sid_string) } == 0 {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: ConvertSidToStringSidW returned a NUL-terminated UTF-16 string allocated by
        // LocalAlloc, which remains live until OwnerOnlySecurityAttributes is dropped.
        let sid_length = unsafe {
            let mut length = 0;
            while *sid_string.add(length) != 0 {
                length += 1;
            }
            length
        };
        // SAFETY: sid_length stops at the allocation's terminating NUL. A SID
        // string produced by Windows contains ASCII digits, letters and hyphens.
        let sid =
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(sid_string, sid_length) });
        let sddl: Vec<u16> = dacl(&sid).encode_utf16().chain([0]).collect();

        let mut security_descriptor = ptr::null_mut();
        // SAFETY: sddl is NUL-terminated for the duration of the call and the descriptor output
        // pointer is writable.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut security_descriptor,
                ptr::null_mut(),
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            // SAFETY: ConvertSidToStringSidW allocated sid_string with LocalAlloc.
            unsafe { LocalFree(sid_string.cast()) };
            return Err(error);
        }

        Ok(Self {
            token,
            sid_string,
            security_descriptor,
            attributes: SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: security_descriptor,
                bInheritHandle: 0,
            },
        })
    }

    fn as_ptr(&self) -> *const windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
        let _ = self.token.handle;
        &self.attributes
    }

    fn security_descriptor(&self) -> windows_sys::Win32::Security::PSECURITY_DESCRIPTOR {
        self.security_descriptor
    }
}

#[cfg(windows)]
impl Drop for OwnerOnlySecurityAttributes {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::LocalFree;

        // SAFETY: both pointers were allocated by documented APIs with LocalAlloc semantics.
        unsafe {
            LocalFree(self.security_descriptor);
            LocalFree(self.sid_string.cast());
        }
    }
}

#[cfg(windows)]
#[allow(
    dead_code,
    reason = "DirectoryAnchor callers are introduced by the following Windows full-dump task"
)]
struct LocalSecurityDescriptor(windows_sys::Win32::Security::PSECURITY_DESCRIPTOR);

#[cfg(windows)]
impl Drop for LocalSecurityDescriptor {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::LocalFree;

        // SAFETY: GetSecurityInfo returns this descriptor through LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

#[cfg(windows)]
#[allow(
    dead_code,
    reason = "DirectoryAnchor callers are introduced by the following Windows full-dump task"
)]
pub(crate) fn open_directory_nofollow(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::io::FromRawHandle;
    use std::ptr;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        READ_CONTROL,
    };

    let path = windows_api_path(path)?;
    // SAFETY: path is NUL-terminated and all scalar arguments are documented Win32 flags.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateFileW returned an owned, valid file handle.
    let file = unsafe { fs::File::from_raw_handle(handle) };
    let attributes = windows_file_information(&file)?.dwFileAttributes;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory path resolves to a reparse point",
        ));
    }
    if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory path does not resolve to a directory",
        ));
    }
    Ok(file)
}

/// Отклонить `.` и `..` до нормализации пути.
///
/// `std::path::absolute` на Windows разрешает их лексически, по правилам
/// `GetFullPathName`, и после неё путь выглядит нормальным. На Unix она их
/// сохраняет, и такой путь отклоняется. Проверка до нормализации даёт обеим
/// ОС одно правило и один текст отказа.
#[cfg(windows)]
fn reject_non_normal_path_components(path: &Path) -> io::Result<()> {
    use std::path::Component;

    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "secure directory path contains a non-normal component",
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn open_absolute_directory_path_nofollow(path: &Path) -> io::Result<fs::File> {
    use std::path::Component;

    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "secure directory path must be absolute",
        ));
    }
    reject_non_normal_path_components(path)?;
    let absolute = std::path::absolute(path)?;
    let mut components = absolute.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "secure Windows directory path has no prefix",
        ));
    };
    if !matches!(components.next(), Some(Component::RootDir)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "secure Windows directory path has no root component",
        ));
    }
    let mut anchor = PathBuf::from(prefix.as_os_str());
    anchor.push(r"\");
    let mut current = open_directory_nofollow(&anchor)?;
    for component in components {
        match component {
            Component::Normal(name) => {
                current = open_directory_child_nofollow(&current, name)?;
            }
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "secure directory path contains a non-normal component",
                ));
            }
        }
    }
    Ok(current)
}

#[cfg(windows)]
pub(crate) fn open_or_create_absolute_directory_path_nofollow(path: &Path) -> io::Result<fs::File> {
    use std::path::Component;

    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "secure directory path must be absolute",
        ));
    }
    reject_non_normal_path_components(path)?;
    let absolute = std::path::absolute(path)?;
    let mut components = absolute.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "secure Windows directory path has no prefix",
        ));
    };
    if !matches!(components.next(), Some(Component::RootDir)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "secure Windows directory path has no root component",
        ));
    }
    let mut anchor = PathBuf::from(prefix.as_os_str());
    anchor.push(r"\");
    let mut current = open_directory_nofollow(&anchor)?;
    for component in components {
        match component {
            Component::Normal(name) => {
                current = match open_directory_child_nofollow(&current, name) {
                    Ok(directory) => directory,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        match create_new_directory_child(&current, name) {
                            Ok(directory) => directory,
                            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                                open_directory_child_nofollow(&current, name)?
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    Err(error) => return Err(error),
                };
            }
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "secure directory path contains a non-normal component",
                ));
            }
        }
    }
    Ok(current)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn open_directory_nofollow(_path: &Path) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "secure no-follow directory roots are unavailable on this host",
    ))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn open_absolute_directory_path_nofollow(_path: &Path) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "secure no-follow directory paths are unavailable on this host",
    ))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn open_or_create_absolute_directory_path_nofollow(
    _path: &Path,
) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "secure no-follow directory creation is unavailable on this host",
    ))
}

#[cfg(windows)]
#[repr(C)]
struct NtUnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: windows_sys::core::PWSTR,
}

#[cfg(windows)]
#[repr(C)]
struct NtObjectAttributes {
    length: u32,
    root_directory: windows_sys::Win32::Foundation::HANDLE,
    object_name: *mut NtUnicodeString,
    attributes: u32,
    security_descriptor: *mut std::ffi::c_void,
    security_quality_of_service: *mut std::ffi::c_void,
}

#[cfg(windows)]
#[repr(C)]
union NtIoStatusStatus {
    status: i32,
    pointer: *mut std::ffi::c_void,
}

#[cfg(windows)]
#[repr(C)]
struct NtIoStatusBlock {
    status: NtIoStatusStatus,
    information: usize,
}

#[cfg(windows)]
unsafe extern "system" {
    fn NtCreateFile(
        file_handle: *mut windows_sys::Win32::Foundation::HANDLE,
        desired_access: u32,
        object_attributes: *mut NtObjectAttributes,
        io_status_block: *mut NtIoStatusBlock,
        allocation_size: *mut i64,
        file_attributes: u32,
        share_access: u32,
        create_disposition: u32,
        create_options: u32,
        ea_buffer: *mut std::ffi::c_void,
        ea_length: u32,
    ) -> i32;
    fn NtSetInformationFile(
        file_handle: windows_sys::Win32::Foundation::HANDLE,
        io_status_block: *mut NtIoStatusBlock,
        file_information: *mut std::ffi::c_void,
        length: u32,
        file_information_class: u32,
    ) -> i32;
    fn NtSetSecurityObject(
        handle: windows_sys::Win32::Foundation::HANDLE,
        security_information: u32,
        security_descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

#[cfg(windows)]
fn nt_status_error(status: i32) -> io::Error {
    // SAFETY: RtlNtStatusToDosError accepts all NTSTATUS values and returns a Win32 error code.
    let error = unsafe { RtlNtStatusToDosError(status) };
    io::Error::from_raw_os_error(error as i32)
}

#[cfg(windows)]
fn relative_child_name(name: &std::ffi::OsStr) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Component;

    let mut components = Path::new(name).components();
    if !matches!(components.next(), Some(Component::Normal(component)) if component == name)
        || components.next().is_some()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory child name must be exactly one normal relative component",
        ));
    }
    let wide = name.encode_wide().collect::<Vec<_>>();
    if wide.is_empty()
        || wide.iter().any(|unit| {
            *unit == 0 || *unit == b'\\' as u16 || *unit == b'/' as u16 || *unit == b':' as u16
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory child name must not contain separators, a stream name, or NUL",
        ));
    }
    Ok(wide)
}

#[cfg(windows)]
fn validate_directory_handle(file: &impl std::os::windows::io::AsRawHandle) -> io::Result<()> {
    validate_directory_attributes(windows_file_information(file)?.dwFileAttributes)
}

#[cfg(windows)]
fn validate_directory_attributes(attributes: u32) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    };

    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory child resolves to a reparse point",
        ));
    }
    if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory child does not resolve to a directory",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn nt_create_options_for_std_file(desired_access: u32, create_options: u32) -> io::Result<u32> {
    use windows_sys::Win32::Foundation::{
        GENERIC_ALL, GENERIC_EXECUTE, GENERIC_READ, GENERIC_WRITE,
    };
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;

    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
    let generic_synchronous_access = GENERIC_ALL | GENERIC_EXECUTE | GENERIC_READ | GENERIC_WRITE;
    if desired_access & SYNCHRONIZE == 0 && desired_access & generic_synchronous_access == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "std::fs::File native handles require SYNCHRONIZE-compatible access",
        ));
    }
    Ok(create_options | FILE_SYNCHRONOUS_IO_NONALERT)
}

#[cfg(windows)]
fn query_parent_case_sensitive_flags(parent: &fs::File) -> io::Result<u32> {
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileCaseSensitiveInfo, GetFileInformationByHandleEx,
    };

    #[repr(C)]
    struct FileCaseSensitiveInformation {
        flags: u32,
    }

    #[cfg(test)]
    if let Some(error) = TEST_CASE_SENSITIVITY_QUERY_ERROR.with(|slot| slot.get()) {
        return Err(io::Error::from_raw_os_error(error as i32));
    }

    let mut information = FileCaseSensitiveInformation { flags: 0 };
    // SAFETY: parent retains a valid directory handle and information is a writable buffer with
    // the exact FileCaseSensitiveInfo layout and size.
    if unsafe {
        GetFileInformationByHandleEx(
            parent.as_raw_handle(),
            FileCaseSensitiveInfo,
            (&mut information as *mut FileCaseSensitiveInformation).cast(),
            size_of::<FileCaseSensitiveInformation>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(information.flags)
}

/// Windows can decline an information class at two layers: a file system without the
/// feature, and the Win32 entry point on a build that does not carry the information class.
/// Windows Server 2019 (build 17763) is the measured case of the second — `fsutil`, which asks
/// through `NtQueryInformationFile`, answers for the same directory that
/// `GetFileInformationByHandleEx` rejects with `ERROR_INVALID_PARAMETER`.
#[cfg(windows)]
fn information_class_is_unsupported(error: &io::Error) -> bool {
    use windows_sys::Win32::Foundation::{
        ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER,
        ERROR_NOT_SUPPORTED,
    };

    matches!(
        error.raw_os_error(),
        Some(code)
            if code == ERROR_INVALID_FUNCTION as i32
                || code == ERROR_INVALID_PARAMETER as i32
                || code == ERROR_NOT_SUPPORTED as i32
                || code == ERROR_CALL_NOT_IMPLEMENTED as i32
    )
}

#[cfg(windows)]
fn relative_child_object_attributes(parent: &fs::File) -> io::Result<u32> {
    const OBJ_CASE_INSENSITIVE: u32 = 0x40;
    const FILE_CS_FLAG_CASE_SENSITIVE_DIR: u32 = 1;

    let flags = match query_parent_case_sensitive_flags(parent) {
        Ok(flags) => flags,
        // A declined query is an answer about the platform, not an unproven parent. Where the
        // file system lacks the feature no directory can be case-sensitive and the insensitive
        // match is exact; where only the Win32 entry point lacks the class, this open matches
        // names the way every ordinary Win32 open on that host already does, including std::fs.
        // Refusing instead would strand the whole surface on a host that is merely older.
        // Every other failure still leaves the parent unproven and fails closed.
        Err(error) if information_class_is_unsupported(&error) => return Ok(OBJ_CASE_INSENSITIVE),
        Err(error) => {
            return Err(io::Error::new(
                error.kind(),
                format!("failed to query parent directory case-sensitive state: {error}"),
            ))
        }
    };
    if flags & !FILE_CS_FLAG_CASE_SENSITIVE_DIR != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("parent directory reported unsupported case-sensitive flags 0x{flags:08x}"),
        ));
    }
    Ok(if flags & FILE_CS_FLAG_CASE_SENSITIVE_DIR != 0 {
        0
    } else {
        OBJ_CASE_INSENSITIVE
    })
}

#[cfg(windows)]
fn open_relative_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    desired_access: u32,
    file_attributes: u32,
    create_disposition: u32,
    create_options: u32,
    security_descriptor: Option<windows_sys::Win32::Security::PSECURITY_DESCRIPTOR>,
) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    open_relative_child_with_share_access(
        parent,
        name,
        desired_access,
        file_attributes,
        create_disposition,
        create_options,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        security_descriptor,
    )
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn open_relative_child_with_share_access(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    desired_access: u32,
    file_attributes: u32,
    create_disposition: u32,
    create_options: u32,
    share_access: u32,
    security_descriptor: Option<windows_sys::Win32::Security::PSECURITY_DESCRIPTOR>,
) -> io::Result<fs::File> {
    let create_options = nt_create_options_for_std_file(desired_access, create_options)?;
    open_relative_child_handle(
        parent,
        name,
        desired_access,
        file_attributes,
        create_disposition,
        create_options,
        share_access,
        security_descriptor,
    )
    .map(fs::File::from)
}

/// Open a descriptor-relative child with exactly the native access and options.
/// The caller selects synchronous I/O before converting an owned handle to a File.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn open_relative_child_handle(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    desired_access: u32,
    file_attributes: u32,
    create_disposition: u32,
    create_options: u32,
    share_access: u32,
    security_descriptor: Option<windows_sys::Win32::Security::PSECURITY_DESCRIPTOR>,
) -> io::Result<std::os::windows::io::OwnedHandle> {
    use std::mem::size_of;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr;

    let object_attributes = relative_child_object_attributes(parent)?;
    let mut name = relative_child_name(name)?;
    let byte_length = name
        .len()
        .checked_mul(size_of::<u16>())
        .and_then(|length| u16::try_from(length).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "child name is too long"))?;
    let mut object_name = NtUnicodeString {
        length: byte_length,
        maximum_length: byte_length,
        buffer: name.as_mut_ptr(),
    };
    let mut attributes = NtObjectAttributes {
        length: size_of::<NtObjectAttributes>() as u32,
        root_directory: parent.as_raw_handle(),
        object_name: &mut object_name,
        attributes: object_attributes,
        security_descriptor: security_descriptor.unwrap_or(ptr::null_mut()).cast(),
        security_quality_of_service: ptr::null_mut(),
    };
    let mut status = NtIoStatusBlock {
        status: NtIoStatusStatus { status: 0 },
        information: 0,
    };
    let mut handle = ptr::null_mut();
    // SAFETY: the root handle is borrowed from parent, and all pointers refer to valid mutable
    // storage for the duration of NtCreateFile. The child name is validated as one relative
    // component, so RootDirectory binds the operation to the retained parent handle.
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            desired_access,
            &mut attributes,
            &mut status,
            ptr::null_mut(),
            file_attributes,
            share_access,
            create_disposition,
            create_options,
            ptr::null_mut(),
            0,
        )
    };
    if result < 0 {
        return Err(nt_status_error(result));
    }
    // SAFETY: a non-error NtCreateFile result returns an owned file handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

#[cfg(unix)]
fn open_identified_directory_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<(fs::File, FileIdentity)> {
    let file = open_directory_child_nofollow(parent, name)?;
    let identity = file_identity(&file)?;
    Ok((file, identity))
}

#[cfg(windows)]
pub(crate) fn open_directory_child_nofollow(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    open_identified_directory_child(parent, name).map(|(file, _)| file)
}

#[cfg(windows)]
fn open_directory_child_handle(parent: &fs::File, name: &std::ffi::OsStr) -> io::Result<fs::File> {
    const FILE_OPEN: u32 = 0x0000_0001;
    const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, READ_CONTROL, SYNCHRONIZE,
    };

    open_relative_child(
        parent,
        name,
        FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
        0,
        FILE_OPEN,
        FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
        None,
    )
}

// A directory check needs only the attributes. Never reopen the name on
// fallback: the directory may have been replaced since the first open.
#[cfg(windows)]
fn validate_checked_directory(file: &fs::File, attributes: io::Result<u32>) -> io::Result<()> {
    match attributes {
        Ok(value) => validate_directory_attributes(value),
        Err(error) if information_class_is_unsupported(&error) => validate_directory_handle(file),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
fn open_identified_directory_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<(fs::File, FileIdentity)> {
    let file = open_directory_child_handle(parent, name)?;
    let info = windows_file_information(&file)?;
    validate_directory_attributes(info.dwFileAttributes)?;
    Ok((file, identity_from_information(&info)))
}

#[cfg(any(unix, windows))]
pub(crate) fn open_regular_child_nofollow(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    open_identified_regular_child(parent, name).map(|(file, _)| file)
}

#[cfg(windows)]
fn open_identified_regular_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<(fs::File, FileIdentity)> {
    const FILE_OPEN: u32 = 0x0000_0001;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    use windows_sys::Win32::Foundation::GENERIC_READ;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, SYNCHRONIZE,
    };

    let file = open_relative_child(
        parent,
        name,
        GENERIC_READ | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        0,
        FILE_OPEN,
        FILE_OPEN_REPARSE_POINT,
        None,
    )?;
    let info = windows_file_information(&file)?;
    let attributes = info.dwFileAttributes;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "regular child resolves to a reparse point",
        ));
    }
    if attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_DEVICE) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "entry is not a regular file",
        ));
    }
    Ok((file, identity_from_information(&info)))
}

#[cfg(windows)]
fn open_or_create_regular_child_read_write_nofollow(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    const FILE_OPEN_IF: u32 = 0x0000_0003;
    const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, SYNCHRONIZE,
    };

    let file = open_relative_child(
        parent,
        name,
        GENERIC_READ | GENERIC_WRITE | SYNCHRONIZE,
        FILE_ATTRIBUTE_NORMAL,
        FILE_OPEN_IF,
        FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
        None,
    )?;
    let attributes = windows_file_information(&file)?.dwFileAttributes;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "descriptor-relative lifecycle lock resolves to a reparse point",
        ));
    }
    if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "descriptor-relative lifecycle lock is not a regular file",
        ));
    }
    Ok(file)
}

#[cfg(windows)]
fn open_classified_child(parent: &fs::File, name: &std::ffi::OsStr) -> io::Result<ClassifiedChild> {
    const FILE_OPEN: u32 = 0x0000_0001;
    const FILE_OPEN_FOR_BACKUP_INTENT: u32 = 0x0000_4000;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, SYNCHRONIZE};

    // FILE_OPEN_FOR_BACKUP_INTENT is required for an untyped handle to a directory entry.
    // Without it, NtCreateFile reports a directory symlink as not found instead of returning
    // the reparse-point handle that classification must reject.
    let file = open_relative_child(
        parent,
        name,
        FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        0,
        FILE_OPEN,
        FILE_OPEN_FOR_BACKUP_INTENT | FILE_OPEN_REPARSE_POINT,
        None,
    )?;
    let info = windows_file_information(&file)?;
    Ok(ClassifiedChild {
        file,
        kind: windows_child_kind(info.dwFileAttributes),
        identity: identity_from_information(&info),
    })
}

#[cfg(windows)]
pub(crate) fn open_child_for_secure_tree_use(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    classification_anchor: fs::File,
    kind: OpenedChildKind,
) -> io::Result<fs::File> {
    let child = ClassifiedChild {
        identity: file_identity(&classification_anchor)?,
        file: classification_anchor,
        kind,
    };
    open_identified_child_for_secure_tree_use(parent, name, child).map(|(file, _)| file)
}

#[cfg(unix)]
fn open_identified_child_for_secure_tree_use(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    child: ClassifiedChild,
) -> io::Result<(fs::File, FileIdentity)> {
    let file = open_child_for_secure_tree_use(parent, name, child.file, child.kind)?;
    Ok((file, child.identity))
}

#[cfg(windows)]
fn open_identified_child_for_secure_tree_use(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    child: ClassifiedChild,
) -> io::Result<(fs::File, FileIdentity)> {
    let typed = match child.kind {
        OpenedChildKind::Directory => open_directory_child_nofollow(parent, name)?,
        OpenedChildKind::RegularFile => open_regular_child_nofollow(parent, name)?,
        OpenedChildKind::ReparsePoint | OpenedChildKind::Unsupported => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "secure tree cannot use an untyped child handle",
            ))
        }
    };
    // Recheck both properties after the typed open using the same snapshot.
    let info = windows_file_information(&typed)?;
    let identity = identity_from_information(&info);
    if identity != child.identity || windows_child_kind(info.dwFileAttributes) != child.kind {
        return Err(io::Error::other(
            "typed child identity differs from its classification anchor",
        ));
    }
    Ok((typed, identity))
}

#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenedChildKind {
    Directory,
    RegularFile,
    ReparsePoint,
    Unsupported,
}

#[cfg(windows)]
pub(crate) fn opened_child_kind(file: &fs::File) -> io::Result<OpenedChildKind> {
    Ok(windows_child_kind(
        windows_file_information(file)?.dwFileAttributes,
    ))
}

#[cfg(windows)]
fn windows_child_kind(attributes: u32) -> OpenedChildKind {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    };

    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        OpenedChildKind::ReparsePoint
    } else if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        OpenedChildKind::Directory
    } else if attributes & FILE_ATTRIBUTE_DEVICE != 0 {
        OpenedChildKind::Unsupported
    } else {
        OpenedChildKind::RegularFile
    }
}

#[cfg(windows)]
pub(crate) fn open_any_child_for_delete(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    const FILE_OPEN: u32 = 0x0000_0001;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_READ_ATTRIBUTES, SYNCHRONIZE};

    open_relative_child(
        parent,
        name,
        DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        0,
        FILE_OPEN,
        FILE_OPEN_REPARSE_POINT,
        None,
    )
}

#[cfg(windows)]
fn open_child_for_delete_and_attribute_write(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    const FILE_OPEN: u32 = 0x0000_0001;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_READ_ATTRIBUTES, FILE_WRITE_ATTRIBUTES, SYNCHRONIZE,
    };

    open_relative_child(
        parent,
        name,
        DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE,
        0,
        FILE_OPEN,
        FILE_OPEN_REPARSE_POINT,
        None,
    )
}

#[cfg(windows)]
pub(crate) fn delete_open_child(file: &fs::File) -> io::Result<()> {
    // Классическая отметка оставляет имя delete-pending до закрытия последнего
    // дескриптора. POSIX-семантика убирает имя сразу, а открытые дескрипторы
    // продолжают читать старый объект. Неподдерживающий её том использует
    // классическую отметку.
    use std::os::windows::io::AsRawHandle;

    const FILE_DISPOSITION_INFORMATION_EX: u32 = 64;
    const FILE_DISPOSITION_FLAG_DELETE: u32 = 0x0000_0001;
    const FILE_DISPOSITION_FLAG_POSIX_SEMANTICS: u32 = 0x0000_0002;
    const STATUS_NOT_IMPLEMENTED: i32 = 0xC000_0002_u32 as i32;
    const STATUS_INVALID_INFO_CLASS: i32 = 0xC000_0003_u32 as i32;
    const STATUS_INVALID_PARAMETER: i32 = 0xC000_000D_u32 as i32;
    const STATUS_NOT_SUPPORTED: i32 = 0xC000_00BB_u32 as i32;
    const STATUS_INVALID_DEVICE_REQUEST: i32 = 0xC000_0010_u32 as i32;

    let mut flags = FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS;
    let mut status = NtIoStatusBlock {
        status: NtIoStatusStatus { status: 0 },
        information: 0,
    };
    // SAFETY: file is an owned handle opened with DELETE access by the delete-open helpers, and
    // flags/status remain writable for the duration of the native call. Once marked, the only
    // subsequent operation on the handle is Drop/close.
    let result = unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut status,
            (&mut flags as *mut u32).cast(),
            std::mem::size_of_val(&flags) as u32,
            FILE_DISPOSITION_INFORMATION_EX,
        )
    };
    if result >= 0 {
        return Ok(());
    }
    if matches!(
        result,
        STATUS_NOT_IMPLEMENTED
            | STATUS_INVALID_INFO_CLASS
            | STATUS_INVALID_PARAMETER
            | STATUS_NOT_SUPPORTED
            | STATUS_INVALID_DEVICE_REQUEST
    ) {
        return set_delete_disposition(file);
    }
    Err(nt_status_error(result))
}

#[cfg(windows)]
fn directory_query_is_end(restart: bool, error: &io::Error) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES};

    matches!(
        error.raw_os_error(),
        Some(code)
            if code == ERROR_NO_MORE_FILES as i32
                || restart && code == ERROR_FILE_NOT_FOUND as i32
    )
}

#[cfg(all(windows, test))]
fn parse_directory_information_buffer(
    buffer: &[u8],
    names: &mut Vec<std::ffi::OsString>,
) -> io::Result<()> {
    parse_directory_information_buffer_bounded(buffer, names, usize::MAX, &mut || Ok(()))
}

#[cfg(all(windows, test))]
fn parse_directory_information_buffer_bounded(
    buffer: &[u8],
    names: &mut Vec<std::ffi::OsString>,
    maximum_entries: usize,
    checkpoint: &mut impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    visit_directory_information_buffer(buffer, |name| {
        checkpoint()?;
        if names.len() >= maximum_entries {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "directory exceeds the retained enumeration entry limit",
            ));
        }
        names.push(name);
        Ok(())
    })
}

#[cfg(windows)]
fn visit_directory_information_buffer<E: From<io::Error>>(
    buffer: &[u8],
    mut visitor: impl FnMut(std::ffi::OsString) -> Result<(), E>,
) -> Result<(), E> {
    use std::mem::{offset_of, size_of};
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ID_BOTH_DIR_INFO;

    let file_name_offset = offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
    let complete_header_size = size_of::<FILE_ID_BOTH_DIR_INFO>();
    let mut offset = 0usize;
    loop {
        let complete_header_end = offset.checked_add(complete_header_size).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "directory entry complete header offset overflowed",
            )
        })?;
        if complete_header_end > buffer.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "directory entry complete header exceeds the enumeration buffer",
            )
            .into());
        }
        // SAFETY: the complete Rust structure was bounds-checked above; read_unaligned accepts
        // every record offset supplied by the filesystem.
        let entry = unsafe {
            std::ptr::read_unaligned(buffer.as_ptr().add(offset).cast::<FILE_ID_BOTH_DIR_INFO>())
        };
        let name_bytes = entry.FileNameLength as usize;
        if name_bytes == 0 || !name_bytes.is_multiple_of(size_of::<u16>()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "directory entry has an invalid UTF-16 name length",
            )
            .into());
        }
        let name_start = offset.checked_add(file_name_offset).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "directory entry name offset overflowed",
            )
        })?;
        let name_end = name_start.checked_add(name_bytes).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "directory entry name offset overflowed",
            )
        })?;
        if name_end > buffer.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "directory entry name exceeds the enumeration buffer",
            )
            .into());
        }
        let mut name = Vec::with_capacity(name_bytes / size_of::<u16>());
        for unit_offset in (name_start..name_end).step_by(size_of::<u16>()) {
            // SAFETY: every two-byte unit lies within the checked name range; read_unaligned
            // accepts the byte buffer's alignment.
            name.push(unsafe {
                std::ptr::read_unaligned(buffer.as_ptr().add(unit_offset).cast::<u16>())
            });
        }
        let name = std::ffi::OsString::from_wide(&name);
        if name != "." && name != ".." {
            visitor(name)?;
        }

        let next = entry.NextEntryOffset as usize;
        if next == 0 {
            break;
        }
        let minimum_record_bytes = file_name_offset.checked_add(name_bytes).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "directory entry record length overflowed",
            )
        })?;
        if next < minimum_record_bytes || !next.is_multiple_of(8) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "directory entry next-record offset is not 8-byte-aligned or overlaps the name",
            )
            .into());
        }
        offset = offset.checked_add(next).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "directory entry offset overflowed",
            )
        })?;
        if offset >= buffer.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "directory entry offset exceeds the enumeration buffer",
            )
            .into());
        }
    }
    Ok(())
}

#[cfg(windows)]
#[allow(
    dead_code,
    reason = "the following Windows full-dump tree-inspection task consumes retained enumeration"
)]
pub(crate) fn read_directory_names(directory: &fs::File) -> io::Result<Vec<std::ffi::OsString>> {
    read_directory_names_with_limit(directory, None, || Ok(()))
}

#[cfg(windows)]
pub(crate) fn read_directory_names_bounded(
    directory: &fs::File,
    maximum_entries: usize,
    checkpoint: impl FnMut() -> io::Result<()>,
) -> io::Result<Vec<std::ffi::OsString>> {
    read_directory_names_with_limit(directory, Some(maximum_entries), checkpoint)
}

#[cfg(windows)]
pub(crate) fn read_directory_names_with_limit(
    directory: &fs::File,
    maximum_entries: Option<usize>,
    mut checkpoint: impl FnMut() -> io::Result<()>,
) -> io::Result<Vec<std::ffi::OsString>> {
    let mut names = Vec::new();
    visit_directory_names(directory, |name| {
        checkpoint()?;
        if maximum_entries.is_some_and(|limit| names.len() >= limit) {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "directory exceeds the retained enumeration entry limit",
            ));
        }
        names.push(name);
        Ok(())
    })?;
    names.sort();
    Ok(names)
}

#[cfg(windows)]
pub(crate) fn visit_directory_names<E: From<io::Error>>(
    directory: &fs::File,
    mut visitor: impl FnMut(std::ffi::OsString) -> Result<(), E>,
) -> Result<(), E> {
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo, GetFileInformationByHandleEx,
    };

    // resource-limit: workspace.windows-directory-buffer-bytes
    // class: step
    // unit: bytes
    // scope: directory
    // value: 65536
    // resource: Размер буфера одного запроса перечисления имён каталога в Windows.
    // status: unproven
    // origin: #284
    // problem: неизвестно
    // on-reach: имена читаются следующими запросами до конца каталога
    const BUFFER_BYTES: usize = 64 * 1024;

    validate_directory_handle(directory)?;
    let word_count = BUFFER_BYTES.div_ceil(size_of::<usize>());
    let mut storage = vec![0usize; word_count];
    let buffer_bytes = storage.len() * size_of::<usize>();
    let mut restart = true;
    loop {
        let information_class = if restart {
            FileIdBothDirectoryRestartInfo
        } else {
            // The first page already has a zeroed buffer. Later queries
            // must not expose the previous page's tail to the parser.
            storage.fill(0);
            FileIdBothDirectoryInfo
        };
        // SAFETY: storage is writable and pointer-aligned, its byte capacity is supplied exactly,
        // and directory remains a live retained handle throughout enumeration.
        let succeeded = unsafe {
            GetFileInformationByHandleEx(
                directory.as_raw_handle(),
                information_class,
                storage.as_mut_ptr().cast(),
                u32::try_from(buffer_bytes).expect("fixed directory buffer fits u32"),
            )
        };
        if succeeded == 0 {
            let error = io::Error::last_os_error();
            if directory_query_is_end(restart, &error) {
                break;
            }
            return Err(error.into());
        }
        restart = false;

        // SAFETY: storage owns buffer_bytes initialized bytes for this query. The parser performs
        // complete structure, name, and next-record bounds checks before reading each field.
        let buffer =
            unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), buffer_bytes) };
        visit_directory_information_buffer(buffer, &mut visitor)?;
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn open_directory_child_for_rename(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    open_directory_for_rename(
        parent,
        name,
        0,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
    )
}

#[cfg(windows)]
pub(crate) fn rename_released_directory_if(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    expected: FileIdentity,
    target_name: &std::ffi::OsStr,
    is_vacant: impl FnOnce(&fs::File) -> io::Result<bool>,
) -> io::Result<bool> {
    use windows_sys::Win32::Storage::FileSystem::FILE_LIST_DIRECTORY;

    // Every daemon open requests FILE_LIST_DIRECTORY. Deny sharing until the rename completes.
    let claimed = open_directory_for_rename(parent, name, FILE_LIST_DIRECTORY, 0)?;
    if file_identity(&claimed)? != expected {
        return Ok(false);
    }
    verify_owner_only_acl(&claimed)?;
    if !is_vacant(&claimed)? {
        return Ok(false);
    }
    rename_directory_handle_child_no_replace(&claimed, parent, target_name)?;
    Ok(true)
}

#[cfg(not(windows))]
pub(crate) fn rename_released_directory_if(
    _parent: &fs::File,
    _name: &std::ffi::OsStr,
    _expected: FileIdentity,
    _target_name: &std::ffi::OsStr,
    _is_vacant: impl FnOnce(&fs::File) -> io::Result<bool>,
) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "directory retirement on this host requires holding the ownership locks",
    ))
}

#[cfg(windows)]
fn open_directory_for_rename(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    additional_access: u32,
    share_access: u32,
) -> io::Result<fs::File> {
    const FILE_OPEN: u32 = 0x0000_0001;
    const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_READ_ATTRIBUTES, READ_CONTROL, SYNCHRONIZE,
    };

    let file = open_relative_child_with_share_access(
        parent,
        name,
        DELETE | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE | additional_access,
        0,
        FILE_OPEN,
        FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
        share_access,
        None,
    )?;
    validate_directory_handle(&file)?;
    Ok(file)
}

#[cfg(windows)]
pub(crate) fn rename_directory_handle_child_no_replace(
    source: &fs::File,
    destination_parent: &fs::File,
    destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    rename_open_child_no_replace(source, destination_parent, destination_name)
}

#[cfg(windows)]
fn rename_open_child_no_replace(
    source: &fs::File,
    destination_parent: &fs::File,
    destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    rename_open_child(source, destination_parent, destination_name, false)
}

#[cfg(windows)]
fn rename_open_child(
    source: &fs::File,
    destination_parent: &fs::File,
    destination_name: &std::ffi::OsStr,
    replace_if_exists: bool,
) -> io::Result<()> {
    use std::mem::{offset_of, size_of};
    use std::os::windows::io::AsRawHandle;
    use std::ptr;

    #[repr(C)]
    struct RenameInformation {
        flags: u32,
        root_directory: windows_sys::Win32::Foundation::HANDLE,
        file_name_length: u32,
        file_name: [u16; 1],
    }

    const FILE_RENAME_INFORMATION_CLASS: u32 = 10;
    const FILE_RENAME_INFORMATION_EX_CLASS: u32 = 65;
    const FILE_RENAME_REPLACE_IF_EXISTS: u32 = 0x0000_0001;
    const FILE_RENAME_POSIX_SEMANTICS: u32 = 0x0000_0002;

    let (information_class, rename_flags) = if replace_if_exists {
        (
            FILE_RENAME_INFORMATION_EX_CLASS,
            FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS,
        )
    } else {
        (FILE_RENAME_INFORMATION_CLASS, 0)
    };

    let name = relative_child_name(destination_name)?;
    let name_bytes = name
        .len()
        .checked_mul(size_of::<u16>())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "child name is too long"))?;
    // NtSetInformationFile rejects a buffer shorter than the declared
    // structure, whose trailing one-character name array is padded; a
    // one-character name otherwise yields STATUS_INFO_LENGTH_MISMATCH.
    let information_length = offset_of!(RenameInformation, file_name)
        .checked_add(name_bytes)
        .map(|length| length.max(size_of::<RenameInformation>()))
        .and_then(|length| u32::try_from(length).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "child name is too long"))?;
    let word_count = (information_length as usize).div_ceil(size_of::<usize>());
    let mut storage = vec![0usize; word_count];
    let information = storage.as_mut_ptr().cast::<RenameInformation>();
    // SAFETY: storage is pointer-aligned and large enough for the fixed header plus the complete
    // UTF-16 name. All fields are initialized before NtSetInformationFile reads the buffer. The
    // legacy no-replace class interprets the zero low byte as ReplaceIfExists=false; the extended
    // replacement class consumes the complete flags word.
    unsafe {
        ptr::addr_of_mut!((*information).flags).write(rename_flags);
        ptr::addr_of_mut!((*information).root_directory).write(destination_parent.as_raw_handle());
        ptr::addr_of_mut!((*information).file_name_length).write(name_bytes as u32);
        ptr::copy_nonoverlapping(
            name.as_ptr(),
            ptr::addr_of_mut!((*information).file_name).cast::<u16>(),
            name.len(),
        );
    }
    let mut status = NtIoStatusBlock {
        status: NtIoStatusStatus { status: 0 },
        information: 0,
    };
    // SAFETY: source is an owned child handle opened with DELETE access, destination_parent
    // remains live, and the initialized buffer describes one relative destination name.
    let result = unsafe {
        NtSetInformationFile(
            source.as_raw_handle(),
            &mut status,
            information.cast(),
            information_length,
            information_class,
        )
    };
    if result < 0 {
        Err(nt_status_error(result))
    } else {
        Ok(())
    }
}

#[cfg(unix)]
pub(crate) fn create_owner_only_directory_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;

    let encoded_name = unix_child_name(name)?;
    // SAFETY: the retained parent descriptor and validated child name remain live.
    // POSIX permissions start at 0700; the retained handle's verifier also rejects
    // inherited ACL grants before the directory is returned to its caller.
    let status = unsafe { libc::mkdirat(parent.as_raw_fd(), encoded_name.as_ptr(), 0o700) };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    let directory = open_directory_child_nofollow(parent, name)?;
    directory.set_permissions(fs::Permissions::from_mode(0o700))?;
    verify_owner_only_acl(&directory)?;
    Ok(directory)
}

#[cfg(unix)]
pub(crate) fn create_owner_only_file_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};

    let name = unix_child_name(name)?;
    // SAFETY: parent and name remain live, and a successful result transfers one newly owned
    // descriptor. POSIX permissions start at 0600 and O_NOFOLLOW rejects links;
    // the retained handle's verifier checks inherited ACLs before returning a writer.
    let descriptor = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            0o600,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: descriptor is a newly owned successful openat result.
    let file = unsafe { fs::File::from_raw_fd(descriptor) };
    restrict_stage_to_owner(&file)?;
    verify_owner_only_acl(&file)?;
    Ok(file)
}

#[cfg(windows)]
pub(crate) fn create_owner_only_directory_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    const FILE_CREATE: u32 = 0x0000_0002;
    const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, READ_CONTROL,
        SYNCHRONIZE,
    };

    let security = OwnerOnlySecurityAttributes::current_user()?;
    let created = open_relative_child(
        parent,
        name,
        DELETE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
        FILE_ATTRIBUTE_DIRECTORY,
        FILE_CREATE,
        FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
        Some(security.security_descriptor()),
    )?;
    if let Err(error) = validate_directory_handle(&created) {
        return match discard_created_child(&created) {
            Ok(()) => Err(error),
            Err(cleanup) => Err(io::Error::new(
                error.kind(),
                format!("{error}; failed to remove invalid created directory: {cleanup}"),
            )),
        };
    }
    let expected_identity = match file_identity(&created) {
        Ok(identity) => identity,
        Err(error) => {
            return match discard_created_child(&created) {
                Ok(()) => Err(error),
                Err(cleanup) => Err(io::Error::new(
                    error.kind(),
                    format!("{error}; failed to remove unverified created directory: {cleanup}"),
                )),
            };
        }
    };
    let reopened = match open_directory_child_nofollow(parent, name) {
        Ok(reopened) => reopened,
        Err(error) => {
            return match discard_created_child(&created) {
                Ok(()) => Err(error),
                Err(cleanup) => Err(io::Error::new(
                    error.kind(),
                    format!("{error}; failed to remove unreopenable created directory: {cleanup}"),
                )),
            };
        }
    };
    let actual_identity = match file_identity(&reopened) {
        Ok(identity) => identity,
        Err(error) => {
            return match discard_created_child(&created) {
                Ok(()) => Err(error),
                Err(cleanup) => Err(io::Error::new(
                    error.kind(),
                    format!("{error}; failed to remove unverified created directory: {cleanup}"),
                )),
            };
        }
    };
    if actual_identity != expected_identity {
        let error = io::Error::new(
            io::ErrorKind::InvalidData,
            "created directory identity changed before least-privilege reopen",
        );
        return match discard_created_child(&created) {
            Ok(()) => Err(error),
            Err(cleanup) => Err(io::Error::new(
                error.kind(),
                format!("{error}; failed to remove replaced created directory: {cleanup}"),
            )),
        };
    }
    drop(created);
    Ok(reopened)
}

#[cfg(windows)]
pub(crate) fn create_owner_only_file_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    const FILE_CREATE: u32 = 0x0000_0002;
    const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_ATTRIBUTE_NORMAL, SYNCHRONIZE};

    let security = OwnerOnlySecurityAttributes::current_user()?;
    open_relative_child(
        parent,
        name,
        GENERIC_READ | GENERIC_WRITE | DELETE | SYNCHRONIZE,
        FILE_ATTRIBUTE_NORMAL,
        FILE_CREATE,
        FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
        Some(security.security_descriptor()),
    )
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn create_owner_only_directory_child(
    _parent: &fs::File,
    _name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "owner-only directory creation is unavailable on this host",
    ))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn create_owner_only_file_child(
    _parent: &fs::File,
    _name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "owner-only file creation is unavailable on this host",
    ))
}

#[cfg(windows)]
pub(crate) fn create_new_regular_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    const FILE_CREATE: u32 = 0x0000_0002;
    const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_ATTRIBUTE_NORMAL, SYNCHRONIZE};

    open_relative_child(
        parent,
        name,
        GENERIC_READ | GENERIC_WRITE | DELETE | SYNCHRONIZE,
        FILE_ATTRIBUTE_NORMAL,
        FILE_CREATE,
        FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
        None,
    )
}

/// Removes the directory tree `name` beneath the open `parent` without
/// following a symbolic link anywhere in it: a link is removed, not entered.
pub(crate) fn remove_directory_tree_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<()> {
    cap_primitives::fs::remove_dir_all(parent, Path::new(name))
}

/// Whether a held ownership lock keeps its own directory from being renamed.
///
/// Unix locks the directory object, which a rename carries along. Windows
/// locks a child file opened without delete sharing, and the system refuses to
/// rename a directory beneath such a handle.
pub(crate) const fn ownership_locks_pin_their_directory() -> bool {
    cfg!(windows)
}

/// Returns the stable object on which a store can hold its lifetime ownership
/// lock without rediscovering ownership through a replaceable name.
///
/// Unix locks the retained physical directory object itself. Windows uses a
/// descriptor-relative child opened without delete sharing, so its directory
/// entry cannot be renamed, unlinked, or replaced while the handle is live.
#[cfg(unix)]
pub(crate) fn open_directory_ownership_lock(
    directory: &fs::File,
    _lock_name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    directory.try_clone()
}

#[cfg(windows)]
pub(crate) fn open_directory_ownership_lock(
    directory: &fs::File,
    lock_name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    const FILE_OPEN_IF: u32 = 0x0000_0003;
    const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_SHARE_READ, FILE_SHARE_WRITE, SYNCHRONIZE,
    };

    let security = OwnerOnlySecurityAttributes::current_user()?;
    let file = open_relative_child_with_share_access(
        directory,
        lock_name,
        GENERIC_READ | GENERIC_WRITE | SYNCHRONIZE,
        FILE_ATTRIBUTE_NORMAL,
        FILE_OPEN_IF,
        FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        Some(security.security_descriptor()),
    )?;
    let attributes = windows_file_information(&file)?.dwFileAttributes;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory ownership lock resolves to a reparse point",
        ));
    }
    if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "directory ownership lock is not a regular file",
        ));
    }
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn open_directory_ownership_lock(
    _directory: &fs::File,
    _lock_name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "stable directory ownership locking is unavailable on this host",
    ))
}

#[cfg(windows)]
pub(crate) fn create_new_directory_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    const FILE_CREATE: u32 = 0x0000_0002;
    const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, READ_CONTROL,
        SYNCHRONIZE,
    };

    let created = open_relative_child(
        parent,
        name,
        DELETE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
        FILE_ATTRIBUTE_DIRECTORY,
        FILE_CREATE,
        FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
        None,
    )?;
    if let Err(primary) = validate_directory_handle(&created) {
        return match discard_created_child(&created) {
            Ok(()) => Err(primary),
            Err(cleanup) => Err(io::Error::new(
                primary.kind(),
                format!(
                    "{primary}; failed to remove invalid directory created through the retained parent: {cleanup}"
                ),
            )),
        };
    }
    // A directory handle with listing or deletion access blocks the internal
    // cross-directory target open performed by FILE_RENAME_INFORMATION on
    // Windows. Keep the creation handle until the identity-safe reopen has
    // succeeded, then retain only the least-privilege destination handle.
    let expected_identity = match file_identity(&created) {
        Ok(identity) => identity,
        Err(primary) => {
            return match discard_created_child(&created) {
                Ok(()) => Err(primary),
                Err(cleanup) => Err(io::Error::new(
                    primary.kind(),
                    format!(
                        "{primary}; failed to remove unverified directory created through the retained parent: {cleanup}"
                    ),
                )),
            };
        }
    };
    let reopened = match open_directory_child_for_rename_destination(parent, name) {
        Ok(reopened) => reopened,
        Err(primary) => {
            return match discard_created_child(&created) {
                Ok(()) => Err(primary),
                Err(cleanup) => Err(io::Error::new(
                    primary.kind(),
                    format!(
                        "{primary}; failed to remove unreopenable directory created through the retained parent: {cleanup}"
                    ),
                )),
            };
        }
    };
    let actual_identity = match file_identity(&reopened) {
        Ok(identity) => identity,
        Err(primary) => {
            return match discard_created_child(&created) {
                Ok(()) => Err(primary),
                Err(cleanup) => Err(io::Error::new(
                    primary.kind(),
                    format!(
                        "{primary}; failed to remove unverified reopened directory created through the retained parent: {cleanup}"
                    ),
                )),
            };
        }
    };
    if actual_identity != expected_identity {
        let primary = io::Error::new(
            io::ErrorKind::InvalidData,
            "created directory identity changed before rename-compatible reopen",
        );
        return match discard_created_child(&created) {
            Ok(()) => Err(primary),
            Err(cleanup) => Err(io::Error::new(
                primary.kind(),
                format!("{primary}; failed to remove replaced created directory: {cleanup}"),
            )),
        };
    }
    drop(created);
    Ok(reopened)
}

#[cfg(windows)]
fn open_directory_child_for_rename_destination(
    parent: &fs::File,
    name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    const FILE_OPEN: u32 = 0x0000_0001;
    const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_READ_ATTRIBUTES, FILE_TRAVERSE, SYNCHRONIZE,
    };

    let directory = open_relative_child(
        parent,
        name,
        FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        0,
        FILE_OPEN,
        FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
        None,
    )?;
    validate_directory_handle(&directory)?;
    Ok(directory)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn create_new_regular_child(
    _parent: &fs::File,
    _name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "descriptor-relative regular-file creation is unavailable on this host",
    ))
}

#[cfg(not(any(unix, windows)))]
fn open_or_create_regular_child_read_write_nofollow(
    _parent: &fs::File,
    _name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "descriptor-relative lifecycle locking is unavailable on this host",
    ))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn create_new_directory_child(
    _parent: &fs::File,
    _name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "descriptor-relative directory creation is unavailable on this host",
    ))
}

#[cfg(windows)]
pub(crate) fn discard_created_child(file: &fs::File) -> io::Result<()> {
    delete_open_child(file)
}

#[cfg(windows)]
fn set_delete_disposition(file: &fs::File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;

    const FILE_DISPOSITION_INFORMATION: u32 = 13;
    let mut delete_file = 1u8;
    let mut status = NtIoStatusBlock {
        status: NtIoStatusStatus { status: 0 },
        information: 0,
    };
    // SAFETY: file is an owned handle opened with DELETE access by the child-creation helpers,
    // and delete_file/status remain writable for the duration of the native call. Once marked,
    // the only subsequent operation on the handle is Drop/close.
    let result = unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut status,
            (&mut delete_file as *mut u8).cast(),
            std::mem::size_of_val(&delete_file) as u32,
            FILE_DISPOSITION_INFORMATION,
        )
    };
    if result < 0 {
        Err(nt_status_error(result))
    } else {
        Ok(())
    }
}

#[cfg(windows)]
#[allow(
    dead_code,
    reason = "DirectoryAnchor callers are introduced by the following Windows full-dump task"
)]
pub(crate) fn create_owner_only_directory(path: &Path) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;

    let api_path = windows_api_path(path)?;
    let security = OwnerOnlySecurityAttributes::current_user()?;
    // SAFETY: path is NUL-terminated and security owns the descriptor for this call.
    if unsafe { CreateDirectoryW(api_path.as_ptr(), security.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    open_directory_nofollow(path)
}

#[cfg(windows)]
#[allow(
    dead_code,
    reason = "DirectoryAnchor callers are introduced by the following Windows full-dump task"
)]
pub(crate) fn create_owner_only_file(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::io::FromRawHandle;
    use std::ptr;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE,
    };

    let path = windows_api_path(path)?;
    let security = OwnerOnlySecurityAttributes::current_user()?;
    // SAFETY: path is NUL-terminated and security owns the descriptor for this call.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_DELETE,
            security.as_ptr(),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: CreateFileW returned an owned, valid file handle.
        Ok(unsafe { fs::File::from_raw_handle(handle) })
    }
}

#[cfg(windows)]
#[allow(
    dead_code,
    reason = "DirectoryAnchor callers are introduced by the following Windows full-dump task"
)]
pub(crate) fn verify_owner_only_acl(file: &fs::File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use std::ptr;
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;

    let mut dacl = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    // SAFETY: file owns a valid handle and all requested output pointers are writable.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let descriptor = LocalSecurityDescriptor(descriptor);
    verify_owner_only_security_descriptor(descriptor.0)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn verify_owner_only_acl(_file: &fs::File) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "owner-only ACL verification is unavailable on this host",
    ))
}

#[cfg(windows)]
fn verify_owner_only_security_descriptor(
    descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
) -> io::Result<()> {
    use std::mem::size_of;
    use std::ptr;
    use windows_sys::Win32::Security::{
        AclSizeInformation, EqualSid, GetAce, GetAclInformation, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL_SIZE_INFORMATION,
        SE_DACL_PROTECTED,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;

    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

    if descriptor.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "owner-only object has no security descriptor",
        ));
    }
    let token = ProcessToken::current_user()?;
    let mut dacl_present = 0;
    let mut dacl = ptr::null_mut();
    let mut dacl_defaulted = 0;
    // SAFETY: descriptor is non-null and all requested output pointers are writable.
    if unsafe {
        GetSecurityDescriptorDacl(
            descriptor,
            &mut dacl_present,
            &mut dacl,
            &mut dacl_defaulted,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if dacl_present == 0 || dacl.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "owner-only object has no DACL",
        ));
    }

    let mut control = 0;
    let mut revision = 0;
    // SAFETY: descriptor is valid for the duration of this call.
    if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if control & SE_DACL_PROTECTED == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "owner-only object DACL is not protected",
        ));
    }

    let mut information = ACL_SIZE_INFORMATION {
        AceCount: 0,
        AclBytesInUse: 0,
        AclBytesFree: 0,
    };
    // SAFETY: dacl is valid for the descriptor lifetime and information is writable storage.
    if unsafe {
        GetAclInformation(
            dacl,
            (&mut information as *mut ACL_SIZE_INFORMATION).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if information.AceCount != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "owner-only object DACL does not contain exactly one ACE",
        ));
    }

    let mut ace = ptr::null_mut();
    // SAFETY: dacl is valid and ACE index zero is within the exactly-one ACE DACL.
    if unsafe { GetAce(dacl, 0, &mut ace) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: GetAce returned a pointer to a valid ACE in dacl.
    let header = unsafe { &*ace.cast::<ACE_HEADER>() };
    if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "owner-only object DACL has an unexpected ACE",
        ));
    }
    if header.AceFlags != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "owner-only object DACL has unexpected ACE flags",
        ));
    }
    // SAFETY: the ACE type is ACCESS_ALLOWED_ACE_TYPE, so its payload has this layout.
    let allowed = unsafe { &*ace.cast::<ACCESS_ALLOWED_ACE>() };
    if allowed.Mask != FILE_ALL_ACCESS {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "owner-only object DACL does not grant full access",
        ));
    }
    let ace_sid: windows_sys::Win32::Security::PSID =
        (&raw const allowed.SidStart).cast_mut().cast();
    // SAFETY: both SIDs are valid: one belongs to the ACL and the other to the current token.
    if unsafe { EqualSid(ace_sid, token.user_sid()) } == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "owner-only object DACL grants access to a different SID",
        ));
    }
    Ok(())
}

pub(crate) fn install_file_no_clobber(source: &Path, target: &Path) -> io::Result<()> {
    fs::hard_link(source, target)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn rename_no_replace(source: &Path, target: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let source = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "source path contains NUL"))?;
    let target = CString::new(target.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "target path contains NUL"))?;
    #[cfg(target_os = "linux")]
    let no_replace_flag = libc::RENAME_NOREPLACE;
    #[cfg(target_os = "android")]
    let no_replace_flag = libc::RENAME_NOREPLACE as libc::c_uint;
    // SAFETY: both C strings are NUL-terminated and remain live for the syscall. The raw syscall
    // avoids a glibc-only symbol so this remains available on Linux musl; RENAME_NOREPLACE asks
    // the kernel to fail atomically when the destination already exists.
    let moved = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            no_replace_flag,
        )
    };
    if moved == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_vendor = "apple")]
pub(crate) fn rename_no_replace(source: &Path, target: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let source = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "source path contains NUL"))?;
    let target = CString::new(target.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "target path contains NUL"))?;
    // SAFETY: both C strings are NUL-terminated and remain live for the call. RENAME_EXCL makes
    // destination existence an atomic failure instead of replacing it.
    let moved = unsafe { libc::renamex_np(source.as_ptr(), target.as_ptr(), libc::RENAME_EXCL) };
    if moved == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
pub(crate) fn rename_no_replace(source: &Path, target: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};

    let source = windows_api_path(source)?;
    let target = windows_api_path(target)?;
    // SAFETY: both pointers reference NUL-terminated UTF-16 buffers for the call duration.
    // Omitting MOVEFILE_REPLACE_EXISTING makes destination existence an atomic failure.
    let moved = unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if moved == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    windows
)))]
pub(crate) fn rename_no_replace(_source: &Path, _target: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic no-replace rename is not available on this host",
    ))
}

#[cfg(windows)]
pub fn host_path_text(path: String) -> String {
    path.replace('\\', "/")
}

#[cfg(not(windows))]
pub fn host_path_text(path: String) -> String {
    path
}

/// Lossless public text for a validated relative path. Construction stays
/// inside the platform facade so consumers cannot select a native codec.
pub struct EncodedRelativePath {
    encoding: &'static str,
    text: String,
}

impl EncodedRelativePath {
    pub fn into_parts(self) -> (&'static str, String) {
        (self.encoding, self.text)
    }
}

/// The caller has already validated normal relative components. Preserve
/// native component contents; only component boundaries become public `/`.
pub fn encode_relative_source_path(relative: &Path) -> EncodedRelativePath {
    #[cfg(any(unix, windows))]
    use base64::{engine::general_purpose::STANDARD, Engine};

    let components = relative
        .components()
        .map(|component| match component {
            std::path::Component::Normal(name) => name,
            _ => unreachable!("retained source path was validated before binding"),
        })
        .collect::<Vec<_>>();
    if let Some(text) = components
        .iter()
        .map(|name| name.to_str())
        .collect::<Option<Vec<_>>>()
    {
        return EncodedRelativePath {
            encoding: "utf8",
            text: text.join("/"),
        };
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut bytes = Vec::new();
        for (index, component) in components.iter().enumerate() {
            if index > 0 {
                bytes.push(b'/');
            }
            bytes.extend_from_slice(component.as_bytes());
        }
        EncodedRelativePath {
            encoding: "base64-unix-bytes",
            text: STANDARD.encode(bytes),
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let mut bytes = Vec::new();
        for (index, component) in components.iter().enumerate() {
            if index > 0 {
                bytes.extend_from_slice(&u16::from(b'/').to_le_bytes());
            }
            for unit in component.encode_wide() {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
        }
        EncodedRelativePath {
            encoding: "base64-utf16le",
            text: STANDARD.encode(bytes),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        // The retained apply fingerprint rejects non-Unicode paths on hosts
        // without a stable native encoding before a transaction is bound.
        unreachable!("non-Unicode retained source path requires Unix or Windows")
    }
}

/// Returns a version-stable byte representation for persistent path identity.
/// Valid Unicode paths retain their UTF-8 contract on every supported host;
/// non-Unicode paths use an explicit, platform-tagged native encoding instead
/// of `OsStr::as_encoded_bytes`, whose representation may change between Rust
/// versions.
pub fn stable_path_identity_bytes(path: &Path) -> Result<Vec<u8>, String> {
    if let Some(path) = path.to_str() {
        return Ok(path.as_bytes().to_vec());
    }
    stable_non_utf8_path_identity_bytes(path)
}

#[cfg(unix)]
fn stable_non_utf8_path_identity_bytes(path: &Path) -> Result<Vec<u8>, String> {
    use std::os::unix::ffi::OsStrExt;

    let mut encoded = b"\xffunica-path-unix-v1\0".to_vec();
    encoded.extend_from_slice(path.as_os_str().as_bytes());
    Ok(encoded)
}

#[cfg(windows)]
fn stable_non_utf8_path_identity_bytes(path: &Path) -> Result<Vec<u8>, String> {
    use std::os::windows::ffi::OsStrExt;

    let mut encoded = b"\xffunica-path-utf16le-v1\0".to_vec();
    for unit in path.as_os_str().encode_wide() {
        encoded.extend_from_slice(&unit.to_le_bytes());
    }
    Ok(encoded)
}

#[cfg(not(any(unix, windows)))]
fn stable_non_utf8_path_identity_bytes(path: &Path) -> Result<Vec<u8>, String> {
    Err(format!(
        "stable non-Unicode path identity is unsupported on this platform: {}",
        path.display()
    ))
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn distinct_non_unicode_paths_for_test() -> Option<(PathBuf, PathBuf)> {
    use std::os::unix::ffi::OsStringExt;

    Some((
        PathBuf::from(std::ffi::OsString::from_vec(
            b"/workspace/source-\x80".to_vec(),
        )),
        PathBuf::from(std::ffi::OsString::from_vec(
            b"/workspace/source-\x81".to_vec(),
        )),
    ))
}

#[cfg(all(any(test, feature = "test-support"), windows))]
pub fn distinct_non_unicode_paths_for_test() -> Option<(PathBuf, PathBuf)> {
    use std::os::windows::ffi::OsStringExt;

    let prefix = "/workspace/source-".encode_utf16().collect::<Vec<_>>();
    let mut first = prefix.clone();
    first.push(0xd800);
    let mut second = prefix;
    second.push(0xd801);
    Some((
        PathBuf::from(std::ffi::OsString::from_wide(&first)),
        PathBuf::from(std::ffi::OsString::from_wide(&second)),
    ))
}

#[cfg(all(any(test, feature = "test-support"), not(any(unix, windows))))]
pub fn distinct_non_unicode_paths_for_test() -> Option<(PathBuf, PathBuf)> {
    None
}

#[cfg(windows)]
pub fn host_filesystem_case_sensitive(path: &Path) -> io::Result<bool> {
    let directory = open_absolute_directory_path_nofollow(path)?;
    filesystem_case_sensitive_for_directory(&directory)
}

#[cfg(windows)]
fn filesystem_case_sensitive_for_directory(directory: &fs::File) -> io::Result<bool> {
    relative_child_object_attributes(directory).map(|attributes| attributes == 0)
}

#[cfg(target_vendor = "apple")]
pub fn host_filesystem_case_sensitive(path: &Path) -> io::Result<bool> {
    let directory = open_absolute_directory_path_nofollow(path)?;
    filesystem_case_sensitive_for_directory(&directory)
}

#[cfg(target_vendor = "apple")]
fn filesystem_case_sensitive_for_directory(directory: &fs::File) -> io::Result<bool> {
    use std::os::fd::AsRawFd;

    // SAFETY: directory owns a valid descriptor and fpathconf only queries it.
    let result = unsafe { libc::fpathconf(directory.as_raw_fd(), libc::_PC_CASE_SENSITIVE) };
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result != 0)
    }
}

#[cfg(target_os = "linux")]
pub fn host_filesystem_case_sensitive(path: &Path) -> io::Result<bool> {
    let directory = open_absolute_directory_path_nofollow(path)?;
    filesystem_case_sensitive_for_directory(&directory)
}

#[cfg(target_os = "linux")]
fn filesystem_case_sensitive_for_directory(directory: &fs::File) -> io::Result<bool> {
    use std::mem::MaybeUninit;
    use std::os::fd::AsRawFd;

    let mut filesystem = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: directory owns a valid descriptor and fstatfs initializes the
    // pointed structure on success.
    if unsafe { libc::fstatfs(directory.as_raw_fd(), filesystem.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatfs succeeded above.
    let filesystem_type = unsafe { filesystem.assume_init() }.f_type as u32 as u64;
    let directory_flags = if matches!(
        filesystem_type,
        LINUX_EXT4_SUPER_MAGIC | LINUX_F2FS_SUPER_MAGIC
    ) {
        let mut flags: libc::c_long = 0;
        // SAFETY: the descriptor is an open directory and flags points to
        // writable storage of the type required by FS_IOC_GETFLAGS.
        if unsafe { libc::ioctl(directory.as_raw_fd(), libc::FS_IOC_GETFLAGS, &mut flags) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Some(flags as u32)
    } else {
        None
    };
    linux_filesystem_case_sensitive_from_metadata(filesystem_type, directory_flags)
}

#[cfg(any(target_os = "linux", test))]
const LINUX_EXT4_SUPER_MAGIC: u64 = 0x0000_ef53;
#[cfg(any(target_os = "linux", test))]
const LINUX_F2FS_SUPER_MAGIC: u64 = 0xf2f5_2010;
#[cfg(any(target_os = "linux", test))]
const LINUX_BTRFS_SUPER_MAGIC: u64 = 0x9123_683e;
#[cfg(any(target_os = "linux", test))]
const LINUX_TMPFS_MAGIC: u64 = 0x0102_1994;
#[cfg(any(target_os = "linux", test))]
const LINUX_RAMFS_MAGIC: u64 = 0x8584_58f6;
#[cfg(any(target_os = "linux", test))]
const LINUX_FS_CASEFOLD_FL: u32 = 0x4000_0000;

#[cfg(any(target_os = "linux", test))]
fn linux_filesystem_case_sensitive_from_metadata(
    filesystem_type: u64,
    directory_flags: Option<u32>,
) -> io::Result<bool> {
    match filesystem_type {
        LINUX_EXT4_SUPER_MAGIC | LINUX_F2FS_SUPER_MAGIC => {
            let flags = directory_flags.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Linux filesystem did not expose directory casefold flags",
                )
            })?;
            if flags & LINUX_FS_CASEFOLD_FL != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "kernel Unicode casefold semantics cannot be proven by a userspace key",
                ));
            }
            Ok(true)
        }
        LINUX_BTRFS_SUPER_MAGIC | LINUX_TMPFS_MAGIC | LINUX_RAMFS_MAGIC => Ok(true),
        _ => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "case-sensitivity cannot be proven for Linux filesystem type {filesystem_type:#x}"
            ),
        )),
    }
}

#[cfg(all(not(windows), not(target_vendor = "apple"), not(target_os = "linux")))]
pub fn host_filesystem_case_sensitive(_path: &Path) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "filesystem case-sensitivity cannot be proven on this host",
    ))
}

#[cfg(all(not(windows), not(target_vendor = "apple"), not(target_os = "linux")))]
fn filesystem_case_sensitive_for_directory(_directory: &fs::File) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "filesystem case-sensitivity cannot be proven on this host",
    ))
}

#[cfg(windows)]
pub fn host_path_components_equal(
    left: &std::ffi::OsStr,
    right: &std::ffi::OsStr,
    case_sensitive: bool,
) -> io::Result<bool> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Globalization::{CompareStringOrdinal, CSTR_EQUAL};

    if case_sensitive {
        return Ok(left == right);
    }
    let left = left.encode_wide().collect::<Vec<_>>();
    let right = right.encode_wide().collect::<Vec<_>>();
    let left_len = i32::try_from(left.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "left path component is too long",
        )
    })?;
    let right_len = i32::try_from(right.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "right path component is too long",
        )
    })?;
    // SAFETY: both vectors remain live for the call and their explicit lengths
    // bound every read. CompareStringOrdinal is the identity relation used by
    // case-insensitive Windows path lookup; a userspace Unicode transform is
    // not equivalent because it may expand one component into several chars.
    let comparison =
        unsafe { CompareStringOrdinal(left.as_ptr(), left_len, right.as_ptr(), right_len, 1) };
    if comparison == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(comparison == CSTR_EQUAL)
    }
}

pub fn host_directory_child_names_equal(
    parent_path: &Path,
    left: &std::ffi::OsStr,
    right: &std::ffi::OsStr,
    case_sensitive: bool,
) -> io::Result<bool> {
    if left == right {
        return Ok(true);
    }
    if left.as_encoded_bytes().is_ascii() && right.as_encoded_bytes().is_ascii() {
        return if case_sensitive {
            Ok(false)
        } else {
            Ok(left
                .as_encoded_bytes()
                .eq_ignore_ascii_case(right.as_encoded_bytes()))
        };
    }
    if case_sensitive && !cfg!(target_vendor = "apple") {
        return Ok(false);
    }
    let parent = match open_absolute_directory_path_nofollow(parent_path) {
        Ok(parent) => parent,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            #[cfg(target_vendor = "apple")]
            {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Apple path identity needs an existing parent directory",
                ));
            }
            #[cfg(not(target_vendor = "apple"))]
            {
                return host_path_components_equal(left, right, case_sensitive);
            }
        }
        Err(error) => return Err(error),
    };
    let left_child = open_directory_child_nofollow(&parent, left);
    let right_child = open_directory_child_nofollow(&parent, right);
    match (left_child, right_child) {
        (Ok(left_child), Ok(right_child)) => {
            Ok(file_identity(&left_child)? == file_identity(&right_child)?)
        }
        (Err(left_error), Err(right_error))
            if left_error.kind() == io::ErrorKind::NotFound
                && right_error.kind() == io::ErrorKind::NotFound =>
        {
            #[cfg(target_vendor = "apple")]
            {
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Apple path identity needs an existing child directory",
                ))
            }
            #[cfg(not(target_vendor = "apple"))]
            {
                host_path_components_equal(left, right, case_sensitive)
            }
        }
        (Err(error), _) | (_, Err(error)) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}

pub fn host_directory_child_identity(
    parent_path: &Path,
    child: &std::ffi::OsStr,
) -> io::Result<Option<FileIdentity>> {
    let parent = match open_absolute_directory_path_nofollow(parent_path) {
        Ok(parent) => parent,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    match open_directory_child_nofollow(&parent, child) {
        Ok(child) => file_identity(&child).map(Some),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

#[cfg(not(windows))]
pub fn host_path_components_equal(
    left: &std::ffi::OsStr,
    right: &std::ffi::OsStr,
    case_sensitive: bool,
) -> io::Result<bool> {
    #[cfg(target_vendor = "apple")]
    let _ = case_sensitive;
    if left == right {
        return Ok(true);
    }
    #[cfg(target_vendor = "apple")]
    return Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Apple path identity needs an existing directory object",
    ));
    #[cfg(not(target_vendor = "apple"))]
    {
        if case_sensitive {
            return Ok(false);
        }
        let left = left.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "left path component is not valid UTF-8",
            )
        })?;
        let right = right.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "right path component is not valid UTF-8",
            )
        })?;
        // Linux casefold directories never reach this branch: their kernel Unicode
        // table is rejected as unprovable by host_filesystem_case_sensitive. This
        // simple, non-expanding fold models only injected case-insensitive policy
        // in tests without conflating `ß` and `ss`.
        let simple_upper = |text: &str| {
            text.chars()
                .flat_map(|character| {
                    let uppercase = character.to_uppercase().collect::<Vec<_>>();
                    if uppercase.len() == 1 {
                        uppercase
                    } else {
                        vec![character]
                    }
                })
                .collect::<String>()
        };
        Ok(simple_upper(left) == simple_upper(right))
    }
}

#[cfg(unix)]
pub fn is_link_loop_error(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ELOOP)
}

#[cfg(not(unix))]
pub fn is_link_loop_error(_error: &io::Error) -> bool {
    false
}

#[cfg(windows)]
pub fn strip_windows_extended_length_prefix(path: &Path) -> std::path::PathBuf {
    use std::path::PathBuf;

    let path = path.as_os_str().to_string_lossy();
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    if let Some(regular) = path.strip_prefix(r"\\?\") {
        let bytes = regular.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/')
        {
            return PathBuf::from(regular);
        }
    }
    PathBuf::from(path.as_ref())
}

#[cfg(not(windows))]
pub fn strip_windows_extended_length_prefix(path: &Path) -> std::path::PathBuf {
    path.to_path_buf()
}

#[cfg(windows)]
pub fn is_foreign_absolute_path(_path: &str) -> bool {
    false
}

#[cfg(not(windows))]
pub fn is_foreign_absolute_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/')
        || path.starts_with("//")
}

#[cfg(windows)]
fn host_path_components_match(
    left: std::path::Component<'_>,
    right: std::path::Component<'_>,
) -> bool {
    left.as_os_str().to_string_lossy().to_lowercase()
        == right.as_os_str().to_string_lossy().to_lowercase()
}

#[cfg(not(windows))]
fn host_path_components_match(
    left: std::path::Component<'_>,
    right: std::path::Component<'_>,
) -> bool {
    left == right
}

/// The part of `path` below `root` under the host's own path rules: on Windows
/// the `\\?\` spelling of either side and the letter case of a component do not
/// change which file is named. `None` when `path` is not at or below `root`, or
/// when the remainder climbs with `..`. An empty result means the same path.
/// Both sides must be host paths: a logical address has rules of its own.
pub fn host_path_relative_to(path: &Path, root: &Path) -> Option<PathBuf> {
    let path = strip_windows_extended_length_prefix(path);
    let root = strip_windows_extended_length_prefix(root);
    let mut below = path.components();
    for expected in root.components() {
        if !host_path_components_match(below.next()?, expected) {
            return None;
        }
    }
    let relative = below.as_path();
    (!relative
        .components()
        .any(|component| component == std::path::Component::ParentDir))
    .then(|| relative.to_path_buf())
}

/// Whether two host paths name the same file under the rules of
/// [`host_path_relative_to`].
pub fn same_host_path(left: &Path, right: &Path) -> bool {
    host_path_relative_to(left, right).is_some_and(|relative| relative.as_os_str().is_empty())
}

pub fn path_starts_with_host_root(path: &Path, root: &Path) -> bool {
    let path = strip_windows_extended_length_prefix(path);
    let root = strip_windows_extended_length_prefix(root);
    let mut below = path.components();
    root.components().all(|expected| {
        below
            .next()
            .is_some_and(|component| host_path_components_match(component, expected))
    })
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn create_file_symlink_for_test(
    source: impl AsRef<Path>,
    target: impl AsRef<Path>,
) -> Option<io::Result<()>> {
    use std::os::unix::fs::symlink;

    Some(symlink(source, target))
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn create_dir_symlink_for_test(
    source: impl AsRef<Path>,
    target: impl AsRef<Path>,
) -> Option<io::Result<()>> {
    use std::os::unix::fs::symlink;

    Some(symlink(source, target))
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn remove_dir_symlink_for_test(path: impl AsRef<Path>) -> io::Result<()> {
    fs::remove_file(path)
}

#[cfg(all(any(test, feature = "test-support"), windows))]
pub fn create_file_symlink_for_test(
    source: impl AsRef<Path>,
    target: impl AsRef<Path>,
) -> Option<io::Result<()>> {
    use std::os::windows::fs::symlink_file;

    Some(symlink_file(source, target))
}

#[cfg(all(any(test, feature = "test-support"), windows))]
pub fn create_dir_symlink_for_test(
    source: impl AsRef<Path>,
    target: impl AsRef<Path>,
) -> Option<io::Result<()>> {
    use std::os::windows::fs::symlink_dir;

    Some(symlink_dir(source, target))
}

#[cfg(all(any(test, feature = "test-support"), windows))]
pub fn remove_dir_symlink_for_test(path: impl AsRef<Path>) -> io::Result<()> {
    fs::remove_dir(path)
}

#[cfg(all(any(test, feature = "test-support"), not(any(unix, windows))))]
pub fn create_file_symlink_for_test(
    _source: impl AsRef<Path>,
    _target: impl AsRef<Path>,
) -> Option<io::Result<()>> {
    None
}

#[cfg(all(any(test, feature = "test-support"), not(any(unix, windows))))]
pub fn create_dir_symlink_for_test(
    _source: impl AsRef<Path>,
    _target: impl AsRef<Path>,
) -> Option<io::Result<()>> {
    None
}

#[cfg(all(any(test, feature = "test-support"), not(any(unix, windows))))]
pub fn remove_dir_symlink_for_test(_path: impl AsRef<Path>) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "test directory links are unavailable on this host",
    ))
}

pub fn metadata_is_link_or_reparse_point(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    metadata_is_reparse_point(metadata)
}

#[cfg(windows)]
fn metadata_is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn metadata_is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

#[cfg(not(windows))]
pub fn replace_file_atomically(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

#[cfg(windows)]
pub fn replace_file_atomically(source: &Path, target: &Path) -> io::Result<()> {
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(existing: *const u16, replacement: *const u16, flags: u32) -> i32;
    }

    let source = windows_api_path(source)?;
    let target = windows_api_path(target)?;
    // SAFETY: both pointers reference NUL-terminated UTF-16 buffers for the call duration.
    let moved = unsafe {
        MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(unix)]
pub fn sync_parent_directory(parent: &Path) -> io::Result<()> {
    File::open(parent).and_then(|directory| directory.sync_all())
}

#[cfg(not(unix))]
pub fn sync_parent_directory(_parent: &Path) -> io::Result<()> {
    Ok(())
}

/// Flushes mutations made through a retained directory handle where the host
/// supports durable directory synchronization.
#[cfg(unix)]
pub(crate) fn sync_directory(directory: &fs::File) -> io::Result<()> {
    directory.sync_all()
}

#[cfg(not(unix))]
pub(crate) fn sync_directory(_directory: &fs::File) -> io::Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn prepare_file_for_removal(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(windows)]
#[allow(
    clippy::permissions_set_readonly_false,
    reason = "on Windows this only clears the FILE_ATTRIBUTE_READONLY flag"
)]
pub(crate) fn prepare_file_for_removal(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut permissions = metadata.permissions();
    if permissions.readonly() {
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

/// Best-effort cleanup for a just-created regular child whose stable identity
/// could not be captured. The caller still retains both creation anchors.
#[cfg(unix)]
pub(crate) fn discard_created_regular_child(
    _parent: &fs::File,
    _name: &std::ffi::OsStr,
    _file: &fs::File,
) -> io::Result<()> {
    Err(io::Error::other(
        "created regular-file identity is unavailable; artifact left untouched",
    ))
}

#[cfg(any(unix, windows))]
pub(crate) fn retain_regular_child_for_cleanup(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
) -> io::Result<fs::File> {
    let (retained, kind) = open_any_child_nofollow(parent, name)?;
    if kind != OpenedChildKind::RegularFile || file_identity(&retained)? != expected_identity {
        return Err(io::Error::other(
            "cleanup retention target identity changed; replacement left untouched",
        ));
    }
    Ok(retained)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn retain_regular_child_for_cleanup(
    _parent: &fs::File,
    _name: &std::ffi::OsStr,
    _expected_identity: FileIdentity,
) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "identity-only cleanup retention is unavailable on this host",
    ))
}

/// Moves an identity-bound regular child between retained parent directories
/// without replacing an existing destination.
///
/// The child name is rechecked immediately before the descriptor-relative
/// rename used under the publication lock, so replacing either lexical parent
/// route cannot redirect the move. Windows additionally moves through the
/// verified child handle.
#[cfg(unix)]
pub(crate) fn rename_identity_bound_regular_child_no_replace(
    source_parent: &fs::File,
    source_name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
    destination_parent: &fs::File,
    destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    if file_identity(retained)? != expected_identity {
        return Err(io::Error::other(
            "retained regular child identity changed; replacement left untouched",
        ));
    }
    let named = open_regular_child_nofollow(source_parent, source_name)?;
    if file_identity(&named)? != expected_identity {
        return Err(io::Error::other(
            "regular child identity changed; replacement left untouched",
        ));
    }
    #[cfg(any(test, feature = "test-support"))]
    run_before_identity_bound_no_replace_rename_hook();
    rename_regular_child_at_no_replace(
        source_parent,
        source_name,
        destination_parent,
        destination_name,
    )
}

/// Moves one exact retained directory child without replacing an occupied
/// destination. Unix binds the source name to the retained inode before its
/// descriptor-relative rename; Windows performs the move through a verified
/// delete-capable directory handle.
#[cfg(unix)]
pub(crate) fn rename_identity_bound_directory_child_no_replace(
    source_parent: &fs::File,
    source_name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
    destination_parent: &fs::File,
    destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    if file_identity(retained)? != expected_identity {
        return Err(io::Error::other(
            "retained directory child identity changed; destination left untouched",
        ));
    }
    let named = open_directory_child_nofollow(source_parent, source_name)?;
    if file_identity(&named)? != expected_identity {
        return Err(io::Error::other(
            "directory child identity changed; destination left untouched",
        ));
    }
    #[cfg(any(test, feature = "test-support"))]
    run_before_identity_bound_no_replace_rename_hook();
    rename_regular_child_at_no_replace(
        source_parent,
        source_name,
        destination_parent,
        destination_name,
    )
}

#[cfg(unix)]
fn rename_identity_bound_directory_child_no_replace_after_cleanup_hook(
    source_parent: &fs::File,
    source_name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
    destination_parent: &fs::File,
    destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    if file_identity(retained)? != expected_identity {
        return Err(io::Error::other(
            "retained directory child identity changed; destination left untouched",
        ));
    }
    let named = open_directory_child_nofollow(source_parent, source_name)?;
    if file_identity(&named)? != expected_identity {
        return Err(io::Error::other(
            "directory child identity changed; destination left untouched",
        ));
    }
    #[cfg(test)]
    run_before_identity_bound_directory_cleanup_mutation_hook();
    rename_regular_child_at_no_replace(
        source_parent,
        source_name,
        destination_parent,
        destination_name,
    )
}

#[cfg(windows)]
pub(crate) fn rename_identity_bound_directory_child_no_replace(
    source_parent: &fs::File,
    source_name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
    destination_parent: &fs::File,
    destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    let named = open_directory_child_for_rename(source_parent, source_name)?;
    if file_identity(&named)? != expected_identity || file_identity(retained)? != expected_identity
    {
        return Err(io::Error::other(
            "directory child identity changed; destination left untouched",
        ));
    }
    #[cfg(any(test, feature = "test-support"))]
    run_before_identity_bound_no_replace_rename_hook();
    let named = open_directory_child_for_rename(source_parent, source_name)?;
    if file_identity(&named)? != expected_identity {
        return Err(io::Error::other(
            "directory child identity changed at publication boundary; destination left untouched",
        ));
    }
    rename_directory_handle_child_no_replace(&named, destination_parent, destination_name)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn rename_identity_bound_directory_child_no_replace(
    _source_parent: &fs::File,
    _source_name: &std::ffi::OsStr,
    _expected_identity: FileIdentity,
    _retained: &fs::File,
    _destination_parent: &fs::File,
    _destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "identity-bound directory rename is unavailable on this host",
    ))
}

/// Cleanup has its own deterministic mutation-boundary hook. Keeping the
/// generic no-replace hook out of this second path lets recovery tests target
/// the later restore move while the same production checks remain in force.
#[cfg(unix)]
fn rename_identity_bound_regular_child_no_replace_after_cleanup_hook(
    source_parent: &fs::File,
    source_name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
    destination_parent: &fs::File,
    destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    if file_identity(retained)? != expected_identity {
        return Err(io::Error::other(
            "retained regular child identity changed; replacement left untouched",
        ));
    }
    let named = open_regular_child_nofollow(source_parent, source_name)?;
    if file_identity(&named)? != expected_identity {
        return Err(io::Error::other(
            "regular child identity changed; replacement left untouched",
        ));
    }
    #[cfg(any(test, feature = "test-support"))]
    run_before_identity_bound_cleanup_mutation_hook();
    rename_regular_child_at_no_replace(
        source_parent,
        source_name,
        destination_parent,
        destination_name,
    )
}

/// Atomically replaces a child in one retained directory with an
/// identity-bound staged regular file from that same directory.
///
/// Both source lookup and destination resolution stay relative to the retained
/// parent handle, so replacing the lexical route to the directory cannot
/// redirect publication.
#[cfg(unix)]
pub(crate) fn replace_identity_bound_regular_child(
    parent: &fs::File,
    source_name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
    destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    if file_identity(retained)? != expected_identity {
        return Err(io::Error::other(
            "retained regular child identity changed; replacement left untouched",
        ));
    }
    let named = open_regular_child_nofollow(parent, source_name)?;
    if file_identity(&named)? != expected_identity {
        return Err(io::Error::other(
            "regular child identity changed; replacement left untouched",
        ));
    }
    let source_name = unix_child_name(source_name)?;
    let destination_name = unix_child_name(destination_name)?;
    // SAFETY: the retained directory descriptor and both validated,
    // NUL-terminated child names remain live for the atomic same-directory call.
    let status = unsafe {
        libc::renameat(
            parent.as_raw_fd(),
            source_name.as_ptr(),
            parent.as_raw_fd(),
            destination_name.as_ptr(),
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
pub(crate) fn replace_identity_bound_regular_child(
    parent: &fs::File,
    source_name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
    destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    let named = open_any_child_for_delete(parent, source_name)?;
    if opened_child_kind(&named)? != OpenedChildKind::RegularFile
        || file_identity(&named)? != expected_identity
    {
        return Err(io::Error::other(
            "regular child identity changed; replacement left untouched",
        ));
    }
    if opened_child_kind(retained)? != OpenedChildKind::RegularFile
        || file_identity(retained)? != expected_identity
    {
        return Err(io::Error::other(
            "retained regular child identity changed; replacement left untouched",
        ));
    }
    rename_open_child(&named, parent, destination_name, true)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn replace_identity_bound_regular_child(
    _parent: &fs::File,
    _source_name: &std::ffi::OsStr,
    _expected_identity: FileIdentity,
    _retained: &fs::File,
    _destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "identity-bound regular-file replacement is unavailable on this host",
    ))
}

#[cfg(windows)]
pub(crate) fn rename_identity_bound_regular_child_no_replace(
    source_parent: &fs::File,
    source_name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
    destination_parent: &fs::File,
    destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    let named = open_any_child_for_delete(source_parent, source_name)?;
    if opened_child_kind(&named)? != OpenedChildKind::RegularFile
        || file_identity(&named)? != expected_identity
    {
        return Err(io::Error::other(
            "regular child identity changed; replacement left untouched",
        ));
    }
    if opened_child_kind(retained)? != OpenedChildKind::RegularFile
        || file_identity(retained)? != expected_identity
    {
        return Err(io::Error::other(
            "retained regular child identity changed; replacement left untouched",
        ));
    }
    #[cfg(any(test, feature = "test-support"))]
    run_before_identity_bound_no_replace_rename_hook();
    let named = open_any_child_for_delete(source_parent, source_name)?;
    if opened_child_kind(&named)? != OpenedChildKind::RegularFile
        || file_identity(&named)? != expected_identity
    {
        return Err(io::Error::other(
            "regular child identity changed at publication boundary; replacement left untouched",
        ));
    }
    rename_open_child_no_replace(&named, destination_parent, destination_name)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn rename_identity_bound_regular_child_no_replace(
    _source_parent: &fs::File,
    _source_name: &std::ffi::OsStr,
    _expected_identity: FileIdentity,
    _retained: &fs::File,
    _destination_parent: &fs::File,
    _destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "identity-bound regular-file rename is unavailable on this host",
    ))
}

#[cfg(unix)]
fn rename_regular_child_at_no_replace(
    source_parent: &fs::File,
    source_name: &std::ffi::OsStr,
    destination_parent: &fs::File,
    destination_name: &std::ffi::OsStr,
) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    let source_name = unix_child_name(source_name)?;
    let destination_name = unix_child_name(destination_name)?;
    #[cfg(target_os = "linux")]
    let no_replace_flag = libc::RENAME_NOREPLACE;
    #[cfg(target_os = "android")]
    let no_replace_flag = libc::RENAME_NOREPLACE as libc::c_uint;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    // SAFETY: both retained directory descriptors and both NUL-terminated child names remain
    // live for the syscall. RENAME_NOREPLACE atomically protects destination absence.
    let status = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            source_parent.as_raw_fd(),
            source_name.as_ptr(),
            destination_parent.as_raw_fd(),
            destination_name.as_ptr(),
            no_replace_flag,
        )
    };
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    // SAFETY: both retained directory descriptors and both NUL-terminated child names remain
    // live for the syscall. RENAME_EXCL atomically protects destination absence.
    let status = unsafe {
        libc::renameatx_np(
            source_parent.as_raw_fd(),
            source_name.as_ptr(),
            destination_parent.as_raw_fd(),
            destination_name.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    )))]
    let status = {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "descriptor-relative no-replace rename is unavailable on this host",
        ));
    };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
pub(crate) fn discard_created_regular_child(
    _parent: &fs::File,
    _name: &std::ffi::OsStr,
    file: &fs::File,
) -> io::Result<()> {
    discard_created_child(file)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn discard_created_regular_child(
    _parent: &fs::File,
    _name: &std::ffi::OsStr,
    _file: &fs::File,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "created regular-file cleanup is unavailable on this host",
    ))
}

/// Removes the regular child only while its retained parent handle and file
/// identity still name the object captured by the caller.
///
/// The parent handle is the mutation anchor, so replacing the lexical parent
/// route cannot redirect cleanup into another directory. Unix first moves the
/// public name without replacement to a fresh private quarantine and observes
/// the identity that was actually moved. A raced successor is restored and is
/// never passed to unlink; only an observed expected quarantine is unlinked.
/// Windows deletes through the verified child handle.
#[cfg(unix)]
pub(crate) fn remove_identity_bound_regular_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
) -> io::Result<()> {
    let quarantine_name =
        std::ffi::OsString::from(format!(".unica-cleanup-{}", uuid::Uuid::new_v4()));
    remove_regular_child_via_quarantine(parent, name, expected_identity, retained, &quarantine_name)
}

#[cfg(unix)]
fn remove_regular_child_via_quarantine(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
    quarantine_name: &std::ffi::OsStr,
) -> io::Result<()> {
    let _quarantined = move_regular_child_to_quarantine(
        parent,
        name,
        expected_identity,
        retained,
        quarantine_name,
    )?;
    unlink_child_at(parent, quarantine_name, 0).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("verified cleanup quarantine could not be deleted and was preserved: {error}"),
        )
    })
}

#[cfg(unix)]
fn move_regular_child_to_quarantine(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
    quarantine_name: &std::ffi::OsStr,
) -> io::Result<fs::File> {
    rename_identity_bound_regular_child_no_replace_after_cleanup_hook(
        parent,
        name,
        expected_identity,
        retained,
        parent,
        quarantine_name,
    )?;

    let quarantined = open_regular_child_nofollow(parent, quarantine_name).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("cleanup quarantine could not be observed and was preserved: {error}"),
        )
    })?;
    let quarantined_identity = file_identity(&quarantined).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("cleanup quarantine identity could not be read and was preserved: {error}"),
        )
    })?;
    if quarantined_identity != expected_identity {
        let restoration = restore_regular_child_from_cleanup_quarantine(
            parent,
            quarantine_name,
            quarantined_identity,
            &quarantined,
            name,
        );
        return Err(match restoration {
            Ok(()) => io::Error::other(
                "regular child identity changed at cleanup quarantine boundary; replacement restored and retained child left untouched",
            ),
            Err(restoration) => io::Error::other(format!(
                "regular child identity changed at cleanup quarantine boundary; replacement preserved in quarantine because restoration failed: {restoration}"
            )),
        });
    }

    Ok(quarantined)
}

#[cfg(unix)]
fn restore_regular_child_from_cleanup_quarantine(
    parent: &fs::File,
    quarantine_name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
    public_name: &std::ffi::OsStr,
) -> io::Result<()> {
    rename_identity_bound_regular_child_no_replace(
        parent,
        quarantine_name,
        expected_identity,
        retained,
        parent,
        public_name,
    )?;
    let restored = open_regular_child_nofollow(parent, public_name)?;
    if file_identity(&restored)? != expected_identity {
        return Err(io::Error::other(
            "regular child identity changed again while restoring cleanup quarantine; observed child left untouched",
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn remove_identity_bound_regular_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
) -> io::Result<()> {
    remove_identity_bound_regular_child_with(parent, name, expected_identity, retained)
}

#[cfg(windows)]
#[allow(
    clippy::permissions_set_readonly_false,
    reason = "the verified child handle changes only FILE_ATTRIBUTE_READONLY before deletion"
)]
fn remove_identity_bound_regular_child_with(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
) -> io::Result<()> {
    let named = open_child_for_delete_and_attribute_write(parent, name)?;
    if opened_child_kind(&named)? != OpenedChildKind::RegularFile
        || file_identity(&named)? != expected_identity
    {
        return Err(io::Error::other(
            "regular child identity changed; replacement left untouched",
        ));
    }
    if opened_child_kind(retained)? != OpenedChildKind::RegularFile {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "identity-bound cleanup target is not a regular file",
        ));
    }
    if file_identity(retained)? != expected_identity {
        return Err(io::Error::other(
            "regular child identity changed; replacement left untouched",
        ));
    }
    #[cfg(any(test, feature = "test-support"))]
    run_before_identity_bound_cleanup_mutation_hook();
    let mut permissions = named.metadata()?.permissions();
    if permissions.readonly() {
        permissions.set_readonly(false);
        named.set_permissions(permissions)?;
    }
    delete_open_child(&named)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn remove_identity_bound_regular_child(
    _parent: &fs::File,
    _name: &std::ffi::OsStr,
    _expected_identity: FileIdentity,
    _retained: &fs::File,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "identity-bound regular-file cleanup is unavailable on this host",
    ))
}

/// Removes an empty directory child through its retained parent handle after
/// proving the exact directory identity.
#[cfg(unix)]
pub(crate) fn remove_identity_bound_empty_directory_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
) -> io::Result<()> {
    if file_identity(retained)? != expected_identity {
        return Err(io::Error::other(
            "retained directory child identity changed; replacement left untouched",
        ));
    }
    let child = open_directory_child_nofollow(parent, name)?;
    if file_identity(&child)? != expected_identity {
        return Err(io::Error::other(
            "directory child identity changed; replacement left untouched",
        ));
    }
    unlink_child_at(parent, name, libc::AT_REMOVEDIR)
}

#[cfg(windows)]
pub(crate) fn remove_identity_bound_empty_directory_child(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
) -> io::Result<()> {
    remove_identity_bound_empty_directory_child_with(parent, name, expected_identity, retained)
}

#[cfg(windows)]
fn remove_identity_bound_empty_directory_child_with(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    expected_identity: FileIdentity,
    retained: &fs::File,
) -> io::Result<()> {
    // Windows binds deletion to this handle; inject the competing name before
    // that final binding, after the caller's retained image validation.
    #[cfg(test)]
    run_before_identity_bound_directory_cleanup_mutation_hook();
    let named = open_any_child_for_delete(parent, name)?;
    if opened_child_kind(&named)? != OpenedChildKind::Directory
        || file_identity(&named)? != expected_identity
    {
        return Err(io::Error::other(
            "directory child identity changed; replacement left untouched",
        ));
    }
    if opened_child_kind(retained)? != OpenedChildKind::Directory {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "identity-bound cleanup target is not a directory",
        ));
    }
    if file_identity(retained)? != expected_identity {
        return Err(io::Error::other(
            "directory child identity changed; replacement left untouched",
        ));
    }
    delete_open_child(&named)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn remove_identity_bound_empty_directory_child(
    _parent: &fs::File,
    _name: &std::ffi::OsStr,
    _expected_identity: FileIdentity,
    _retained: &fs::File,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "identity-bound directory cleanup is unavailable on this host",
    ))
}

#[cfg(unix)]
fn unlink_child_at(
    parent: &fs::File,
    name: &std::ffi::OsStr,
    flags: libc::c_int,
) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    let name = unix_child_name(name)?;
    // SAFETY: parent remains open and name is a live NUL-terminated string.
    let status = unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub fn path_lock_identity(path: &Path) -> String {
    path_lock_identity_text(&path.to_string_lossy())
}

#[cfg(windows)]
pub fn provider_state_path_identity(path: &Path) -> Vec<u8> {
    path_lock_identity(path).into_bytes()
}

#[cfg(unix)]
pub fn provider_state_path_identity(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;

    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(any(unix, windows)))]
pub fn provider_state_path_identity(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

#[cfg(any(windows, target_os = "macos"))]
fn path_lock_identity_text(path: &str) -> String {
    path.to_lowercase()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn path_lock_identity_text(path: &str) -> String {
    path.to_string()
}

/// Preserve ordinary byte snapshots except for a Windows marker whose exact
/// live owner's file identity and length zero prove its complete bytes.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn read_snapshot_file_with_empty_owner(
    path: &Path,
    owner_identity: FileIdentity,
) -> Vec<u8> {
    #[cfg(windows)]
    {
        let named_metadata = std::fs::symlink_metadata(path).unwrap();
        assert!(named_metadata.is_file() && !metadata_is_link_or_reparse_point(&named_metadata));
        let named = std::fs::File::open(path).unwrap();
        assert_eq!(file_identity(&named).unwrap(), owner_identity);
        assert_eq!(
            named.metadata().unwrap().len(),
            0,
            "owned marker is not empty"
        );
        Vec::new()
    }
    #[cfg(not(windows))]
    {
        let _ = owner_identity;
        fs::read(path).unwrap()
    }
}

/// Unix owns directory handles, so its ordinary tree contains no child lock
/// markers. Windows owns the exact marker files, which must all be present.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn assert_owned_snapshot_markers_present(
    snapshot: &std::collections::BTreeMap<PathBuf, Vec<u8>>,
    owners: &std::collections::BTreeMap<PathBuf, FileIdentity>,
) {
    #[cfg(windows)]
    for expected in owners.keys() {
        assert!(
            snapshot.contains_key(expected),
            "owned marker disappeared: {expected:?}"
        );
    }
    #[cfg(not(windows))]
    let _ = (snapshot, owners);
}

#[cfg(test)]
mod medium_tests {
    #[cfg(unix)]
    use super::stable_path_identity_bytes;
    use super::{
        path_lock_identity_text, path_starts_with_host_root, provider_state_path_identity,
        windows_api_path_from_utf16,
    };
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[cfg(windows)]
    #[test]
    fn checked_directory_rejects_junction_and_sharing_violation() {
        use super::RetainedDirectoryCapability;
        use std::{ffi::OsStr, os::windows::fs::OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dir = RetainedDirectoryCapability::open(&root).unwrap();
        let target = root.join("Forms");
        fs::create_dir(&target).unwrap();
        crate::platform::testing::create_directory_junction_for_test(&target, &root.join("Link"))
            .unwrap();
        assert!(dir.check_directory_child(OsStr::new("Link")).is_err());
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&target)
            .unwrap();
        let name = OsStr::new("Forms");
        let err = dir.check_directory_child(name).unwrap_err();
        assert!(super::is_file_sharing_violation(&err));
        drop(lock);
        dir.check_directory_child(name).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn atomic_directory_publication_accepts_a_one_character_name() {
        use super::RetainedDirectoryCapability;

        let root = unique_temp_root("one-character-directory");
        fs::create_dir_all(&root).unwrap();
        let parent = RetainedDirectoryCapability::open(&fs::canonicalize(&root).unwrap()).unwrap();
        parent
            .create_directory_child_atomically(
                std::ffi::OsStr::new(".private-a"),
                std::ffi::OsStr::new("A"),
            )
            .unwrap();
        assert!(root.join("A").is_dir());
        assert!(!root.join(".private-a").exists());
        drop(parent);
        fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn saved_source_path_preserves_native_utf16_components() {
        use super::encode_relative_source_path;
        use base64::{engine::general_purpose::STANDARD, Engine};
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use std::path::{Path, PathBuf};

        let mut path = PathBuf::from("Payload");
        path.push(OsString::from_wide(&[
            0xd800,
            u16::from(b'.'),
            u16::from(b'b'),
        ]));
        let (encoding, text) = encode_relative_source_path(&path).into_parts();
        assert_eq!(encoding, "base64-utf16le");
        let expected = "Payload/"
            .encode_utf16()
            .chain([0xd800, u16::from(b'.'), u16::from(b'b')])
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        assert_eq!(STANDARD.decode(text).unwrap(), expected);
        let (encoding, text) =
            encode_relative_source_path(Path::new(r"Payload\Обычный.bin")).into_parts();
        assert_eq!(encoding, "utf8");
        assert_eq!(text, "Payload/Обычный.bin");
    }

    #[test]
    fn file_lock_contention_classifier_preserves_real_errors() {
        use super::is_file_lock_contended;

        assert!(is_file_lock_contended(&fs2::lock_contended_error()));
        assert!(is_file_lock_contended(&io::Error::from(
            io::ErrorKind::WouldBlock
        )));
        for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::Other] {
            assert!(!is_file_lock_contended(&io::Error::from(kind)), "{kind:?}");
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{
                ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
            };

            assert!(is_file_lock_contended(&io::Error::from_raw_os_error(
                ERROR_LOCK_VIOLATION as i32
            )));
            for code in [ERROR_SHARING_VIOLATION, ERROR_ACCESS_DENIED] {
                assert!(
                    !is_file_lock_contended(&io::Error::from_raw_os_error(code as i32)),
                    "{code}"
                );
            }
        }
        #[cfg(not(windows))]
        for code in [32, 33] {
            assert!(!is_file_lock_contended(&io::Error::from_raw_os_error(code)));
        }
    }

    #[cfg(windows)]
    use super::strip_windows_extended_length_prefix;

    #[cfg(any(unix, windows))]
    #[test]
    fn retained_large_reader_limits_each_chunk_and_honors_cancellation() {
        use super::RetainedDirectoryCapability;

        let root = unique_temp_root("chunked-retained-read");
        fs::create_dir_all(root.join("nested")).unwrap();
        let file = fs::File::create(root.join("nested/source.bsl")).unwrap();
        let file_bytes = 8 * 1024 * 1024 + 1;
        file.set_len(file_bytes).unwrap();
        drop(file);
        let physical_root = fs::canonicalize(&root).unwrap();
        let directory = RetainedDirectoryCapability::open(&physical_root).unwrap();
        let mut observed = 0_usize;
        let mut max_chunk = 0_usize;
        let total = directory
            .visit_relative_regular_chunks(
                Path::new("nested/source.bsl"),
                || Ok(()),
                |chunk| {
                    assert!(chunk.len() <= 64 * 1024);
                    observed += chunk.len();
                    max_chunk = max_chunk.max(chunk.len());
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(total, file_bytes);
        assert_eq!(observed, total as usize);
        assert_eq!(max_chunk, 64 * 1024);

        let mut checkpoints = 0;
        let interrupted = directory
            .visit_relative_regular_chunks(
                Path::new("nested/source.bsl"),
                || {
                    checkpoints += 1;
                    if checkpoints == 2 {
                        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                    }
                    Ok(())
                },
                |_| Ok(()),
            )
            .unwrap_err();
        assert_eq!(interrupted.kind(), io::ErrorKind::Interrupted);
        drop(directory);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn retained_bounded_reader_still_accepts_the_exact_byte_boundary() {
        use super::RetainedDirectoryCapability;

        let root = unique_temp_root("bounded-retained-boundary");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("source.xml"), b"abc").unwrap();
        let physical_root = fs::canonicalize(&root).unwrap();
        let directory = RetainedDirectoryCapability::open(&physical_root).unwrap();
        assert_eq!(
            directory
                .read_relative_regular_bounded(Path::new("source.xml"), 3)
                .unwrap(),
            b"abc"
        );
        let error = directory
            .read_relative_regular_bounded(Path::new("source.xml"), 2)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        drop(directory);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn retained_large_reader_stays_on_open_file_and_rejects_symlink() {
        use super::RetainedDirectoryCapability;

        let root = unique_temp_root("streamed-retained-identity");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("source.xml"), vec![b'a'; 128 * 1024]).unwrap();
        fs::write(root.join("replacement.xml"), vec![b'b'; 128 * 1024]).unwrap();
        let physical_root = fs::canonicalize(&root).unwrap();
        let directory = RetainedDirectoryCapability::open(&physical_root).unwrap();
        let mut replaced = false;
        let mut observed_b = false;
        let total = directory
            .visit_relative_regular_chunks(
                Path::new("source.xml"),
                || Ok(()),
                |chunk| {
                    if !replaced {
                        fs::rename(root.join("replacement.xml"), root.join("source.xml"))?;
                        replaced = true;
                    }
                    observed_b |= chunk.contains(&b'b');
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(total, 128 * 1024);
        assert!(
            !observed_b,
            "replacement contents entered the opened stream"
        );
        std::os::unix::fs::symlink(root.join("source.xml"), root.join("link.xml")).unwrap();
        assert!(directory
            .visit_relative_regular_chunks(Path::new("link.xml"), || Ok(()), |_| Ok(()))
            .is_err());
        drop(directory);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn retained_file_reopen_gives_streaming_readers_independent_offsets() {
        use super::RetainedDirectoryCapability;
        use std::io::Read;

        let root = unique_temp_root("independent-retained-readers");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("source.bsl"), b"first\nsecond\n").unwrap();
        let physical_root = fs::canonicalize(&root).unwrap();
        let directory = RetainedDirectoryCapability::open(&physical_root).unwrap();
        let retained = directory
            .retain_regular_child(std::ffi::OsStr::new("source.bsl"))
            .unwrap();
        let mut first = retained.open_named_identity_for_read().unwrap();
        let mut second = retained.open_named_identity_for_read().unwrap();
        let mut first_byte = [0_u8; 1];
        let mut second_byte = [0_u8; 1];
        first.read_exact(&mut first_byte).unwrap();
        second.read_exact(&mut second_byte).unwrap();
        assert_eq!(first_byte, *b"f");
        assert_eq!(second_byte, *b"f");
        drop((first, second, retained, directory));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn state_namespace_root_accepts_ancestor_alias_but_rejects_leaf_link() {
        use crate::state_fs::{
            open_state_directory_nofollow, open_state_namespace_root_nofollow, state_file_identity,
        };

        let root = tempfile::tempdir().unwrap();
        let physical_root = fs::canonicalize(root.path()).unwrap();
        let real_parent = physical_root.join("real");
        let real_root = real_parent.join("namespace");
        fs::create_dir_all(&real_root).unwrap();
        let ancestor_alias = physical_root.join("ancestor-alias");
        std::os::unix::fs::symlink(&real_parent, &ancestor_alias).unwrap();
        let aliased_root = ancestor_alias.join("namespace");
        let leaf_alias = physical_root.join("leaf-alias");
        std::os::unix::fs::symlink(&real_root, &leaf_alias).unwrap();

        let expected = open_state_directory_nofollow(&real_root).unwrap();
        let opened = open_state_namespace_root_nofollow(&aliased_root).unwrap();
        assert_eq!(
            state_file_identity(&opened).unwrap(),
            state_file_identity(&expected).unwrap()
        );
        assert!(open_state_namespace_root_nofollow(&leaf_alias).is_err());
        assert!(open_state_directory_nofollow(&aliased_root).is_err());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn secure_absolute_directory_creation_builds_missing_components_from_anchors() {
        use super::{
            file_identity, open_directory_nofollow, open_or_create_absolute_directory_path_nofollow,
        };

        let root = unique_temp_root("secure-open-or-create");
        fs::create_dir_all(&root).unwrap();
        let physical_root = fs::canonicalize(&root).unwrap();
        let requested = physical_root.join("provider").join("state");

        let opened = open_or_create_absolute_directory_path_nofollow(&requested).unwrap();

        assert_eq!(
            file_identity(&opened).unwrap(),
            file_identity(&open_directory_nofollow(&requested).unwrap()).unwrap()
        );
        drop(opened);
        fs::remove_dir_all(root).unwrap();
    }

    /// На Windows `std::path::absolute` убирала `.` и `..` до проверки, и путь
    /// проходил; на Unix тот же путь отклонялся. Тест держит одно правило
    /// и один текст отказа на обеих ОС.
    #[cfg(any(unix, windows))]
    #[test]
    fn secure_absolute_directory_open_rejects_parent_component_on_every_os() {
        use super::{
            open_absolute_directory_path_nofollow, open_or_create_absolute_directory_path_nofollow,
        };
        use std::path::PathBuf;

        let created = unique_temp_root("secure-open-non-normal");
        fs::create_dir_all(created.join("inner")).unwrap();
        // Корень берётся физическим: временный каталог macOS лежит под
        // симлинком `/var`, и защищённое открытие отвергло бы его раньше,
        // чем дошло бы до проверяемого элемента.
        let root = fs::canonicalize(&created).unwrap();
        // Цель существует: отказ даёт сам элемент `..`, а не её отсутствие.
        assert!(root.join("inner").is_dir());
        // Путь собирается строкой: на пути с префиксом `\\?\` (его даёт
        // `canonicalize` на Windows) `PathBuf::push` убрал бы `..` сам,
        // и проверялся бы уже нормализованный путь.
        let mut text = root.into_os_string();
        for name in ["inner", "..", "inner"] {
            text.push(std::path::MAIN_SEPARATOR_STR);
            text.push(name);
        }
        let detoured = PathBuf::from(text);

        for error in [
            open_absolute_directory_path_nofollow(&detoured)
                .expect_err("путь с `..` не открывается"),
            open_or_create_absolute_directory_path_nofollow(&detoured)
                .expect_err("путь с `..` не создаётся"),
        ] {
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(
                error.to_string(),
                "secure directory path contains a non-normal component"
            );
        }

        fs::remove_dir_all(created).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn secure_absolute_directory_creation_rejects_link_ancestor_without_writing_through_it() {
        use super::{create_test_directory_link, open_or_create_absolute_directory_path_nofollow};

        #[cfg(windows)]
        const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
        let root = unique_temp_root("secure-open-or-create-link");
        fs::create_dir_all(&root).unwrap();
        let physical_root = fs::canonicalize(&root).unwrap();
        let redirected = physical_root.join("redirected");
        fs::create_dir(&redirected).unwrap();
        let link = physical_root.join("link");
        if let Err(error) = create_test_directory_link(&redirected, &link) {
            #[cfg(windows)]
            if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) {
                fs::remove_dir_all(root).unwrap();
                unica_process::test_support::skip_without_host_capability(
                    unica_process::test_support::HostCapability::Symlink,
                    "creating a directory link needs the symlink privilege",
                );
                return;
            }
            panic!("failed to create directory link fixture: {error}");
        }

        assert!(open_or_create_absolute_directory_path_nofollow(&link.join("state")).is_err());
        assert!(!redirected.join("state").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    mod windows {
        use super::{fs, io, unique_temp_root};
        use crate::platform::filesystem::{
            create_new_directory_child, create_owner_only_directory,
            create_owner_only_directory_child, create_owner_only_file,
            create_owner_only_file_child, delete_open_child, directory_query_is_end, file_identity,
            nt_create_options_for_std_file, open_any_child_for_delete, open_any_child_nofollow,
            open_directory_child_for_rename, open_directory_child_nofollow,
            open_directory_nofollow, open_regular_child_nofollow, opened_child_kind,
            parse_directory_information_buffer, read_directory_names,
            rename_directory_handle_child_no_replace,
            rename_identity_bound_regular_child_no_replace,
            set_before_identity_bound_cleanup_mutation_hook, verify_owner_only_acl,
            verify_owner_only_security_descriptor, with_case_sensitivity_query_error,
            OpenedChildKind, OwnerOnlySecurityAttributes, RetainedDirectoryCapability,
        };
        use std::ffi::OsString;
        use std::mem::{offset_of, size_of};
        use std::ptr;

        use windows_sys::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_CALL_NOT_IMPLEMENTED, ERROR_FILE_NOT_FOUND,
            ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
            ERROR_NO_MORE_FILES,
        };

        use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_ID_BOTH_DIR_INFO, WRITE_DAC};

        #[test]
        fn owner_only_directory_is_opened_without_following_reparse_points() {
            let root = unique_temp_root("owner-only-directory");
            fs::create_dir_all(&root).unwrap();
            let private = root.join("private");

            let handle = create_owner_only_directory(&private).unwrap();

            verify_owner_only_acl(&handle).unwrap();
            assert_eq!(
                file_identity(&handle).unwrap(),
                file_identity(&open_directory_nofollow(&private).unwrap()).unwrap()
            );
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn directory_open_rejects_a_reparse_point() {
            let root = unique_temp_root("directory-reparse");
            let real = root.join("real");
            let link = root.join("link");
            fs::create_dir_all(&real).unwrap();
            // Предмет проверки — точка повторного разбора, а отказ стоит
            // на её атрибуте, не на метке ссылки. Соединение каталогов несёт
            // тот же атрибут и создаётся без привилегии, поэтому проверка
            // исполняется здесь и покрывает второй вид точки.
            crate::platform::testing::create_directory_junction_for_test(&real, &link).unwrap();

            let error = open_directory_nofollow(&link).unwrap_err();

            assert!(matches!(
                error.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::PermissionDenied
            ));
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn directory_open_rejects_an_ordinary_file() {
            let root = unique_temp_root("directory-file");
            fs::create_dir_all(&root).unwrap();
            let file = root.join("not-a-directory");
            fs::write(&file, b"not a directory").unwrap();

            let error = open_directory_nofollow(&file).unwrap_err();

            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn owner_only_file_has_the_final_acl_at_creation() {
            let root = unique_temp_root("owner-only-file");
            fs::create_dir_all(&root).unwrap();
            let private = root.join("effective.yaml");

            let handle = create_owner_only_file(&private).unwrap();

            verify_owner_only_acl(&handle).unwrap();
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn owner_only_acl_verifier_rejects_a_reduced_access_mask() {
            use windows_sys::Win32::Security::{
                GetAce, GetSecurityDescriptorDacl, ACCESS_ALLOWED_ACE,
            };

            let security = OwnerOnlySecurityAttributes::current_user().unwrap();
            let mut dacl_present = 0;
            let mut dacl = ptr::null_mut();
            let mut dacl_defaulted = 0;
            // SAFETY: the security owner retains a valid descriptor and all output pointers are
            // writable for the duration of the call.
            assert_ne!(
                unsafe {
                    GetSecurityDescriptorDacl(
                        security.security_descriptor(),
                        &mut dacl_present,
                        &mut dacl,
                        &mut dacl_defaulted,
                    )
                },
                0
            );
            assert_ne!(dacl_present, 0);
            let mut ace = ptr::null_mut();
            // SAFETY: the owner-only descriptor contains exactly one access-allowed ACE.
            assert_ne!(unsafe { GetAce(dacl, 0, &mut ace) }, 0);
            // SAFETY: the SDDL fixture creates an ACCESS_ALLOWED_ACE at index zero.
            unsafe { (*ace.cast::<ACCESS_ALLOWED_ACE>()).Mask = 0 };

            let error =
                verify_owner_only_security_descriptor(security.security_descriptor()).unwrap_err();

            assert!(error.to_string().contains("full access"), "{error}");
        }

        #[test]
        fn owner_only_acl_verifier_rejects_an_unexpected_ace_flag() {
            use windows_sys::Win32::Security::{
                GetAce, GetSecurityDescriptorDacl, ACE_HEADER, INHERIT_ONLY_ACE,
            };

            let security = OwnerOnlySecurityAttributes::current_user().unwrap();
            let mut dacl_present = 0;
            let mut dacl = ptr::null_mut();
            let mut dacl_defaulted = 0;
            // SAFETY: the security owner retains a valid descriptor and all output pointers are
            // writable for the duration of the call.
            assert_ne!(
                unsafe {
                    GetSecurityDescriptorDacl(
                        security.security_descriptor(),
                        &mut dacl_present,
                        &mut dacl,
                        &mut dacl_defaulted,
                    )
                },
                0
            );
            assert_ne!(dacl_present, 0);
            let mut ace = ptr::null_mut();
            // SAFETY: the owner-only descriptor contains exactly one ACE.
            assert_ne!(unsafe { GetAce(dacl, 0, &mut ace) }, 0);
            // SAFETY: GetAce returned a valid ACE header inside the live descriptor.
            unsafe { (*ace.cast::<ACE_HEADER>()).AceFlags = INHERIT_ONLY_ACE as u8 };

            let error =
                verify_owner_only_security_descriptor(security.security_descriptor()).unwrap_err();

            assert!(error.to_string().contains("flags"), "{error}");
        }

        #[test]
        fn owner_only_file_child_is_created_through_its_retained_parent() {
            use std::io::Write;

            let root = unique_temp_root("owner-only-file-child");
            fs::create_dir_all(&root).unwrap();
            let parent = open_directory_nofollow(&root).unwrap();

            let mut handle =
                create_owner_only_file_child(&parent, std::ffi::OsStr::new("effective.yaml"))
                    .unwrap();

            handle.write_all(b"private").unwrap();
            verify_owner_only_acl(&handle).unwrap();
            drop(handle);
            drop(parent);
            assert_eq!(fs::read(root.join("effective.yaml")).unwrap(), b"private");
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn windows_relative_open_fails_closed_when_parent_case_sensitivity_is_ambiguous() {
            let root = unique_temp_root("ambiguous-parent-case-sensitivity");
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("entry.txt"), b"entry").unwrap();
            let parent = open_directory_nofollow(&root).unwrap();

            let error = with_case_sensitivity_query_error(ERROR_ACCESS_DENIED, || {
                open_regular_child_nofollow(&parent, std::ffi::OsStr::new("entry.txt"))
            })
            .expect_err("an ambiguous parent case-sensitivity query must fail closed");

            assert!(error.to_string().contains("case-sensitive"), "{error}");
            drop(parent);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn windows_relative_open_accepts_a_declined_case_sensitivity_query() {
            use std::io::Read;

            for reported in [
                ERROR_INVALID_FUNCTION,
                ERROR_INVALID_PARAMETER,
                ERROR_NOT_SUPPORTED,
                ERROR_CALL_NOT_IMPLEMENTED,
            ] {
                let root = unique_temp_root("unsupported-parent-case-sensitivity");
                fs::create_dir_all(&root).unwrap();
                fs::write(root.join("entry.txt"), b"entry").unwrap();
                let parent = open_directory_nofollow(&root).unwrap();

                let mut child = with_case_sensitivity_query_error(reported, || {
                    open_regular_child_nofollow(&parent, std::ffi::OsStr::new("entry.txt"))
                })
                .unwrap_or_else(|error| {
                    panic!("a declined case-sensitivity query must still open the child, but Windows error {reported} was reported as {error}")
                });

                let mut contents = Vec::new();
                child.read_to_end(&mut contents).unwrap();
                assert_eq!(contents, b"entry");
                drop(child);
                drop(parent);
                fs::remove_dir_all(root).unwrap();
            }
        }

        #[test]
        fn windows_regular_child_open_reports_directory_as_wrong_kind() {
            let root = unique_temp_root("regular-child-directory");
            fs::create_dir_all(root.join("Archive.xml")).unwrap();
            let parent = open_directory_nofollow(&root).unwrap();

            let error = open_regular_child_nofollow(&parent, std::ffi::OsStr::new("Archive.xml"))
                .expect_err("a directory must not be returned as a regular child");

            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{error}");
            drop(parent);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn owner_only_directory_child_can_be_reopened_for_delete() {
            let root = unique_temp_root("owner-only-directory-delete-reopen");
            fs::create_dir_all(&root).unwrap();
            let root_handle = open_directory_nofollow(&root).unwrap();
            let parent =
                create_owner_only_directory_child(&root_handle, std::ffi::OsStr::new("parent"))
                    .unwrap();
            let created =
                create_owner_only_directory_child(&parent, std::ffi::OsStr::new("private"))
                    .unwrap();
            let retained_file =
                create_owner_only_file_child(&created, std::ffi::OsStr::new("retained.txt"))
                    .unwrap();
            let expected_identity = file_identity(&created).unwrap();

            let reopened =
                open_any_child_for_delete(&parent, std::ffi::OsStr::new("private")).unwrap();

            assert_eq!(
                opened_child_kind(&reopened).unwrap(),
                OpenedChildKind::Directory
            );
            assert_eq!(file_identity(&reopened).unwrap(), expected_identity);
            drop(reopened);
            drop(retained_file);
            drop(created);
            drop(parent);
            drop(root_handle);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn regular_child_moves_into_live_created_directory_handle() {
            let root = unique_temp_root("regular-child-live-destination");
            fs::create_dir_all(&root).unwrap();
            let root_handle = open_directory_nofollow(&root).unwrap();
            let source_name = std::ffi::OsStr::new("published.bin");
            let destination_name = std::ffi::OsStr::new("quarantined.bin");
            fs::write(root.join(source_name), b"published bytes").unwrap();
            let retained_source = open_regular_child_nofollow(&root_handle, source_name).unwrap();
            let source_identity = file_identity(&retained_source).unwrap();
            let recovery =
                create_new_directory_child(&root_handle, std::ffi::OsStr::new("recovery")).unwrap();

            rename_identity_bound_regular_child_no_replace(
                &root_handle,
                source_name,
                source_identity,
                &retained_source,
                &recovery,
                destination_name,
            )
            .expect("a retained recovery directory must accept an identity-bound child move");

            assert!(!root.join(source_name).exists());
            assert_eq!(
                fs::read(root.join("recovery").join(destination_name)).unwrap(),
                b"published bytes"
            );
            drop(retained_source);
            drop(recovery);
            drop(root_handle);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn identity_bound_regular_child_atomically_replaces_in_retained_parent() {
            use crate::platform::filesystem::{
                create_new_regular_child, replace_identity_bound_regular_child,
            };
            use std::io::Write;

            let root = unique_temp_root("identity-bound-file-replace");
            fs::create_dir_all(&root).unwrap();
            let parent = open_directory_nofollow(&root).unwrap();
            let stage_name = std::ffi::OsStr::new("stage.bin");
            let target_name = std::ffi::OsStr::new("record.bin");
            fs::write(root.join(target_name), b"old").unwrap();
            let mut stage = create_new_regular_child(&parent, stage_name).unwrap();
            stage.write_all(b"new").unwrap();
            stage.sync_all().unwrap();
            let identity = file_identity(&stage).unwrap();

            replace_identity_bound_regular_child(
                &parent,
                stage_name,
                identity,
                &stage,
                target_name,
            )
            .unwrap();

            assert_eq!(fs::read(root.join(target_name)).unwrap(), b"new");
            drop(stage);
            drop(parent);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn windows_retained_atomic_replace_returns_the_named_destination_capability() {
            let root = unique_temp_root("retained-atomic-replace-destination");
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("record.json"), b"old").unwrap();
            let directory = RetainedDirectoryCapability::open(&root).unwrap();
            let previous = directory
                .retain_regular_child(std::ffi::OsStr::new("record.json"))
                .unwrap();

            let published = directory
                .replace_regular_child_atomically(
                    std::ffi::OsStr::new("stage.tmp"),
                    std::ffi::OsStr::new("record.json"),
                    b"new",
                )
                .expect("native Windows replacement must flush and retain its renamed handle");

            published.validate_named_identity().unwrap();
            assert_eq!(published.read_bounded(16).unwrap(), b"new");
            assert_eq!(
                previous.read_bounded(16).unwrap(),
                b"old",
                "an already-retained preimage must remain readable after POSIX replacement"
            );
            drop(previous);
            drop(published);
            drop(directory);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn ownership_lock_child_cannot_be_replaced_or_deleted_while_locked() {
            use crate::platform::filesystem::{
                open_directory_ownership_lock, replace_file_atomically,
            };
            use fs2::FileExt;

            let root = unique_temp_root("directory-ownership-lock-sharing");
            fs::create_dir_all(&root).unwrap();
            let parent = open_directory_nofollow(&root).unwrap();
            let lock_name = std::ffi::OsStr::new(".owner.lock");
            let owner = open_directory_ownership_lock(&parent, lock_name).unwrap();
            owner.try_lock_exclusive().unwrap();

            assert!(fs::rename(root.join(lock_name), root.join("displaced.lock")).is_err());
            assert!(fs::remove_file(root.join(lock_name)).is_err());
            let replacement = root.join("replacement.lock");
            fs::write(&replacement, b"replacement").unwrap();
            assert!(replace_file_atomically(&replacement, &root.join(lock_name)).is_err());
            let contender = open_directory_ownership_lock(&parent, lock_name).unwrap();
            assert!(contender.try_lock_exclusive().is_err());

            drop(contender);
            drop(owner);
            drop(parent);
            fs::remove_file(replacement).unwrap();
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn generic_delete_child_open_does_not_require_attribute_write_access() {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Security::{
                GetAce, GetSecurityDescriptorDacl, SetFileSecurityW, ACCESS_ALLOWED_ACE,
                DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
            };
            use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, SYNCHRONIZE};

            let root = unique_temp_root("delete-child-without-write-attributes");
            fs::create_dir_all(&root).unwrap();
            let child_path = root.join("cleanup.bin");
            fs::write(&child_path, b"cleanup").unwrap();
            let security = OwnerOnlySecurityAttributes::current_user().unwrap();
            let mut dacl_present = 0;
            let mut dacl = ptr::null_mut();
            let mut dacl_defaulted = 0;
            // SAFETY: the security owner retains a valid descriptor and all output pointers are
            // writable for the duration of the call.
            assert_ne!(
                unsafe {
                    GetSecurityDescriptorDacl(
                        security.security_descriptor(),
                        &mut dacl_present,
                        &mut dacl,
                        &mut dacl_defaulted,
                    )
                },
                0
            );
            assert_ne!(dacl_present, 0);
            let mut ace = ptr::null_mut();
            // SAFETY: the owner-only descriptor contains exactly one access-allowed ACE.
            assert_ne!(unsafe { GetAce(dacl, 0, &mut ace) }, 0);
            // SAFETY: the owner-only descriptor creates an ACCESS_ALLOWED_ACE at index zero.
            unsafe {
                (*ace.cast::<ACCESS_ALLOWED_ACE>()).Mask =
                    DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE | WRITE_DAC;
            }
            let mut wide_path = child_path.as_os_str().encode_wide().collect::<Vec<_>>();
            wide_path.push(0);
            // SAFETY: the path is NUL-terminated and the security descriptor stays live through
            // the call. The reduced DACL deliberately grants deletion but not attribute writes.
            assert_ne!(
                unsafe {
                    SetFileSecurityW(
                        wide_path.as_ptr(),
                        DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                        security.security_descriptor(),
                    )
                },
                0,
                "{}",
                io::Error::last_os_error()
            );
            let parent = open_directory_nofollow(&root).unwrap();

            let child = open_any_child_for_delete(&parent, std::ffi::OsStr::new("cleanup.bin"))
                .expect("generic delete-only callers must not require FILE_WRITE_ATTRIBUTES");
            delete_open_child(&child).unwrap();

            drop(child);
            drop(parent);
            assert!(!child_path.exists());
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn failed_single_file_publication_unlinks_stage_while_another_handle_is_open() {
            use std::io::{Read, Seek, SeekFrom};
            use std::sync::{Arc, Mutex};

            let root = unique_temp_root("single-file-stage-open-handle");
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("target.bin"), b"existing").unwrap();
            let directory = RetainedDirectoryCapability::open(&root).unwrap();
            let stage_name = std::ffi::OsStr::new("stage.bin");
            let other = Arc::new(Mutex::new(None));
            let hook_other = Arc::clone(&other);
            let stage_path = root.join(stage_name);
            set_before_identity_bound_cleanup_mutation_hook(move || {
                *hook_other.lock().unwrap() = Some(fs::File::open(&stage_path).unwrap());
            });

            directory
                .create_regular_child_atomically(
                    stage_name,
                    std::ffi::OsStr::new("target.bin"),
                    b"new bytes",
                )
                .expect_err("существующая цель должна отклонить create-only публикацию");

            let names = read_directory_names(&directory.retained.directory).unwrap();
            assert!(
                !names.iter().any(|name| name == stage_name),
                "неудачная публикация одного файла оставила delete-pending имя: {names:?}"
            );
            let mut other = other
                .lock()
                .unwrap()
                .take()
                .expect("перехватчик очистки должен сработать");
            other.seek(SeekFrom::Start(0)).unwrap();
            let mut bytes = Vec::new();
            other.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, b"new bytes");

            drop(other);
            drop(directory);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn windows_open_any_child_nofollow_classifies_a_reparse_point() {
            let root = unique_temp_root("open-any-reparse");
            fs::create_dir_all(&root).unwrap();
            let target = root.join("target.txt");
            fs::write(&target, b"target").unwrap();
            // Подменяется файл, а соединение бывает только на каталог:
            // без привилегии ссылок эту точку повторного разбора не создать.
            let link = crate::platform::testing::create_file_link_fixture_for_test(
                &target,
                root.join("link.txt"),
            )
            .unwrap();
            if link != crate::platform::testing::FileLinkFixtureOutcome::Created {
                fs::remove_dir_all(&root).unwrap();
                unica_process::test_support::skip_without_host_capability(
                    unica_process::test_support::HostCapability::Symlink,
                    "the reparse point of the test is a file symbolic link",
                );
                return;
            }
            let parent = open_directory_nofollow(&root).unwrap();

            let (opened, kind) = open_any_child_nofollow(&parent, std::ffi::OsStr::new("link.txt"))
                .expect("a no-follow open must return the reparse point itself");

            assert_eq!(kind, OpenedChildKind::ReparsePoint);
            assert_eq!(opened_child_kind(&opened).unwrap(), kind);
            drop(opened);
            drop(parent);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn windows_open_any_child_nofollow_classifies_a_directory_reparse_point() {
            const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

            let root = unique_temp_root("open-any-directory-reparse");
            fs::create_dir_all(&root).unwrap();
            let target = root.join("target");
            fs::create_dir(&target).unwrap();
            let link = root.join("link");
            if let Err(error) = std::os::windows::fs::symlink_dir(&target, &link) {
                if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) {
                    fs::remove_dir_all(root).unwrap();
                    unica_process::test_support::skip_without_host_capability(
                        unica_process::test_support::HostCapability::Symlink,
                        "creating a directory symlink needs the symlink privilege",
                    );
                    return;
                }
                panic!("failed to create directory symlink: {error}");
            }
            let parent = open_directory_nofollow(&root).unwrap();

            let (opened, kind) = open_any_child_nofollow(&parent, std::ffi::OsStr::new("link"))
                .expect("a no-follow open must return the directory reparse point itself");

            assert_eq!(kind, OpenedChildKind::ReparsePoint);
            assert_eq!(opened_child_kind(&opened).unwrap(), kind);
            drop(opened);
            drop(parent);
            fs::remove_dir_all(root).unwrap();
        }

        /// rule: INV.RUNTIME.DAEMON-STATE-COLLECTION
        #[test]
        fn retirement_excludes_daemon_opens_during_the_final_inspection() -> io::Result<()> {
            use crate::state_fs::{
                create_state_directory_child, create_state_file_child, open_state_directory_child,
                open_state_directory_nofollow, rename_released_state_directory_if,
                state_file_identity, StateHandle,
            };
            use std::ffi::OsStr;
            use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

            let temp = tempfile::tempdir()?;
            let parent = open_state_directory_nofollow(&temp.path().canonicalize()?)?;
            let source = OsStr::new("state");
            let trash = OsStr::new("trash");
            let daemon = create_state_directory_child(&parent, source)?;
            let expected = state_file_identity(&daemon)?;
            let blocked =
                rename_released_state_directory_if(&parent, source, expected, trash, |_| {
                    panic!("an active directory owner must prevent inspection")
                });
            assert_eq!(
                blocked.unwrap_err().raw_os_error(),
                Some(ERROR_SHARING_VIOLATION as i32)
            );

            // A new owner can finish this publication before the collector regains admission.
            drop(create_state_file_child(&daemon, OsStr::new("receipt"))?);
            drop(daemon);
            let inspect = |claimed: &StateHandle| -> io::Result<bool> {
                let denied = open_state_directory_child(&parent, source).unwrap_err();
                assert_eq!(denied.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));
                let mut vacant = true;
                claimed.visit_immediate_names(|_| -> io::Result<()> {
                    vacant = false;
                    Ok(())
                })?;
                Ok(vacant)
            };
            assert!(!rename_released_state_directory_if(
                &parent, source, expected, trash, inspect
            )?);
            assert!(!temp.path().join(trash).exists());

            std::fs::remove_file(temp.path().join(source).join("receipt"))?;
            assert!(rename_released_state_directory_if(
                &parent, source, expected, trash, inspect
            )?);
            assert_eq!(
                state_file_identity(&open_state_directory_child(&parent, trash)?)?,
                expected
            );
            assert!(!temp.path().join(source).exists());
            Ok(())
        }

        #[test]
        fn populated_child_moves_between_live_owner_only_parent_handles() {
            use std::io::Write;

            let root = unique_temp_root("owner-only-directory-rename");
            fs::create_dir_all(&root).unwrap();
            let root_handle = open_directory_nofollow(&root).unwrap();
            let source_parent = create_owner_only_directory_child(
                &root_handle,
                std::ffi::OsStr::new("source-parent"),
            )
            .unwrap();
            let destination_parent = create_owner_only_directory_child(
                &root_handle,
                std::ffi::OsStr::new("destination-parent"),
            )
            .unwrap();
            let mut effective =
                create_owner_only_file_child(&source_parent, std::ffi::OsStr::new("config.yaml"))
                    .unwrap();
            effective.write_all(b"private").unwrap();
            let source =
                create_owner_only_directory_child(&source_parent, std::ffi::OsStr::new("payload"))
                    .unwrap();
            let mut payload =
                create_owner_only_file_child(&source, std::ffi::OsStr::new("new.txt")).unwrap();
            payload.write_all(b"new").unwrap();
            drop(payload);
            drop(source);
            let source_for_rename =
                open_directory_child_for_rename(&source_parent, std::ffi::OsStr::new("payload"))
                    .unwrap();

            rename_directory_handle_child_no_replace(
                &source_for_rename,
                &destination_parent,
                std::ffi::OsStr::new("payload"),
            )
            .unwrap();
            let effective_for_delete =
                open_any_child_for_delete(&source_parent, std::ffi::OsStr::new("config.yaml"))
                    .unwrap();
            delete_open_child(&effective_for_delete).unwrap();
            drop(effective_for_delete);
            drop(effective);
            let source_parent_for_delete =
                open_any_child_for_delete(&root_handle, std::ffi::OsStr::new("source-parent"))
                    .unwrap();

            assert!(!root.join("source-parent").join("payload").exists());
            assert_eq!(
                fs::read(
                    root.join("destination-parent")
                        .join("payload")
                        .join("new.txt")
                )
                .unwrap(),
                b"new"
            );
            drop(source_parent_for_delete);
            drop(source_for_rename);
            drop(destination_parent);
            drop(source_parent);
            drop(root_handle);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn windows_handle_enumeration_uses_the_retained_directory_after_path_replacement() {
            let root = unique_temp_root("retained-enumeration");
            let original = root.join("directory");
            let displaced = root.join("directory-displaced");
            fs::create_dir_all(&original).unwrap();
            fs::write(original.join("alpha.txt"), b"alpha").unwrap();
            fs::write(original.join("zeta.txt"), b"zeta").unwrap();
            let directory = open_directory_nofollow(&original).unwrap();
            fs::rename(&original, &displaced).unwrap();
            fs::create_dir(&original).unwrap();
            fs::write(original.join("decoy.txt"), b"decoy").unwrap();

            let names = read_directory_names(&directory).unwrap();

            assert_eq!(
                names,
                vec![OsString::from("alpha.txt"), OsString::from("zeta.txt")]
            );
            drop(directory);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn windows_handle_enumeration_accepts_a_handle_relative_child() {
            let root = unique_temp_root("child-enumeration");
            let child_path = root.join("child");
            fs::create_dir_all(&child_path).unwrap();
            fs::write(child_path.join("entry.txt"), b"entry").unwrap();
            let parent = open_directory_nofollow(&root).unwrap();
            let child =
                open_directory_child_nofollow(&parent, std::ffi::OsStr::new("child")).unwrap();

            let names = read_directory_names(&child).unwrap();

            assert_eq!(names, vec![OsString::from("entry.txt")]);
            drop(child);
            drop(parent);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn windows_handle_enumeration_accepts_a_new_private_child() {
            let root = unique_temp_root("private-child-enumeration");
            fs::create_dir_all(&root).unwrap();
            let parent = open_directory_nofollow(&root).unwrap();
            let child =
                create_owner_only_directory_child(&parent, std::ffi::OsStr::new("child")).unwrap();
            fs::write(root.join("child").join("entry.txt"), b"entry").unwrap();

            let names = read_directory_names(&child).unwrap();

            assert_eq!(names, vec![OsString::from("entry.txt")]);
            drop(child);
            drop(parent);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn windows_nt_create_options_for_std_file_are_synchronous() {
            const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
            const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            const FILE_SYNCHRONOUS_IO_ALERT: u32 = 0x0000_0010;
            const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
            use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;

            let options = nt_create_options_for_std_file(
                SYNCHRONIZE,
                FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
            )
            .unwrap();

            assert_ne!(options & FILE_SYNCHRONOUS_IO_NONALERT, 0);
            assert_eq!(options & FILE_SYNCHRONOUS_IO_ALERT, 0);
            assert_ne!(options & FILE_DIRECTORY_FILE, 0);
            assert_ne!(options & FILE_OPEN_REPARSE_POINT, 0);
        }

        #[test]
        fn windows_nt_create_options_reject_asynchronous_std_file_access() {
            let error = nt_create_options_for_std_file(0, 0).unwrap_err();

            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert!(error.to_string().contains("SYNCHRONIZE"), "{error}");
        }

        #[test]
        fn windows_directory_enumeration_status_classifier_distinguishes_first_query_eos() {
            let no_more = io::Error::from_raw_os_error(ERROR_NO_MORE_FILES as i32);
            let no_match = io::Error::from_raw_os_error(ERROR_FILE_NOT_FOUND as i32);
            let denied = io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32);

            assert!(directory_query_is_end(true, &no_more));
            assert!(directory_query_is_end(false, &no_more));
            assert!(directory_query_is_end(true, &no_match));
            assert!(!directory_query_is_end(false, &no_match));
            assert!(!directory_query_is_end(true, &denied));
        }

        #[test]
        fn windows_directory_enumeration_accepts_an_empty_retained_directory() {
            let root = unique_temp_root("empty-enumeration");
            fs::create_dir_all(&root).unwrap();
            let directory = open_directory_nofollow(&root).unwrap();

            assert!(read_directory_names(&directory).unwrap().is_empty());

            drop(directory);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn windows_directory_enumeration_reads_multiple_native_buffers() {
            let root = unique_temp_root("multi-buffer-enumeration");
            fs::create_dir_all(&root).unwrap();
            let mut expected = Vec::new();
            for index in 0..900 {
                let name = format!("{index:04}-{}.xml", "x".repeat(80));
                fs::write(root.join(&name), b"x").unwrap();
                expected.push(OsString::from(name));
            }
            let directory = open_directory_nofollow(&root).unwrap();

            let names = read_directory_names(&directory).unwrap();

            assert_eq!(names, expected);
            drop(directory);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn windows_directory_parser_rejects_an_unaligned_next_record() {
            let mut buffer = vec![0u8; 512];
            let name_length = 2u32;
            let minimum_record_bytes =
                offset_of!(FILE_ID_BOTH_DIR_INFO, FileName) + name_length as usize;
            let next = (((minimum_record_bytes + 7) & !7) + 4) as u32;
            assert!(next as usize >= minimum_record_bytes);
            assert_eq!(next % 8, 4);
            // SAFETY: the test buffer is large enough for each field and unaligned writes accept
            // Vec<u8>'s alignment.
            unsafe {
                std::ptr::write_unaligned(
                    buffer
                        .as_mut_ptr()
                        .add(offset_of!(FILE_ID_BOTH_DIR_INFO, NextEntryOffset))
                        .cast::<u32>(),
                    next,
                );
                std::ptr::write_unaligned(
                    buffer
                        .as_mut_ptr()
                        .add(offset_of!(FILE_ID_BOTH_DIR_INFO, FileNameLength))
                        .cast::<u32>(),
                    name_length,
                );
                std::ptr::write_unaligned(
                    buffer
                        .as_mut_ptr()
                        .add(offset_of!(FILE_ID_BOTH_DIR_INFO, FileName))
                        .cast::<u16>(),
                    b'a' as u16,
                );
            }
            let mut names = Vec::new();

            let error = parse_directory_information_buffer(&buffer, &mut names).unwrap_err();

            assert!(error.to_string().contains("8-byte-aligned"), "{error}");
        }

        #[test]
        fn windows_directory_parser_rejects_a_truncated_rust_header() {
            let buffer = vec![0u8; size_of::<FILE_ID_BOTH_DIR_INFO>() - 1];
            let mut names = Vec::new();

            let error = parse_directory_information_buffer(&buffer, &mut names).unwrap_err();

            assert!(error.to_string().contains("complete header"), "{error}");
        }
    }

    /// A whole-file read takes chunks and stops at the checkpoint
    /// between them instead of finishing a large file past its deadline.
    /// rule: INV.SOURCE.REVISION-CONTENT-BOUNDS
    #[test]
    fn checked_read_stops_between_chunks_and_keeps_a_planner_limit() {
        let root = unique_temp_root("checked-read");
        fs::create_dir_all(&root).unwrap();
        let image = (0..3 * super::CHECKED_READ_CHUNK_BYTES + 7)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        fs::write(root.join("large.bin"), &image).unwrap();
        let directory =
            super::RetainedDirectoryCapability::open(&fs::canonicalize(&root).unwrap()).unwrap();
        let file = directory
            .retain_regular_child(std::ffi::OsStr::new("large.bin"))
            .unwrap();

        let mut checks = 0;
        let whole = file
            .read_checked(usize::MAX, || {
                checks += 1;
                Ok::<(), ()>(())
            })
            .unwrap();
        assert_eq!(whole, image);
        // Four chunks hold the file; the fifth read sees its end.
        assert_eq!(checks, 5, "one checkpoint before each read");
        let (len, sha256) = file.sha256_checked(|| Ok::<(), ()>(())).unwrap();
        assert_eq!(len, image.len());
        assert_eq!(
            sha256,
            <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(&image))
        );

        let mut checks = 0;
        let stopped = file.read_checked(usize::MAX, || {
            checks += 1;
            if checks == 2 {
                Err("deadline")
            } else {
                Ok(())
            }
        });
        assert!(
            matches!(stopped, Err(super::CheckedReadError::Stopped("deadline"))),
            "{stopped:?}"
        );
        assert_eq!(checks, 2, "the read stops at the failing checkpoint");

        let limited = file.read_checked(image.len() - 1, || Ok::<(), ()>(()));
        assert!(
            matches!(&limited, Err(super::CheckedReadError::Io(error)) if error.kind() == io::ErrorKind::InvalidData),
            "{limited:?}"
        );
        assert_eq!(
            file.read_checked(image.len(), || Ok::<(), ()>(())).unwrap(),
            image
        );
        drop(file);
        drop(directory);
        fs::remove_dir_all(root).unwrap();
    }

    /// The preimage comparison reads in chunks against the retained
    /// image and tells equal, changed, shorter and longer files apart.
    /// rule: INV.SOURCE.REVISION-CONTENT-BOUNDS
    #[test]
    fn checked_comparison_matches_only_the_exact_image() {
        let root = unique_temp_root("checked-compare");
        fs::create_dir_all(&root).unwrap();
        let image = (0..2 * super::CHECKED_READ_CHUNK_BYTES + 3)
            .map(|index| (index % 253) as u8)
            .collect::<Vec<_>>();
        fs::write(root.join("image.bin"), &image).unwrap();
        let directory =
            super::RetainedDirectoryCapability::open(&fs::canonicalize(&root).unwrap()).unwrap();
        let file = directory
            .retain_regular_child(std::ffi::OsStr::new("image.bin"))
            .unwrap();
        let compare =
            |expected: &[u8]| file.matches_checked(expected, || Ok::<(), ()>(())).unwrap();

        assert!(compare(&image));
        let mut changed = image.clone();
        let last = changed.len() - 1;
        changed[last] ^= 1;
        assert!(!compare(&changed), "a changed last byte");
        assert!(!compare(&image[..image.len() - 1]), "the file is longer");
        let mut longer = image.clone();
        longer.push(0);
        assert!(!compare(&longer), "the file is shorter");
        assert!(!compare(&[]), "an empty image");
        fs::write(root.join("empty.bin"), b"").unwrap();
        let empty = directory
            .retain_regular_child(std::ffi::OsStr::new("empty.bin"))
            .unwrap();
        assert!(empty.matches_checked(&[], || Ok::<(), ()>(())).unwrap());
        assert!(!empty.matches_checked(b"x", || Ok::<(), ()>(())).unwrap());
        drop(empty);

        let mut checks = 0;
        let stopped = file.matches_checked(&image, || {
            checks += 1;
            if checks == 2 {
                Err("cancelled")
            } else {
                Ok(())
            }
        });
        assert!(
            matches!(stopped, Err(super::CheckedReadError::Stopped("cancelled"))),
            "{stopped:?}"
        );
        drop(file);
        drop(directory);
        fs::remove_dir_all(root).unwrap();
    }

    fn unique_temp_root(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "unica-filesystem-{name}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn identity_bound_regular_child_cleanup_preserves_same_name_replacement() {
        use crate::platform::filesystem::{
            create_new_regular_child, file_identity, open_directory_nofollow,
            remove_identity_bound_regular_child,
        };
        use std::ffi::OsStr;
        use std::io::Write;

        let root = unique_temp_root("identity-bound-file-cleanup");
        fs::create_dir_all(&root).unwrap();
        let parent = open_directory_nofollow(&root).unwrap();
        let name = OsStr::new("stage.bin");
        let route = root.join(name);
        let displaced = root.join("displaced.bin");
        let mut retained = create_new_regular_child(&parent, name).unwrap();
        retained.write_all(b"owned").unwrap();
        let expected = file_identity(&retained).unwrap();
        fs::rename(&route, &displaced).unwrap();
        fs::write(&route, b"decoy").unwrap();

        let error =
            remove_identity_bound_regular_child(&parent, name, expected, &retained).unwrap_err();

        assert!(error.to_string().contains("identity changed"), "{error}");
        assert_eq!(fs::read(&route).unwrap(), b"decoy");
        assert_eq!(fs::read(&displaced).unwrap(), b"owned");

        let removable_name = OsStr::new("removable.bin");
        let removable = root.join(removable_name);
        let mut removable_retained = create_new_regular_child(&parent, removable_name).unwrap();
        removable_retained.write_all(b"remove me").unwrap();
        let removable_identity = file_identity(&removable_retained).unwrap();
        remove_identity_bound_regular_child(
            &parent,
            removable_name,
            removable_identity,
            &removable_retained,
        )
        .unwrap();
        drop(removable_retained);
        assert!(!removable.exists());

        drop(retained);
        drop(parent);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn old_owner_cleanup_never_unlinks_successor_published_after_identity_check() {
        use crate::platform::filesystem::{
            create_new_regular_child, file_identity, open_directory_nofollow,
            remove_identity_bound_regular_child, set_before_identity_bound_cleanup_mutation_hook,
        };
        use std::ffi::OsStr;
        use std::io::Write;

        let root = unique_temp_root("identity-bound-file-cleanup-successor-race");
        fs::create_dir_all(&root).unwrap();
        let parent = open_directory_nofollow(&root).unwrap();
        let name = OsStr::new("record.json");
        let route = root.join(name);
        let displaced = root.join("old-owner.json");
        let mut retained = create_new_regular_child(&parent, name).unwrap();
        retained.write_all(b"old owner").unwrap();
        let expected = file_identity(&retained).unwrap();

        let route_for_hook = route.clone();
        let displaced_for_hook = displaced.clone();
        set_before_identity_bound_cleanup_mutation_hook(move || {
            fs::rename(&route_for_hook, &displaced_for_hook).unwrap();
            fs::write(&route_for_hook, b"successor").unwrap();
        });

        let error =
            remove_identity_bound_regular_child(&parent, name, expected, &retained).unwrap_err();

        assert!(error.to_string().contains("identity changed"), "{error}");
        assert_eq!(fs::read(&route).unwrap(), b"successor");
        assert_eq!(fs::read(&displaced).unwrap(), b"old owner");

        drop(retained);
        drop(parent);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn identity_bound_replace_stays_with_retained_parent_after_symlink_swap() {
        use crate::platform::filesystem::{
            create_new_regular_child, file_identity, open_directory_nofollow,
            replace_identity_bound_regular_child,
        };
        use std::ffi::OsStr;
        use std::io::Write;
        use std::os::unix::fs::symlink;

        let parent_path = unique_temp_root("identity-bound-replace-parent-swap");
        let root_path = parent_path.join("root");
        let retained_path = parent_path.join("retained");
        let attacker_path = parent_path.join("attacker");
        fs::create_dir_all(&root_path).unwrap();
        fs::create_dir(&attacker_path).unwrap();
        fs::write(root_path.join("record.json"), b"old").unwrap();
        fs::write(attacker_path.join("record.json"), b"attacker").unwrap();
        let root = open_directory_nofollow(&root_path).unwrap();
        let stage_name = OsStr::new("stage.tmp");
        let mut stage = create_new_regular_child(&root, stage_name).unwrap();
        stage.write_all(b"new").unwrap();
        stage.sync_all().unwrap();
        let identity = file_identity(&stage).unwrap();
        fs::rename(&root_path, &retained_path).unwrap();
        symlink(&attacker_path, &root_path).unwrap();

        replace_identity_bound_regular_child(
            &root,
            stage_name,
            identity,
            &stage,
            OsStr::new("record.json"),
        )
        .unwrap();

        assert_eq!(fs::read(retained_path.join("record.json")).unwrap(), b"new");
        assert_eq!(
            fs::read(attacker_path.join("record.json")).unwrap(),
            b"attacker"
        );
        drop(stage);
        drop(root);
        fs::remove_file(&root_path).unwrap();
        fs::remove_dir_all(parent_path).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn identity_only_cleanup_handle_allows_a_restrictive_hardlink_reader() {
        use crate::platform::filesystem::{
            create_new_regular_child, file_identity, open_directory_nofollow,
            retain_regular_child_for_cleanup,
        };
        use std::ffi::OsStr;
        use std::io::{Read, Write};
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

        let root = unique_temp_root("identity-only-cleanup-handle");
        fs::create_dir_all(&root).unwrap();
        let parent = open_directory_nofollow(&root).unwrap();
        let stage_name = OsStr::new("stage.bin");
        let stage = root.join(stage_name);
        let target = root.join("target.bin");
        let mut creation = create_new_regular_child(&parent, stage_name).unwrap();
        creation.write_all(b"published bytes").unwrap();
        let identity = file_identity(&creation).unwrap();
        let retained = retain_regular_child_for_cleanup(&parent, stage_name, identity).unwrap();
        drop(creation);
        fs::hard_link(&stage, &target).unwrap();

        let mut reader = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&target)
            .expect("identity-only cleanup handle must not require write/delete sharing");
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"published bytes");

        drop(reader);
        drop(retained);
        drop(parent);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn retained_cleanup_child_blocks_windows_parent_route_displacement() {
        use crate::platform::filesystem::{
            create_new_regular_child, file_identity, open_directory_nofollow,
            retain_regular_child_for_cleanup,
        };
        use std::ffi::OsStr;
        use std::io::Write;

        let root = unique_temp_root("retained-cleanup-parent-route");
        let active = root.join("active");
        let displaced = root.join("displaced");
        fs::create_dir_all(&active).unwrap();
        let parent = open_directory_nofollow(&active).unwrap();
        let stage_name = OsStr::new("stage.bin");
        let stage = active.join(stage_name);
        let mut creation = create_new_regular_child(&parent, stage_name).unwrap();
        creation.write_all(b"owned stage").unwrap();
        let identity = file_identity(&creation).unwrap();
        let retained = retain_regular_child_for_cleanup(&parent, stage_name, identity).unwrap();
        drop(creation);

        let error = fs::rename(&active, &displaced)
            .expect_err("Windows must not reroute a parent with a retained cleanup child");

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert_eq!(fs::read(&stage).unwrap(), b"owned stage");
        assert!(!displaced.exists());

        drop(retained);
        drop(parent);
        fs::rename(&active, &displaced)
            .expect("the route must become movable after cleanup anchors are released");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn retained_parent_creation_cannot_be_redirected_to_a_replacement_route() {
        use crate::platform::filesystem::{
            create_new_directory_child, create_new_regular_child, open_directory_nofollow,
        };
        use std::ffi::OsStr;
        use std::io::Write;

        let root = unique_temp_root("retained-parent-create");
        let active = root.join("active");
        let displaced = root.join("displaced");
        fs::create_dir_all(&active).unwrap();
        let parent = open_directory_nofollow(&active).unwrap();
        fs::rename(&active, &displaced).unwrap();
        fs::create_dir(&active).unwrap();
        fs::write(active.join("stage.bin"), b"same-name file decoy").unwrap();
        fs::create_dir(active.join("recovery")).unwrap();

        let mut created_file = create_new_regular_child(&parent, OsStr::new("stage.bin")).unwrap();
        created_file.write_all(b"owned stage").unwrap();
        let created_directory =
            create_new_directory_child(&parent, OsStr::new("recovery")).unwrap();

        assert_eq!(
            fs::read(active.join("stage.bin")).unwrap(),
            b"same-name file decoy"
        );
        assert_eq!(
            fs::read(displaced.join("stage.bin")).unwrap(),
            b"owned stage"
        );
        assert!(active.join("recovery").is_dir());
        assert!(displaced.join("recovery").is_dir());

        drop(created_directory);
        drop(created_file);
        drop(parent);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn identity_bound_empty_directory_cleanup_preserves_same_name_replacement() {
        use crate::platform::filesystem::{
            create_new_directory_child, file_identity, open_directory_nofollow,
            remove_identity_bound_empty_directory_child,
        };
        use std::ffi::OsStr;

        let root = unique_temp_root("identity-bound-directory-cleanup");
        fs::create_dir_all(&root).unwrap();
        let parent = open_directory_nofollow(&root).unwrap();
        let name = OsStr::new("recovery");
        let route = root.join(name);
        let displaced = root.join("displaced-recovery");
        let retained = create_new_directory_child(&parent, name).unwrap();
        let expected = file_identity(&retained).unwrap();
        fs::rename(&route, &displaced).unwrap();
        fs::create_dir(&route).unwrap();

        let error = remove_identity_bound_empty_directory_child(&parent, name, expected, &retained)
            .unwrap_err();

        assert!(error.to_string().contains("identity changed"), "{error}");
        assert!(route.is_dir());
        assert!(displaced.is_dir());

        let removable_name = OsStr::new("removable-recovery");
        let removable = root.join(removable_name);
        let removable_retained = create_new_directory_child(&parent, removable_name).unwrap();
        let removable_identity = file_identity(&removable_retained).unwrap();
        remove_identity_bound_empty_directory_child(
            &parent,
            removable_name,
            removable_identity,
            &removable_retained,
        )
        .unwrap();
        drop(removable_retained);
        assert!(!removable.exists());

        drop(retained);
        drop(parent);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    mod unix_runtime_directory {
        use super::{fs, unique_temp_root};
        use crate::platform::filesystem::ensure_short_private_runtime_dir_unix;
        use std::io;
        use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

        fn fixture(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
            let root = unique_temp_root(name);
            fs::create_dir_all(&root).unwrap();
            let runtime = root.join("runtime");
            (root, runtime)
        }

        fn effective_uid() -> libc::uid_t {
            // SAFETY: `geteuid` has no preconditions and only reads the
            // effective UID of this process.
            unsafe { libc::geteuid() }
        }

        #[test]
        fn creates_owner_only_runtime_directory() {
            let (root, runtime) = fixture("short-runtime-create");

            let actual = ensure_short_private_runtime_dir_unix(&runtime, effective_uid()).unwrap();
            let metadata = fs::symlink_metadata(&runtime).unwrap();

            assert_eq!(actual, runtime);
            assert!(metadata.is_dir());
            assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn rejects_symlink_at_runtime_path() {
            let (root, runtime) = fixture("short-runtime-symlink");
            let target = root.join("target");
            fs::create_dir(&target).unwrap();
            symlink(&target, &runtime).unwrap();

            let error =
                ensure_short_private_runtime_dir_unix(&runtime, effective_uid()).unwrap_err();

            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn rejects_regular_file_at_runtime_path() {
            let (root, runtime) = fixture("short-runtime-file");
            fs::write(&runtime, b"not a directory").unwrap();

            let error =
                ensure_short_private_runtime_dir_unix(&runtime, effective_uid()).unwrap_err();

            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn rejects_runtime_directory_owned_by_another_uid() {
            let (root, runtime) = fixture("short-runtime-owner");
            fs::create_dir(&runtime).unwrap();
            fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
            let actual_uid = fs::symlink_metadata(&runtime).unwrap().uid();

            let error = ensure_short_private_runtime_dir_unix(&runtime, actual_uid.wrapping_add(1))
                .unwrap_err();

            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn rejects_runtime_directory_with_non_private_mode() {
            let (root, runtime) = fixture("short-runtime-mode");
            fs::create_dir(&runtime).unwrap();
            fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755)).unwrap();

            let error =
                ensure_short_private_runtime_dir_unix(&runtime, effective_uid()).unwrap_err();

            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            fs::remove_dir_all(root).unwrap();
        }
    }

    fn windows_api_path_text(path: &str, absolute: bool) -> String {
        let mut encoded = windows_api_path_from_utf16(path.encode_utf16().collect(), absolute);
        assert_eq!(encoded.pop(), Some(0));
        String::from_utf16(&encoded).unwrap()
    }

    #[test]
    fn windows_api_paths_use_extended_prefixes_without_lossy_text_conversion() {
        assert_eq!(
            windows_api_path_text(r"C:/deep/source.xml", true),
            r"\\?\C:\deep\source.xml"
        );
        assert_eq!(
            windows_api_path_text(r"\\server\share/deep/source.xml", true),
            r"\\?\UNC\server\share\deep\source.xml"
        );
        assert_eq!(
            windows_api_path_text(r"\\?\C:\deep\source.xml", true),
            r"\\?\C:\deep\source.xml"
        );
        assert_eq!(
            windows_api_path_text(r"relative/source.xml", false),
            r"relative/source.xml"
        );
    }

    #[test]
    fn no_clobber_install_never_replaces_an_existing_target() {
        use super::install_file_no_clobber;

        let root = unique_temp_root("no-clobber-install");
        fs::create_dir_all(&root).unwrap();
        let staged = root.join("staged");
        let target = root.join("target");
        fs::write(&staged, b"replacement").unwrap();
        fs::write(&target, b"original").unwrap();

        let error = install_file_no_clobber(&staged, &target).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&staged).unwrap(), b"replacement");
        assert_eq!(fs::read(&target).unwrap(), b"original");

        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn hard_link_count_observes_a_second_name() {
        use super::hard_link_count;

        let root = unique_temp_root("hard-link-count");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("target");
        let alias = root.join("alias");
        fs::write(&target, b"content").unwrap();
        fs::hard_link(&target, &alias).unwrap();

        let target_file = fs::File::open(&target).unwrap();

        assert_eq!(hard_link_count(&target_file).unwrap(), 2);

        drop(target_file);
        fs::remove_dir_all(root).unwrap();
    }

    /// A retained-apply cleanup may run while another owner (a
    /// pending saved plan, a reader) still holds the file or directory. Its
    /// name must leave the parent at once; on Windows a delete-pending name
    /// stayed until the daemon exited and could not be opened by anyone.
    #[cfg(any(unix, windows))]
    #[test]
    fn retained_apply_cleanup_leaves_no_name_while_another_handle_is_open() {
        use super::{RetainedChildCapability, RetainedDirectoryCapability};
        use std::ffi::OsStr;
        use std::io::Read;

        let root = unique_temp_root("retained-apply-cleanup-open-handle");
        fs::create_dir_all(root.join("Created")).unwrap();
        fs::write(root.join(".unica-apply-recovery"), b"preimage").unwrap();
        let canonical = fs::canonicalize(&root).unwrap();
        let parent = RetainedDirectoryCapability::open(&canonical).unwrap();
        let Ok(RetainedChildCapability::RegularFile(recovery)) =
            parent.retain_immediate_child_nofollow(OsStr::new(".unica-apply-recovery"))
        else {
            panic!("fixture recovery file must be a regular child");
        };
        let Ok(RetainedChildCapability::Directory(created)) =
            parent.retain_immediate_child_nofollow(OsStr::new("Created"))
        else {
            panic!("fixture directory must be a directory child");
        };
        let mut other_file = fs::File::open(canonical.join(".unica-apply-recovery")).unwrap();
        let other_directory =
            RetainedDirectoryCapability::open(&canonical.join("Created")).unwrap();

        recovery
            .remove_named_identity_relative_for_retained_apply(OsStr::new(
                ".unica-apply-quarantine",
            ))
            .unwrap();
        created
            .remove_empty_named_identity_relative_for_retained_apply(OsStr::new(
                ".unica-apply-dir-cleanup-quarantine",
            ))
            .unwrap();

        let names = fs::read_dir(&canonical)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert!(
            names.is_empty(),
            "cleanup left names while other handles stay open: {names:?}"
        );
        let mut bytes = Vec::new();
        other_file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"preimage", "the other owner keeps its open data");

        drop(other_file);
        drop(other_directory);
        drop(recovery);
        drop(created);
        drop(parent);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn portable_permissions_round_trip_mode_0600() {
        use super::{portable_permissions, restrict_stage_to_owner};
        use std::os::unix::fs::PermissionsExt;

        let root = unique_temp_root("portable-permissions");
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source");
        let staged = root.join("staged");
        fs::write(&source, b"source").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
        let expected = portable_permissions(&fs::metadata(&source).unwrap());
        let staged_file = fs::File::create(&staged).unwrap();

        assert!(!expected.readonly());
        restrict_stage_to_owner(&staged_file).unwrap();
        expected.apply_to(&staged_file).unwrap();
        let staged_metadata = staged_file.metadata().unwrap();

        assert!(expected.matches(&staged_metadata));
        assert_eq!(staged_metadata.permissions().mode() & 0o7777, 0o600);

        drop(staged_file);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn retained_directory_enumeration_applies_cap_and_checkpoint_incrementally() {
        use super::{open_directory_nofollow, read_directory_names_bounded};

        let root = unique_temp_root("bounded-retained-enumeration");
        fs::create_dir_all(&root).unwrap();
        for index in 0..64 {
            fs::write(root.join(format!("{index:02}.xml")), b"x").unwrap();
        }
        let directory = open_directory_nofollow(&root).unwrap();

        let capped = read_directory_names_bounded(&directory, 3, || Ok(()));
        assert_eq!(capped.unwrap_err().kind(), io::ErrorKind::FileTooLarge);

        let checkpoints = std::cell::Cell::new(0usize);
        let cancelled = read_directory_names_bounded(&directory, 64, || {
            let next = checkpoints.get() + 1;
            checkpoints.set(next);
            if next == 5 {
                Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
            } else {
                Ok(())
            }
        });
        assert_eq!(cancelled.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(checkpoints.get(), 5);

        drop(directory);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn secure_tree_typed_reopen_provides_directory_listing_and_file_bytes() {
        use super::{
            open_any_child_nofollow, open_child_for_secure_tree_use, open_directory_nofollow,
            read_directory_names_bounded, OpenedChildKind,
        };
        use std::io::Read;

        let root = unique_temp_root("secure-tree-typed-reopen");
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("nested/inside.xml"), b"inside").unwrap();
        fs::write(root.join("payload.xml"), b"payload").unwrap();
        let directory = open_directory_nofollow(&root).unwrap();

        let (nested_anchor, nested_kind) =
            open_any_child_nofollow(&directory, std::ffi::OsStr::new("nested")).unwrap();
        assert_eq!(nested_kind, OpenedChildKind::Directory);
        let nested = open_child_for_secure_tree_use(
            &directory,
            std::ffi::OsStr::new("nested"),
            nested_anchor,
            nested_kind,
        )
        .unwrap();
        assert_eq!(
            read_directory_names_bounded(&nested, 2, || Ok(())).unwrap(),
            [std::ffi::OsString::from("inside.xml")]
        );

        let (file_anchor, file_kind) =
            open_any_child_nofollow(&directory, std::ffi::OsStr::new("payload.xml")).unwrap();
        assert_eq!(file_kind, OpenedChildKind::RegularFile);
        let mut file = open_child_for_secure_tree_use(
            &directory,
            std::ffi::OsStr::new("payload.xml"),
            file_anchor,
            file_kind,
        )
        .unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"payload");

        drop(file);
        drop(nested);
        drop(directory);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn portable_permissions_restore_mode_after_stage_restriction() {
        use super::{portable_permissions, restrict_stage_to_owner};
        use std::os::unix::fs::PermissionsExt;

        let root = unique_temp_root("portable-permissions-restore");
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source");
        let staged = root.join("staged");
        fs::write(&source, b"source").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o640)).unwrap();
        let expected = portable_permissions(&fs::metadata(&source).unwrap());
        let staged_file = fs::File::create(&staged).unwrap();

        restrict_stage_to_owner(&staged_file).unwrap();
        assert_eq!(
            staged_file.metadata().unwrap().permissions().mode() & 0o7777,
            0o600
        );

        expected.apply_to(&staged_file).unwrap();
        let staged_metadata = staged_file.metadata().unwrap();

        assert!(expected.matches(&staged_metadata));
        assert_eq!(staged_metadata.permissions().mode() & 0o7777, 0o640);

        drop(staged_file);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lock_identity_follows_host_case_policy() {
        let identity = path_lock_identity_text("/Workspace/Configuration.xml");
        if cfg!(any(windows, target_os = "macos")) {
            assert_eq!(identity, "/workspace/configuration.xml");
        } else {
            assert_eq!(identity, "/Workspace/Configuration.xml");
        }
    }

    #[test]
    fn provider_state_identity_preserves_case_except_on_windows() {
        let identity = provider_state_path_identity(Path::new("/Workspace/Configuration.xml"));
        if cfg!(windows) {
            assert_eq!(identity, b"/workspace/configuration.xml");
        } else {
            assert_eq!(identity, b"/Workspace/Configuration.xml");
        }
    }

    #[test]
    fn containment_prefix_follows_host_case_policy() {
        let matches = path_starts_with_host_root(
            Path::new("/WORKSPACE/src/Module.bsl"),
            Path::new("/workspace"),
        );
        if cfg!(windows) {
            assert!(matches);
        } else {
            assert!(!matches);
        }
    }

    /// rule: INV.SOURCE.WRITE-CONTAINMENT
    #[cfg(unix)]
    #[test]
    fn workspace_policy_rejects_lexically_external_symlink_into_workspace() {
        use crate::path_policy::WorkspacePathPolicy;
        use std::os::unix::fs::symlink;
        use unica_source_contract::workspace::WorkspaceContext;

        let temp = unique_temp_root("path-policy-inbound-link");
        let workspace = temp.join("workspace");
        let outside = temp.join("outside");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(workspace.join("Configuration.xml"), "<MetaDataObject/>").unwrap();
        symlink(&workspace, outside.join("workspace-alias")).unwrap();
        let context = WorkspaceContext {
            cwd: workspace.clone(),
            workspace_root: workspace.clone(),
            cache_root: workspace.join(".build").join("unica"),
            workspace_epoch: 1,
        };
        let policy = WorkspacePathPolicy::new(&context);

        let error = policy
            .resolve_write(outside.join("workspace-alias/Configuration.xml"))
            .unwrap_err();

        assert!(error.contains("outside workspace root"));
        fs::remove_dir_all(temp).unwrap();
    }

    /// rule: INV.SOURCE.WRITE-CONTAINMENT
    #[cfg(unix)]
    #[test]
    fn workspace_policy_rejects_lexically_internal_symlink_outside_workspace() {
        use crate::path_policy::WorkspacePathPolicy;
        use std::os::unix::fs::symlink;
        use unica_source_contract::workspace::WorkspaceContext;

        let temp = unique_temp_root("path-policy-outbound-link");
        let workspace = temp.join("workspace");
        let outside = temp.join("outside");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("Configuration.xml"), "<MetaDataObject/>").unwrap();
        symlink(&outside, workspace.join("outside-alias")).unwrap();
        let context = WorkspaceContext {
            cwd: workspace.clone(),
            workspace_root: workspace.clone(),
            cache_root: workspace.join(".build").join("unica"),
            workspace_epoch: 1,
        };
        let policy = WorkspacePathPolicy::new(&context);

        let error = policy
            .resolve_write(workspace.join("outside-alias/Configuration.xml"))
            .unwrap_err();

        assert!(error.contains("outside workspace root"));
        fs::remove_dir_all(temp).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn workspace_policy_accepts_normalized_child_of_verbatim_workspace_root() {
        use crate::path_policy::WorkspacePathPolicy;
        use crate::paths::normalize_path_identity;
        use unica_source_contract::workspace::WorkspaceContext;

        let regular_root = unique_temp_root("path-policy-verbatim");
        let child = regular_root.join("src/CommonModules/Example.xml");
        fs::create_dir_all(child.parent().unwrap()).unwrap();
        fs::write(&child, "<MetaDataObject/>").unwrap();
        let verbatim_root = PathBuf::from(format!(r"\\?\{}", regular_root.display()));
        let context = WorkspaceContext {
            cwd: verbatim_root.clone(),
            workspace_root: verbatim_root.clone(),
            cache_root: verbatim_root.join(".build").join("unica"),
            workspace_epoch: 1,
        };
        let policy = WorkspacePathPolicy::new(&context);
        let normalized_child = normalize_path_identity(&child).unwrap();

        assert_eq!(
            policy.resolve_write(normalized_child.clone()).unwrap(),
            normalized_child
        );

        fs::remove_dir_all(regular_root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn containment_prefix_follows_windows_case_policy() {
        assert!(path_starts_with_host_root(
            Path::new(r"C:\WORKSPACE\src\Module.bsl"),
            Path::new(r"c:\workspace")
        ));
    }

    #[cfg(windows)]
    #[test]
    fn secure_windows_directory_open_rejects_relative_path() {
        let error = super::open_absolute_directory_path_nofollow(Path::new("relative"))
            .expect_err("relative path must not be converted through the process cwd");

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("must be absolute"));
    }

    #[cfg(windows)]
    #[test]
    fn extended_length_unc_prefix_is_stripped_without_filesystem_access() {
        use std::path::PathBuf;

        let extended = PathBuf::from(r"\\?\UNC\server\share\source");

        assert_eq!(
            PathBuf::from(r"\\server\share\source"),
            strip_windows_extended_length_prefix(&extended)
        );
    }

    #[cfg(windows)]
    #[test]
    fn raw_windows_move_primitives_support_extended_length_paths() {
        use super::{rename_no_replace, replace_file_atomically};

        let base = unique_temp_root("long-moves");
        let mut root = base.clone();
        while root.display().to_string().len() < 270 {
            root.push("long-path-segment");
        }
        fs::create_dir_all(&root).unwrap();

        let replacement_stage = root.join("replacement-stage");
        let replacement_target = root.join("replacement-target");
        fs::write(&replacement_stage, b"replacement").unwrap();
        fs::write(&replacement_target, b"original").unwrap();
        replace_file_atomically(&replacement_stage, &replacement_target).unwrap();
        assert_eq!(fs::read(&replacement_target).unwrap(), b"replacement");
        assert!(!replacement_stage.exists());

        let move_source = root.join("move-source");
        let move_target = root.join("move-target");
        fs::write(&move_source, b"moved").unwrap();
        rename_no_replace(&move_source, &move_target).unwrap();
        assert_eq!(fs::read(&move_target).unwrap(), b"moved");
        assert!(!move_source.exists());

        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn extended_length_and_regular_paths_have_same_identity() {
        use crate::paths::normalize_path_identity;
        use std::path::PathBuf;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "unica-path-identity-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let regular = normalize_path_identity(&root).unwrap();
        let extended = PathBuf::from(format!(r"\\?\{}", root.display()));

        assert_eq!(regular, normalize_path_identity(&extended).unwrap());

        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn filesystem_case_policy_does_not_follow_a_linked_directory() {
        use std::os::unix::fs::symlink;

        let root = unique_temp_root("case-policy-linked-directory");
        let target = root.join("target");
        let linked = root.join("linked");
        fs::create_dir_all(&target).unwrap();
        symlink(&target, &linked).unwrap();

        let result = super::host_filesystem_case_sensitive(&linked);

        assert!(
            result.is_err(),
            "linked directory must fail closed: {result:?}"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn apple_caseless_child_identity_uses_the_filesystem_object() {
        let root = unique_temp_root("apple-caseless-child-identity");
        fs::create_dir_all(&root).unwrap();
        let root_identity = fs::canonicalize(&root).unwrap();
        if super::host_filesystem_case_sensitive(&root_identity).unwrap() {
            let _ = fs::remove_dir_all(root);
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::CaseInsensitiveFilesystem,
                "caseless child identity needs a case-insensitive volume",
            );
            return;
        }
        fs::create_dir(root_identity.join("ß")).unwrap();

        assert!(super::host_directory_child_names_equal(
            &root_identity,
            std::ffi::OsStr::new("ß"),
            std::ffi::OsStr::new("ẞ"),
            false,
        )
        .unwrap());

        let _ = fs::remove_dir_all(root);
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn apple_missing_unicode_alias_is_not_approximated_in_userspace() {
        let error = super::host_path_components_equal(
            std::ffi::OsStr::new("é"),
            std::ffi::OsStr::new("e\u{301}"),
            true,
        )
        .expect_err("a missing Apple path component has no proven host identity");

        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn linux_filesystem_case_policy_is_mount_aware_and_fails_closed() {
        const EXT4_SUPER_MAGIC: u64 = 0x0000_ef53;
        const XFS_SUPER_MAGIC: u64 = 0x5846_5342;
        const OVERLAYFS_SUPER_MAGIC: u64 = 0x794c_7630;
        const CIFS_SUPER_MAGIC: u64 = 0xff53_4d42;
        const FS_CASEFOLD_FL: u32 = 0x4000_0000;

        assert!(
            super::linux_filesystem_case_sensitive_from_metadata(EXT4_SUPER_MAGIC, Some(0),)
                .unwrap()
        );
        let casefold_error = super::linux_filesystem_case_sensitive_from_metadata(
            EXT4_SUPER_MAGIC,
            Some(FS_CASEFOLD_FL),
        )
        .expect_err("kernel Unicode casefold semantics must not be approximated");
        assert_eq!(casefold_error.kind(), io::ErrorKind::Unsupported);
        for filesystem_type in [
            XFS_SUPER_MAGIC,
            OVERLAYFS_SUPER_MAGIC,
            CIFS_SUPER_MAGIC,
            0x1234_5678,
        ] {
            let error = super::linux_filesystem_case_sensitive_from_metadata(filesystem_type, None)
                .expect_err("unproven Linux filesystem semantics must fail closed");
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        }
    }

    #[cfg(all(not(target_vendor = "apple"), not(windows)))]
    #[test]
    fn injected_case_insensitive_component_identity_collapses_final_sigma() {
        assert!(super::host_path_components_equal(
            std::ffi::OsStr::new("σ"),
            std::ffi::OsStr::new("ς"),
            false,
        )
        .unwrap());
        assert!(!super::host_path_components_equal(
            std::ffi::OsStr::new("ß"),
            std::ffi::OsStr::new("ss"),
            false,
        )
        .unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn windows_component_identity_uses_compare_string_ordinal() {
        assert!(!super::host_path_components_equal(
            std::ffi::OsStr::new("σ"),
            std::ffi::OsStr::new("ς"),
            false,
        )
        .unwrap());
        assert!(super::host_path_components_equal(
            std::ffi::OsStr::new("a"),
            std::ffi::OsStr::new("A"),
            false,
        )
        .unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn preserves_non_drive_verbatim_path_namespaces() {
        use crate::paths::normalize_path_identity;
        use std::path::PathBuf;

        let verbatim = PathBuf::from(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\source");

        assert_eq!(verbatim, normalize_path_identity(&verbatim).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn stable_path_identity_bytes_are_explicit_for_non_utf8_unix_paths() {
        use std::os::unix::ffi::OsStringExt;

        assert_eq!(
            stable_path_identity_bytes(Path::new("/workspace")).unwrap(),
            b"/workspace"
        );
        let path = PathBuf::from(std::ffi::OsString::from_vec(
            b"/workspace/source-\x80".to_vec(),
        ));
        let mut expected = b"\xffunica-path-unix-v1\0".to_vec();
        expected.extend_from_slice(b"/workspace/source-\x80");

        assert_eq!(stable_path_identity_bytes(&path).unwrap(), expected);
    }

    #[cfg(windows)]
    #[test]
    fn empty_owned_snapshot_preserves_bytes_and_rejects_unproven_lock_files() {
        use crate::platform::filesystem::file_identity;
        use crate::test_support::tree_snapshot_with_empty_owned_files;
        use fs2::FileExt;
        use std::collections::BTreeMap;
        use std::fs::File;
        use std::io::Write;
        use std::path::{Path, PathBuf};

        let root = tempfile::tempdir().unwrap();
        let mut owner = File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .open(root.path().join("owned.lock"))
            .unwrap();
        owner.lock_exclusive().unwrap();
        std::fs::write(root.path().join("record.json"), b"unchanged record").unwrap();
        let proofs =
            BTreeMap::from([(PathBuf::from("owned.lock"), file_identity(&owner).unwrap())]);
        let snapshot = tree_snapshot_with_empty_owned_files(root.path(), &proofs);
        assert_eq!(snapshot[Path::new("owned.lock")], b"");
        assert_eq!(snapshot[Path::new("record.json")], b"unchanged record");

        owner.write_all(b"unexpected bytes").unwrap();
        owner.flush().unwrap();
        assert!(
            std::panic::catch_unwind(|| tree_snapshot_with_empty_owned_files(root.path(), &proofs))
                .is_err()
        );
        owner.set_len(0).unwrap();

        let other = File::create(root.path().join("other.lock")).unwrap();
        let wrong = BTreeMap::from([(PathBuf::from("owned.lock"), file_identity(&other).unwrap())]);
        assert!(
            std::panic::catch_unwind(|| tree_snapshot_with_empty_owned_files(root.path(), &wrong))
                .is_err()
        );

        let unknown_path = root.path().join("unknown.lock");
        std::fs::write(&unknown_path, b"must still be read").unwrap();
        let unknown = File::options()
            .read(true)
            .write(true)
            .open(unknown_path)
            .unwrap();
        unknown.lock_exclusive().unwrap();
        assert!(
            std::panic::catch_unwind(|| tree_snapshot_with_empty_owned_files(root.path(), &proofs))
                .is_err()
        );
        unknown.unlock().unwrap();
        owner.unlock().unwrap();
    }
}

/// The same path as the host may hand it back from `canonicalize`: `\\?\` on
/// Windows, unchanged elsewhere.
#[cfg(any(test, feature = "test-support"))]
pub fn extended_length_spelling_for_test(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let plain = strip_windows_extended_length_prefix(path);
        PathBuf::from(format!(r"\\?\{}", plain.display()))
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// The same path in other letter case on a host whose path rules ignore it,
/// unchanged elsewhere.
#[cfg(any(test, feature = "test-support"))]
pub fn other_letter_case_for_test(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(path.display().to_string().to_uppercase())
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

#[cfg(test)]
mod host_path_comparison_tests {
    use super::{host_path_relative_to, same_host_path};
    use std::path::{Path, PathBuf};

    #[test]
    fn a_path_is_measured_from_a_root_by_whole_components() {
        let root = std::env::temp_dir().join("root");
        assert_eq!(
            host_path_relative_to(&root.join("a").join("b.bsl"), &root),
            Some(Path::new("a").join("b.bsl"))
        );
        assert_eq!(host_path_relative_to(&root, &root), Some(PathBuf::new()));
        assert_eq!(
            host_path_relative_to(&std::env::temp_dir().join("root-other"), &root),
            None
        );
        assert!(same_host_path(&root, &root));
        assert!(!same_host_path(&root.join("a"), &root));
        assert!(!same_host_path(&root, &root.join("a")));
    }

    #[test]
    fn a_remainder_that_climbs_is_not_below_the_root() {
        let root = std::env::temp_dir().join("root");
        assert_eq!(
            host_path_relative_to(&root.join("..").join("other"), &root),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_spelling_of_a_path_does_not_change_the_file_it_names() {
        assert_eq!(
            host_path_relative_to(
                Path::new(r"\\?\E:\Work\SRC\Absent\Module.bsl"),
                Path::new(r"e:\work\src")
            ),
            Some(PathBuf::from(r"Absent\Module.bsl"))
        );
        assert_eq!(
            host_path_relative_to(
                Path::new(r"E:\Work\src\Module.bsl"),
                Path::new(r"\\?\E:\Work\SRC")
            ),
            Some(PathBuf::from("Module.bsl"))
        );
        assert_eq!(
            host_path_relative_to(
                Path::new(r"\\?\UNC\server\share\src\Module.bsl"),
                Path::new(r"\\server\share\SRC")
            ),
            Some(PathBuf::from("Module.bsl"))
        );
        assert!(same_host_path(
            Path::new(r"\\?\E:\Work\Foo"),
            Path::new(r"e:\work\foo\")
        ));
        assert!(!same_host_path(
            Path::new(r"E:\Work\Foo"),
            Path::new(r"F:\Work\Foo")
        ));
    }

    #[cfg(not(windows))]
    #[test]
    fn letter_case_separates_paths_where_the_host_compares_it() {
        assert_eq!(
            host_path_relative_to(Path::new("/work/Foo/a"), Path::new("/work/foo")),
            None
        );
        assert!(!same_host_path(
            Path::new("/work/Foo"),
            Path::new("/work/foo")
        ));
    }
}

#[cfg(test)]
mod directory_stamp_tests {
    use crate::read::open_source_directory;
    use std::path::Path;

    #[cfg(windows)]
    #[test]
    fn retained_stamps_match_independent_queries_on_windows() {
        use super::{
            file_identity, file_stamp, windows_retained_stamp, OpenedChildKind,
            RetainedDirectoryCapability,
        };
        use std::{ffi::OsStr, fs};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dir = RetainedDirectoryCapability::open(&root).unwrap();
        let check = |file: &fs::File, kind| {
            let id = file_identity(file).unwrap();
            let stamp = windows_retained_stamp(file, id, kind).expect("single query");
            assert_eq!(stamp, file_stamp(file).unwrap());
        };
        let check_dir = || check(&dir.retained.directory, OpenedChildKind::Directory);
        check_dir();
        let path = root.join("Item.xml");
        fs::write(&path, b"").unwrap();
        let file = dir.retain_regular_child(OsStr::new("Item.xml")).unwrap();
        let check_file = || check(&file.file, OpenedChildKind::RegularFile);
        check_file();
        check_dir();
        fs::write(&path, b"abc").unwrap();
        check_file();
        let modified = file.file.metadata().unwrap().modified().unwrap();
        fs::write(&path, b"def").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        check_file();
        assert!(
            windows_retained_stamp(&file.file, file.identity, OpenedChildKind::Directory).is_none()
        );
        fs::rename(&path, root.join("Moved.xml")).unwrap();
        check_dir();
        assert!(file.validate_named_identity_relative().is_err());
    }

    #[cfg(windows)]
    #[test]
    fn retained_stamps_require_a_complete_observation() {
        use super::{stamp_from_network_info, FileIdentity, OpenedChildKind};
        use windows_sys::Wdk::Storage::FileSystem::FILE_NETWORK_OPEN_INFORMATION;
        let mut info = FILE_NETWORK_OPEN_INFORMATION {
            CreationTime: 0,
            LastAccessTime: 0,
            LastWriteTime: 133_000_000_000_000_000,
            ChangeTime: 133_000_000_000_000_001,
            AllocationSize: 4096,
            EndOfFile: 3,
            FileAttributes: 0,
        };
        let stamp = |info: &FILE_NETWORK_OPEN_INFORMATION, len| {
            stamp_from_network_info(
                info,
                len,
                FileIdentity::from_observation(1, 2),
                OpenedChildKind::RegularFile,
            )
        };
        let full = std::mem::size_of_val(&info);
        assert!(stamp(&info, full).is_some());
        assert!(stamp(&info, full - 1).is_none());
        info.EndOfFile = -1;
        assert!(stamp(&info, full).is_none());
        info.EndOfFile = 0;
        info.ChangeTime = 0;
        assert!(stamp(&info, full).is_none());
    }

    #[test]
    fn classified_children_keep_the_opened_identity_and_kind() {
        use super::{
            file_identity, open_classified_child, OpenedChildKind, RetainedDirectoryCapability,
        };
        use std::{ffi::OsStr, fs};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dir = RetainedDirectoryCapability::open(&root).unwrap();
        fs::create_dir(root.join("Forms")).unwrap();
        fs::write(root.join("Item.xml"), b"one").unwrap();
        for (name, kind) in [
            ("Forms", OpenedChildKind::Directory),
            ("Item.xml", OpenedChildKind::RegularFile),
        ] {
            let name = OsStr::new(name);
            let child = open_classified_child(&dir.retained.directory, name).unwrap();
            assert_eq!(child.kind, kind);
            assert_eq!(child.identity, file_identity(&child.file).unwrap());
            let retained = match dir.retain_immediate_child_nofollow(name).unwrap() {
                super::RetainedChildCapability::Directory(folder) => folder.identity(),
                super::RetainedChildCapability::RegularFile(file) => file.identity(),
                other => panic!("unexpected child: {other:?}"),
            };
            assert_eq!(retained, child.identity);
        }
        dir.check_directory_child(OsStr::new("Forms")).unwrap();
        assert!(dir.check_directory_child(OsStr::new("Item.xml")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn identified_regular_child_rejects_fifo_directory_and_link() {
        use super::{open_identified_regular_child, RetainedDirectoryCapability};
        use std::{
            ffi::{CString, OsStr},
            fs, io,
            os::unix::ffi::OsStrExt,
        };

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dir = RetainedDirectoryCapability::open(&root).unwrap();
        let parent = &dir.retained.directory;
        let fifo = CString::new(root.join("Pipe.xml").as_os_str().as_bytes()).unwrap();
        // SAFETY: fifo is a live NUL-terminated path in this test directory.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        fs::create_dir(root.join("Folder.xml")).unwrap();
        for name in ["Folder.xml", "Pipe.xml"] {
            assert_eq!(
                open_identified_regular_child(parent, OsStr::new(name))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
        fs::write(root.join("Item.xml"), b"one").unwrap();
        std::os::unix::fs::symlink("Item.xml", root.join("Link.xml")).unwrap();
        assert!(open_identified_regular_child(parent, OsStr::new("Link.xml")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn checked_directory_falls_back_only_for_unsupported_information() {
        use super::{validate_checked_directory, RetainedDirectoryCapability};
        use std::io;
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_NOT_SUPPORTED};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        };

        let temp = tempfile::tempdir().unwrap();
        let dir = RetainedDirectoryCapability::open(&temp.path().canonicalize().unwrap()).unwrap();
        let handle = &dir.retained.directory;
        let error = |code: u32| Err(io::Error::from_raw_os_error(code as i32));
        validate_checked_directory(handle, error(ERROR_NOT_SUPPORTED)).unwrap();
        assert_eq!(
            validate_checked_directory(handle, error(ERROR_ACCESS_DENIED))
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(validate_checked_directory(
            handle,
            Ok(FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
        )
        .is_err());
    }

    #[cfg(windows)]
    #[test]
    fn retained_child_rejects_replacement_between_classification_and_open() {
        use super::{
            open_classified_child, open_identified_child_for_secure_tree_use,
            RetainedDirectoryCapability,
        };
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dir = RetainedDirectoryCapability::open(&root).unwrap();
        let parent = &dir.retained.directory;
        for entry in ["Forms", "Item.xml"] {
            let name = std::ffi::OsStr::new(entry);
            let path = root.join(name);
            let create = || {
                if entry == "Forms" {
                    std::fs::create_dir(&path).unwrap();
                } else {
                    std::fs::write(&path, b"one").unwrap();
                }
            };
            create();
            let anchor = open_classified_child(parent, name).unwrap();
            std::fs::rename(&path, root.join(format!("old-{entry}"))).unwrap();
            create();
            let error =
                open_identified_child_for_secure_tree_use(parent, name, anchor).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::Other);
            assert!(error.to_string().contains("identity differs"), "{error}");
        }
    }

    #[test]
    fn retained_stamps_track_content_and_still_refuse_a_replaced_name() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("Item.xml");
        std::fs::write(&path, b"one").unwrap();
        let dir = open_source_directory(&root).unwrap();
        let file = dir
            .retain_regular_child(std::ffi::OsStr::new("Item.xml"))
            .unwrap();
        let opened = || file.try_clone_file().unwrap().stamp().unwrap();
        let initial = file.stamp().unwrap();
        assert_eq!(initial, opened());
        std::fs::write(&path, b"two").unwrap();
        // Force a distinct modification time even on low resolution filesystems.
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000))
            .unwrap();
        let same_length = file.stamp().unwrap();
        assert_ne!(same_length, initial);
        assert_eq!(same_length, opened());
        std::fs::write(&path, b"changed").unwrap();
        assert_ne!(file.stamp().unwrap(), same_length);
        assert_eq!(file.stamp().unwrap(), opened());
        let replacement = root.join("new.xml");
        std::fs::write(&replacement, b"changed").unwrap();
        std::fs::rename(replacement, &path).unwrap();
        assert!(file.validate_named_identity_relative().is_err());
        let new = dir
            .retain_regular_child(std::ffi::OsStr::new("Item.xml"))
            .unwrap();
        assert_ne!(file.identity(), new.identity());
        assert_eq!(
            new.stamp().unwrap(),
            dir.relative_file_stamp(Path::new("Item.xml"))
                .unwrap()
                .unwrap()
        );
        let retained = super::RetainedDirectoryCapability::open(&root).unwrap();
        assert_eq!(
            dir.directory_stamp().unwrap(),
            super::file_stamp(&retained.try_clone_directory().unwrap()).unwrap()
        );
    }

    /// Selecting descriptor names preserves each file's physical stamp and
    /// still excludes links and directories even when they have that suffix.
    /// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
    #[cfg(unix)]
    #[test]
    fn selected_directory_stamps_keep_regular_file_identity_and_extension() {
        let directory = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(directory.path()).unwrap();
        std::fs::create_dir_all(root.join("CommonModules/Directory.xml")).unwrap();
        std::fs::write(root.join("CommonModules/First.xml"), b"descriptor").unwrap();
        std::fs::write(root.join("CommonModules/Other.bsl"), b"unselected").unwrap();
        std::os::unix::fs::symlink(
            root.join("CommonModules/First.xml"),
            root.join("CommonModules/Linked.xml"),
        )
        .unwrap();
        let source = open_source_directory(&root).unwrap();
        let stamps = source
            .relative_directory_file_stamps_with_extension(
                Path::new("CommonModules"),
                std::ffi::OsStr::new("xml"),
            )
            .unwrap()
            .unwrap();
        assert_eq!(stamps.len(), 1);
        assert_eq!(stamps[0].0, "First.xml");
        assert_eq!(
            Some(stamps[0].1),
            source
                .relative_file_stamp(Path::new("CommonModules/First.xml"))
                .unwrap()
        );
        assert!(source
            .relative_directory_file_stamps_with_extension(
                Path::new("Absent"),
                std::ffi::OsStr::new("xml")
            )
            .unwrap()
            .is_none());
        std::fs::create_dir(root.join("Empty")).unwrap();
        std::fs::write(root.join("Empty/Other.bsl"), b"unselected").unwrap();
        assert!(source
            .relative_directory_file_stamps_with_extension(
                Path::new("Empty"),
                std::ffi::OsStr::new("xml")
            )
            .unwrap()
            .unwrap()
            .is_empty());
    }

    /// On Unix one pass over a directory gives each regular file the stamp
    /// its own open gives, so retained proofs compare equal whichever way the
    /// stamp was taken; links, directories and an absent directory are left
    /// out.
    /// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
    #[cfg(unix)]
    #[test]
    fn directory_stamps_equal_the_stamps_of_opened_files() {
        let directory = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(directory.path()).unwrap();
        std::fs::create_dir_all(root.join("CommonModules/Nested")).unwrap();
        std::fs::write(root.join("CommonModules/First.xml"), b"first").unwrap();
        std::fs::write(root.join("CommonModules/Second.xml"), b"second, longer").unwrap();
        std::os::unix::fs::symlink(
            root.join("CommonModules/First.xml"),
            root.join("CommonModules/Linked.xml"),
        )
        .unwrap();
        let source = open_source_directory(&root).unwrap();

        let mut stamps = source
            .relative_directory_file_stamps(Path::new("CommonModules"))
            .unwrap()
            .expect("an existing directory is listed");
        stamps.sort_by(|left, right| left.0.cmp(&right.0));
        let names = stamps
            .iter()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(names, ["First.xml", "Second.xml"]);
        for (name, stamp) in &stamps {
            let opened = source
                .relative_file_stamp(&Path::new("CommonModules").join(name))
                .unwrap()
                .unwrap();
            assert_eq!(*stamp, opened, "{name:?}");
        }
        assert!(source
            .relative_directory_file_stamps(Path::new("Absent"))
            .unwrap()
            .is_none());
    }

    /// A Windows directory entry need not carry the file's own length and
    /// times, so the port takes no stamps from it: every stamp comes from the
    /// opened file.
    /// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
    #[cfg(not(unix))]
    #[test]
    fn directory_stamps_are_not_taken_from_directory_entries() {
        let directory = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(directory.path()).unwrap();
        std::fs::create_dir_all(root.join("CommonModules")).unwrap();
        std::fs::write(root.join("CommonModules/First.xml"), b"first").unwrap();
        let source = open_source_directory(&root).unwrap();
        assert!(source
            .relative_directory_file_stamps(Path::new("CommonModules"))
            .unwrap()
            .is_none());
    }
}

#[cfg(all(windows, target_pointer_width = "64"))]
#[path = "name_reader.rs"]
mod name_reader;
impl RetainedDirectoryCapability {
    pub(crate) fn name_search_view(&self) -> Option<unica_source_contract::read::SourceDirectory> {
        #[cfg(all(windows, target_pointer_width = "64"))]
        if name_reader::supported(self) {
            return Some(unica_source_contract::read::SourceDirectory::from_port(
                name_reader::View::root(self),
            ));
        }
        None
    }
}
