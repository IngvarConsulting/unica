//! Local NTFS barriers for the retained v5 history publisher.
use super::{FileIdentity, OwnerOnlySecurityAttributes};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Foundation::{GENERIC_ALL, GENERIC_WRITE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::Authorization::{
    GetSecurityInfo, SetSecurityInfo, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    EqualSid, GetAce, GetSecurityDescriptorControl, GetSecurityDescriptorDacl, IsWellKnownSid,
    WinBuiltinAdministratorsSid, WinLocalSystemSid, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
    DACL_SECURITY_INFORMATION, INHERIT_ONLY_ACE, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
};
use windows_sys::Win32::Storage::FileSystem::{
    FlushFileBuffers, GetFinalPathNameByHandleW, GetVolumeInformationByHandleW, ReOpenFile, DELETE,
    FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_WRITE_THROUGH, FILE_LIST_DIRECTORY, FILE_NAME_OPENED,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, FILE_WRITE_EA, READ_CONTROL, SYNCHRONIZE, VOLUME_NAME_GUID, WRITE_DAC,
    WRITE_OWNER,
};

const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
const BARRIER_ACCESS: u32 = FILE_ADD_FILE | FILE_WRITE_ATTRIBUTES;
const METADATA_ACCESS: u32 = READ_CONTROL | FILE_READ_ATTRIBUTES;

pub(crate) fn verify_local_ntfs(directory: &File) -> io::Result<()> {
    let mut filesystem = [0u16; 16];
    // SAFETY: directory owns a valid handle. The optional fields are null
    // and filesystem supplies the indicated wchar buffer.
    let named = unsafe {
        GetVolumeInformationByHandleW(
            directory.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            filesystem.as_mut_ptr(),
            filesystem.len() as u32,
        )
    };
    // Network shares do not have a local volume GUID. Only the required
    // buffer length is queried, so no ambient name is reopened.
    let local = unsafe {
        GetFinalPathNameByHandleW(
            directory.as_raw_handle(),
            ptr::null_mut(),
            0,
            FILE_NAME_OPENED | VOLUME_NAME_GUID,
        )
    };
    if named == 0
        || local == 0
        || !filesystem.starts_with(&[b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0])
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "retained history publication requires local NTFS",
        ));
    }
    Ok(())
}

fn flush(handle: &impl AsRawHandle) -> io::Result<()> {
    // SAFETY: the borrowed handle remains valid and was opened with write access.
    if unsafe { FlushFileBuffers(handle.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn flush_reopened(file: &File, access: u32, flags: u32) -> io::Result<()> {
    // SAFETY: opens the same object. The new handle is owned by this call
    // and keeps the verified object live.
    let handle = unsafe {
        ReOpenFile(
            file.as_raw_handle(),
            access,
            SHARE_ALL,
            flags | FILE_FLAG_WRITE_THROUGH,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: ReOpenFile returned a valid owned handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    flush(&handle)
}

pub(crate) fn flush_directory(directory: &File, path: &Path) -> io::Result<()> {
    verify_local_ntfs(directory)?;
    // ReOpenFile cannot give a directory handle write access. Reopen the
    // retained name without following its final component, and verify the
    // physical object before issuing the barrier.
    let handle = OpenOptions::new()
        .access_mode(BARRIER_ACCESS | SYNCHRONIZE)
        .share_mode(SHARE_ALL)
        .custom_flags(
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH,
        )
        .open(path)?;
    super::validate_directory_handle(&handle)?;
    if super::file_identity(&handle)? != super::file_identity(directory)? {
        return Err(invalid(
            "history directory changed before its durability barrier",
        ));
    }
    flush(&handle)
}

pub(crate) fn flush_regular(file: &File) -> io::Result<()> {
    flush_reopened(file, GENERIC_WRITE, FILE_FLAG_OPEN_REPARSE_POINT)
}

fn open_directory(parent: &File, name: &OsStr, access: u32, share: u32) -> io::Result<OwnedHandle> {
    const FILE_OPEN: u32 = 1;
    const FILE_DIRECTORY_FILE: u32 = 1;
    const FILE_WRITE_THROUGH: u32 = 2;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x20_0000;
    let mut options = FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_WRITE_THROUGH;
    if access & SYNCHRONIZE != 0 {
        options |= FILE_SYNCHRONOUS_IO_NONALERT;
    }
    let handle = super::open_relative_child_handle(
        parent, name, access, 0, FILE_OPEN, options, share, None,
    )?;
    super::validate_directory_handle(&handle)?;
    Ok(handle)
}

fn dacl(descriptor: PSECURITY_DESCRIPTOR) -> io::Result<*mut ACL> {
    let mut present = 0;
    let mut defaulted = 0;
    let mut acl = ptr::null_mut();
    // SAFETY: descriptor is live and the requested outputs are writable.
    if unsafe { GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if present == 0 || acl.is_null() {
        return Err(invalid("history directory has no restrictive DACL"));
    }
    Ok(acl)
}

fn protected_acl(descriptor: PSECURITY_DESCRIPTOR) -> io::Result<*mut ACL> {
    let mut control = 0;
    let mut revision = 0;
    // SAFETY: descriptor is live and the requested outputs are writable.
    if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if control & SE_DACL_PROTECTED == 0 {
        return Err(invalid("legacy directory has an unprotected DACL"));
    }
    dacl(descriptor)
}

fn read_ace(acl: *mut ACL, ordinal: u32) -> io::Result<*const ACE_HEADER> {
    let mut ace = ptr::null_mut();
    // SAFETY: the index is within the live Windows ACL.
    if unsafe { GetAce(acl, ordinal, &mut ace) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ace.cast())
}

/// The old provider and the user archive parent can inherit ordinary profile
/// rights. Read and traversal by another principal cannot replace a child
/// name. Only the user and the OS principals that administer their files may
/// alter this namespace.
pub(crate) fn verify_namespace_parent(directory: &File) -> io::Result<()> {
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    const ACCESS_DENIED_ACE_TYPE: u8 = 1;
    const NAME_MUTATION: u32 = FILE_ADD_FILE
        | FILE_ADD_SUBDIRECTORY
        | FILE_DELETE_CHILD
        | FILE_WRITE_ATTRIBUTES
        | FILE_WRITE_EA
        | DELETE
        | WRITE_DAC
        | WRITE_OWNER
        | GENERIC_WRITE
        | GENERIC_ALL;
    verify_local_ntfs(directory)?;
    let token = super::ProcessToken::current_user()?;
    let user = token.user_sid();
    let descriptor = security(directory, user)?;
    let acl = dacl(descriptor.0)?;
    // SAFETY: ACL points to the live security descriptor.
    let count = unsafe { (*acl).AceCount };
    for ordinal in 0..u32::from(count) {
        let ace = read_ace(acl, ordinal)?;
        // SAFETY: read_ace returned the header for the given index.
        let header = unsafe { &*ace };
        if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0
            || header.AceType == ACCESS_DENIED_ACE_TYPE
        {
            continue;
        }
        let private_names = if header.AceType == ACCESS_ALLOWED_ACE_TYPE {
            // SAFETY: the header identifies an ACCESS_ALLOWED_ACE and the
            // operating system returned its validated SID in the same ACL.
            let allowed = unsafe { &*ace.cast::<ACCESS_ALLOWED_ACE>() };
            let sid: PSID = (&raw const allowed.SidStart).cast_mut().cast();
            allowed.Mask & NAME_MUTATION == 0
                || unsafe {
                    EqualSid(sid, user) != 0
                        || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                        || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
                }
        } else {
            false
        };
        if !private_names {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "a different principal may alter the history namespace",
            ));
        }
    }
    Ok(())
}

fn security(handle: &impl AsRawHandle, user: PSID) -> io::Result<super::LocalSecurityDescriptor> {
    let mut owner = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    // SAFETY: the handle has READ_CONTROL and both requested pointers are writable.
    let status = unsafe {
        GetSecurityInfo(
            handle.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let descriptor = super::LocalSecurityDescriptor(descriptor);
    // SAFETY: owner points into descriptor, and the caller retains the token owning user.
    if owner.is_null() || unsafe { EqualSid(owner, user) } == 0 {
        return Err(invalid("legacy directory is not owned by the current user"));
    }
    Ok(descriptor)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn fence_acl() -> io::Result<OwnerOnlySecurityAttributes> {
    OwnerOnlySecurityAttributes::for_current_user(|sid| {
        format!(
            "D:P(D;;0x{SYNCHRONIZE:08x};;;{sid})(A;;0x{:08x};;;{sid})",
            READ_CONTROL | WRITE_DAC | BARRIER_ACCESS
        )
    })
}

fn same_acl(actual: *mut ACL, expected: *mut ACL) -> io::Result<bool> {
    // SAFETY: both ACLs come from live Windows security descriptors.
    let count = unsafe { (*actual).AceCount };
    if count != unsafe { (*expected).AceCount } {
        return Ok(false);
    }
    for ordinal in 0..u32::from(count) {
        let left = read_ace(actual, ordinal)?;
        let right = read_ace(expected, ordinal)?;
        // SAFETY: GetAce returned allocated ACEs. AceSize includes the complete
        // type, flags, access mask and SID of each entry.
        let matches = unsafe {
            let size = usize::from((*left).AceSize);
            size == usize::from((*right).AceSize)
                && std::slice::from_raw_parts(left.cast::<u8>(), size)
                    == std::slice::from_raw_parts(right.cast::<u8>(), size)
        };
        if !matches {
            return Ok(false);
        }
    }
    Ok(true)
}

fn inspect(handle: &impl AsRawHandle) -> io::Result<bool> {
    let expected = fence_acl()?;
    let actual = security(handle, expected.token.user_sid())?;
    if same_acl(
        protected_acl(actual.0)?,
        protected_acl(expected.security_descriptor())?,
    )? {
        Ok(true)
    } else {
        super::verify_owner_only_security_descriptor(actual.0)?;
        Ok(false)
    }
}

/// Read-only observation of the exact namespace. A sealed origin needs an
/// asynchronous native handle because synchronous opens require SYNCHRONIZE.
pub(crate) fn observe(parent: &File, name: &OsStr) -> io::Result<(FileIdentity, bool)> {
    let handle = open_directory(parent, name, METADATA_ACCESS, SHARE_ALL)?;
    Ok((super::windows_file_identity(&handle)?, inspect(&handle)?))
}

/// The five legacy lock files are held by the caller. Sharing mode zero
/// excludes both existing legacy directory handles and a collector that has
/// already opened the source with DELETE. It also keeps new opens out until
/// the ACL change reaches the filesystem barrier.
pub(crate) fn seal(parent: &File, name: &OsStr, identity: FileIdentity) -> io::Result<()> {
    verify_local_ntfs(parent)?;
    let access = METADATA_ACCESS | FILE_LIST_DIRECTORY | WRITE_DAC | BARRIER_ACCESS | SYNCHRONIZE;
    let exclusive = open_directory(parent, name, access, 0)?;
    if super::windows_file_identity(&exclusive)? != identity || inspect(&exclusive)? {
        return Err(invalid("live legacy directory identity changed"));
    }
    let permissions = fence_acl()?;
    apply_protected_acl(&exclusive, &permissions)?;
    flush(&exclusive)
}

fn apply_protected_acl(
    directory: &impl AsRawHandle,
    permissions: &OwnerOnlySecurityAttributes,
) -> io::Result<()> {
    let acl = protected_acl(permissions.security_descriptor())?;
    // SAFETY: the caller holds WRITE_DAC on the validated directory and the
    // descriptor belongs to the live permissions buffer.
    let status = unsafe {
        SetSecurityInfo(
            directory.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            acl,
            ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

pub(crate) fn resume(parent: &File, name: &OsStr, identity: FileIdentity) -> io::Result<()> {
    verify_local_ntfs(parent)?;
    let reopened = open_directory(parent, name, METADATA_ACCESS | BARRIER_ACCESS, SHARE_ALL)?;
    if super::windows_file_identity(&reopened)? != identity || !inspect(&reopened)? {
        return Err(invalid("recovered legacy directory is not sealed"));
    }
    flush(&reopened)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn restore_fixture(
    parent: &File,
    name: &OsStr,
    identity: FileIdentity,
) -> io::Result<()> {
    let handle = open_directory(parent, name, METADATA_ACCESS | WRITE_DAC, SHARE_ALL)?;
    if super::windows_file_identity(&handle)? != identity {
        return Err(invalid("test origin was replaced"));
    }
    if inspect(&handle)? {
        apply_protected_acl(&handle, &OwnerOnlySecurityAttributes::current_user()?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::filesystem::{
        create_owner_only_directory_child, open_absolute_directory_path_nofollow,
        open_directory_child_nofollow, rename_no_replace,
    };

    /// rule: INV.PKG.RETAINED-HISTORY-READER
    #[test]
    fn only_trusted_principals_can_replace_an_archive_or_origin_name() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let parent = open_absolute_directory_path_nofollow(&root).unwrap();
        let name = OsStr::new("profile-like");
        drop(create_owner_only_directory_child(&parent, name).unwrap());
        let handle = open_directory(
            &parent,
            name,
            METADATA_ACCESS | WRITE_DAC | SYNCHRONIZE,
            SHARE_ALL,
        )
        .map(File::from)
        .unwrap();

        let profile =
            |sid: &str| format!("D:P(A;;FA;;;{sid})(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x00100020;;;WD)");
        let profile_acl = OwnerOnlySecurityAttributes::for_current_user(profile).unwrap();
        apply_protected_acl(&handle, &profile_acl).unwrap();
        let allowed = verify_namespace_parent(&handle);
        let shared_acl = OwnerOnlySecurityAttributes::for_current_user(|sid| {
            format!("{}(A;;0x00000040;;;WD)", profile(sid))
        })
        .unwrap();
        apply_protected_acl(&handle, &shared_acl).unwrap();
        let denied = verify_namespace_parent(&handle);
        apply_protected_acl(
            &handle,
            &OwnerOnlySecurityAttributes::current_user().unwrap(),
        )
        .unwrap();

        allowed.unwrap();
        assert_eq!(denied.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    /// rule: INV.PKG.RETAINED-HISTORY-READER
    #[test]
    fn a_fence_excludes_preopened_daemon_and_collector_handles_and_survives_close() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let parent = open_absolute_directory_path_nofollow(&root).unwrap();
        flush_directory(&parent, &root).unwrap();
        let name = OsStr::new("origin");
        let original = create_owner_only_directory_child(&parent, name).unwrap();
        let id = super::super::windows_file_identity(&original).unwrap();
        let sibling = OsStr::new("live-sibling");
        let unrelated = create_owner_only_directory_child(&parent, sibling).unwrap();
        let unrelated_id = super::super::windows_file_identity(&unrelated).unwrap();
        drop(unrelated);

        let verify_busy = |handle| {
            assert_eq!(
                seal(&parent, name, id).unwrap_err().raw_os_error(),
                Some(32)
            );
            drop(handle);
            assert_eq!(observe(&parent, name).unwrap(), (id, false));
        };
        verify_busy(original);
        verify_busy(File::from(
            open_directory(
                &parent,
                name,
                METADATA_ACCESS | DELETE | SYNCHRONIZE,
                SHARE_ALL,
            )
            .unwrap(),
        ));
        seal(&parent, name, id).unwrap();
        // Always restore the disposable fixture before assertions and cleanup.
        let observed = observe(&parent, name);
        let reopened = resume(&parent, name, id);
        let old = open_directory_child_nofollow(&parent, name);
        let moved = rename_no_replace(&root.join(name), &root.join("quarantine"));
        let sibling_path = root.join("other-name");
        rename_no_replace(&root.join(sibling), &sibling_path).unwrap();
        let current = if moved.is_ok() {
            OsStr::new("quarantine")
        } else {
            name
        };
        let cleanup =
            open_directory(&parent, current, METADATA_ACCESS | WRITE_DAC, SHARE_ALL).unwrap();
        apply_protected_acl(
            &cleanup,
            &OwnerOnlySecurityAttributes::current_user().unwrap(),
        )
        .unwrap();
        drop(cleanup);

        assert_eq!(observed.unwrap(), (id, true));
        reopened.unwrap();
        assert_eq!(old.unwrap_err().raw_os_error(), Some(5));
        assert_eq!(moved.unwrap_err().raw_os_error(), Some(5));
        assert_eq!(
            observe(&parent, OsStr::new("other-name")).unwrap(),
            (unrelated_id, false)
        );
    }
}
