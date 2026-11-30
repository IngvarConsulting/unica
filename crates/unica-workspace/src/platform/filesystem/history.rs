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
pub(crate) use super::windows_history::restore_fixture;
#[cfg(windows)]
pub(crate) use super::windows_history::{
    flush_regular, observe, resume, seal, verify_namespace_parent,
};

#[cfg(not(windows))]
mod unavailable {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io;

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

    pub(crate) fn open_existing_lock(_parent: &File, _name: &OsStr) -> io::Result<File> {
        Err(unsupported())
    }

    pub(crate) fn observe(_parent: &File, _name: &OsStr) -> io::Result<(FileIdentity, bool)> {
        Err(unsupported())
    }

    pub(crate) fn seal(_parent: &File, _name: &OsStr, _identity: FileIdentity) -> io::Result<()> {
        Err(unsupported())
    }

    pub(crate) fn resume(parent: &File, name: &OsStr, identity: FileIdentity) -> io::Result<()> {
        seal(parent, name, identity)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn restore_fixture(
        parent: &File,
        name: &OsStr,
        identity: FileIdentity,
    ) -> io::Result<()> {
        seal(parent, name, identity)
    }
}

#[cfg(all(not(windows), any(test, feature = "test-support")))]
pub(crate) use unavailable::restore_fixture;
#[cfg(not(windows))]
pub(crate) use unavailable::{observe, open_existing_lock, resume, seal, verify_namespace_parent};

#[cfg(not(windows))]
pub(crate) fn flush_regular(file: &File) -> io::Result<()> {
    file.sync_all()
}
