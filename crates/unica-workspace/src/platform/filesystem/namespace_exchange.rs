//! Exchange two existing names in one retained directory with a single syscall.
use std::ffi::OsStr;
use std::fs::File;
use std::io;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FAIL_NEXT_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(any(test, feature = "test-support"))]
pub fn fail_next_directory_exchange_sync() {
    FAIL_NEXT_SYNC.with(|fault| fault.set(true));
}

pub(crate) fn flush(parent: &super::RetainedDirectoryCapability) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    if FAIL_NEXT_SYNC.with(|fault| fault.replace(false)) {
        return Err(io::Error::other(
            "injected post-exchange directory sync failure",
        ));
    }
    super::execution_store::flush_directory(parent)
}

pub fn check_directory_file_exchange_support() -> io::Result<()> {
    if cfg!(any(target_os = "linux", target_os = "macos")) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "durable directory/file exchange is unavailable on this host",
        ))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn verify_parent(parent: &File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let metadata = parent.metadata()?;
    // SAFETY: geteuid only observes the caller's identity.
    let uid = unsafe { libc::geteuid() };
    // Legacy creates the provider root under the user's umask. Read and
    // traversal of it do not grant authority to replace its child names.
    if metadata.uid() != uid || metadata.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "legacy namespace parent must be owned by the current user and only writable by its owner",
        ));
    }
    #[cfg(target_os = "macos")]
    super::macos_acl::verify_owner_only_acl(parent, uid)?;
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn verify_parent(_parent: &File) -> io::Result<()> {
    check_directory_file_exchange_support()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn exchange(parent: &File, directory: &OsStr, file: &OsStr) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let directory = super::unix_child_name(directory)?;
    let file = super::unix_child_name(file)?;
    let fd = parent.as_raw_fd();
    #[cfg(target_os = "linux")]
    // SAFETY: fd and both NUL-terminated immediate names remain valid during
    // the syscall. An unsupported filesystem refuses the exchange.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            fd,
            directory.as_ptr(),
            fd,
            file.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    #[cfg(target_os = "macos")]
    // SAFETY: same retained parent and live C strings, with RENAME_SWAP
    // requiring the filesystem to exchange both entries atomically.
    let result =
        unsafe { libc::renameatx_np(fd, directory.as_ptr(), fd, file.as_ptr(), libc::RENAME_SWAP) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn exchange(_parent: &File, _directory: &OsStr, _file: &OsStr) -> io::Result<()> {
    check_directory_file_exchange_support()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_legacy_parent_may_be_readable_but_only_its_owner_may_change_entries() {
        use std::os::unix::fs::PermissionsExt;
        let temporary = tempfile::tempdir().unwrap();
        let parent = File::open(temporary.path()).unwrap();
        parent
            .set_permissions(std::fs::Permissions::from_mode(0o755))
            .unwrap();
        verify_parent(&parent).unwrap();
        for writable in [0o775, 0o757] {
            parent
                .set_permissions(std::fs::Permissions::from_mode(writable))
                .unwrap();
            assert_eq!(
                verify_parent(&parent).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
    }

    /// rule: INV.PKG.RETAINED-HISTORY-READER
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_populated_directory_and_file_swap_without_an_absent_name() {
        use std::ffi::OsStr;
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        std::fs::create_dir(root.join("source")).unwrap();
        std::fs::write(root.join("source/result"), b"original").unwrap();
        std::fs::write(root.join("refusal"), b"sealed").unwrap();
        let parent = File::open(root).unwrap();
        let source =
            super::super::open_directory_child_nofollow(&parent, OsStr::new("source")).unwrap();
        let source_identity = super::super::file_identity(&source).unwrap();
        check_directory_file_exchange_support().unwrap();
        exchange(&parent, OsStr::new("source"), OsStr::new("refusal")).unwrap();
        parent.sync_all().unwrap();
        assert_eq!(std::fs::read(root.join("source")).unwrap(), b"sealed");
        assert_eq!(
            std::fs::read(root.join("refusal/result")).unwrap(),
            b"original"
        );
        let displaced =
            super::super::open_directory_child_nofollow(&parent, OsStr::new("refusal")).unwrap();
        assert_eq!(
            super::super::file_identity(&displaced).unwrap(),
            source_identity
        );
    }

    /// rule: INV.PKG.RETAINED-HISTORY-READER
    #[cfg(windows)]
    #[test]
    fn directory_file_exchange_is_unavailable_on_windows() {
        assert_eq!(
            check_directory_file_exchange_support().unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }
}
