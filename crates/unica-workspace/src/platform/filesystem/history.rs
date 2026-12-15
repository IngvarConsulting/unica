//! Physical namespace operations for read-only retained history.
//! The archive owner chooses the corresponding publication order.
#[cfg(not(windows))]
use std::fs::File;
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryNamespaceFence {
    ExchangeNames,
    InPlaceAcl,
}

#[cfg(windows)]
pub(crate) fn namespace_fence() -> io::Result<HistoryNamespaceFence> {
    Ok(HistoryNamespaceFence::InPlaceAcl)
}

#[cfg(not(windows))]
pub(crate) fn namespace_fence() -> io::Result<HistoryNamespaceFence> {
    super::namespace_exchange::check_directory_file_exchange_support()?;
    Ok(HistoryNamespaceFence::ExchangeNames)
}

#[cfg(windows)]
pub(crate) use super::execution_store::open_existing_lock;
#[cfg(all(windows, any(test, feature = "test-support")))]
pub(crate) use super::windows_history::{
    disable_restore_privilege_in_test_process, restore_fixture,
};
#[cfg(windows)]
pub(crate) use super::windows_history::{
    flush_regular, observe, resume, seal, verify_fence_privileges, verify_namespace_parent,
    verify_parent_delete_fence,
};

#[cfg(not(windows))]
mod unavailable {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io;
    use std::path::Path;

    use super::super::FileIdentity;

    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "in-place history sealing is unavailable on this host",
        )
    }

    pub(crate) fn verify_namespace_parent(_directory: &File) -> io::Result<()> {
        Err(unsupported())
    }

    pub(crate) fn verify_fence_privileges() -> io::Result<()> {
        Err(unsupported())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn disable_restore_privilege_in_test_process() -> io::Result<()> {
        Ok(())
    }

    pub(crate) fn verify_parent_delete_fence(parent: &File) -> io::Result<()> {
        verify_namespace_parent(parent)
    }

    pub(crate) fn open_existing_lock(_parent: &File, _name: &OsStr) -> io::Result<File> {
        Err(unsupported())
    }

    pub(crate) fn observe(_parent: &File, _name: &OsStr) -> io::Result<(FileIdentity, bool)> {
        Err(unsupported())
    }

    pub(crate) fn seal(
        _parent: &File,
        _path: &Path,
        _name: &OsStr,
        _identity: FileIdentity,
    ) -> io::Result<()> {
        Err(unsupported())
    }

    pub(crate) fn resume(
        parent: &File,
        path: &Path,
        name: &OsStr,
        identity: FileIdentity,
    ) -> io::Result<()> {
        seal(parent, path, name, identity)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn restore_fixture(
        _parent: &File,
        _name: &OsStr,
        _identity: FileIdentity,
    ) -> io::Result<()> {
        Err(unsupported())
    }
}

#[cfg(all(not(windows), any(test, feature = "test-support")))]
pub(crate) use unavailable::{disable_restore_privilege_in_test_process, restore_fixture};
#[cfg(not(windows))]
pub(crate) use unavailable::{
    observe, open_existing_lock, resume, seal, verify_fence_privileges, verify_namespace_parent,
    verify_parent_delete_fence,
};

#[cfg(not(windows))]
pub(crate) fn flush_regular(file: &File) -> io::Result<()> {
    file.sync_all()
}
