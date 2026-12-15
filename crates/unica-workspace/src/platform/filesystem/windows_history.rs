//! Local NTFS barriers for the retained v5 history publisher.
use super::{FileIdentity, OwnerOnlySecurityAttributes};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::MaybeUninit;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Foundation::{GENERIC_ALL, GENERIC_WRITE, INVALID_HANDLE_VALUE, LUID};
use windows_sys::Win32::Security::Authorization::{
    GetSecurityInfo, SetSecurityInfo, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AddAccessDeniedAce, AddAce, EqualSid, GetAce, GetLengthSid, GetSecurityDescriptorControl,
    GetSecurityDescriptorDacl, GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor,
    IsWellKnownSid, LookupPrivilegeValueW, SetSecurityDescriptorControl, SetSecurityDescriptorDacl,
    TokenPrivileges, WinBuiltinAdministratorsSid, WinCreatorOwnerRightsSid, WinLocalSystemSid,
    ACCESS_ALLOWED_ACE, ACCESS_DENIED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION,
    INHERIT_ONLY_ACE, LUID_AND_ATTRIBUTES, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_DESCRIPTOR,
    SECURITY_DESCRIPTOR_CONTROL, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED, SE_PRIVILEGE_ENABLED,
    SE_RESTORE_NAME, TOKEN_PRIVILEGES,
};
use windows_sys::Win32::Storage::FileSystem::{
    FlushFileBuffers, GetFinalPathNameByHandleW, GetVolumeInformationByHandleW, ReOpenFile, DELETE,
    FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_WRITE_THROUGH, FILE_LIST_DIRECTORY, FILE_NAME_OPENED,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, FILE_WRITE_EA, READ_CONTROL, SYNCHRONIZE, VOLUME_NAME_GUID, WRITE_DAC,
    WRITE_OWNER,
};
use windows_sys::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;

const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
const BARRIER_ACCESS: u32 = FILE_ADD_FILE | FILE_WRITE_ATTRIBUTES;
const METADATA_ACCESS: u32 = READ_CONTROL | FILE_READ_ATTRIBUTES;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;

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
    flush(&open_verified_directory(
        directory,
        path,
        BARRIER_ACCESS | SYNCHRONIZE,
    )?)
}

fn open_verified_directory(directory: &File, path: &Path, access: u32) -> io::Result<File> {
    let handle = OpenOptions::new()
        .access_mode(access)
        .share_mode(SHARE_ALL)
        .custom_flags(
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH,
        )
        .open(path)?;
    super::validate_directory_handle(&handle)?;
    if super::file_identity(&handle)? != super::file_identity(directory)? {
        return Err(invalid("history directory identity changed on reopen"));
    }
    Ok(handle)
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

fn descriptor_control(descriptor: PSECURITY_DESCRIPTOR) -> io::Result<SECURITY_DESCRIPTOR_CONTROL> {
    let mut control = 0;
    let mut revision = 0;
    // SAFETY: descriptor is live and the requested outputs are writable.
    if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(control)
}

fn protected_acl(descriptor: PSECURITY_DESCRIPTOR) -> io::Result<*mut ACL> {
    if descriptor_control(descriptor)? & SE_DACL_PROTECTED == 0 {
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

fn restore_privilege() -> io::Result<LUID> {
    let mut id = LUID {
        LowPart: 0,
        HighPart: 0,
    };
    // SAFETY: SE_RESTORE_NAME is NUL-terminated; id is writable.
    if unsafe { LookupPrivilegeValueW(ptr::null(), SE_RESTORE_NAME, &mut id) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(id)
}

fn restore_privilege_enabled(token: &super::ProcessToken) -> io::Result<bool> {
    let restore = restore_privilege()?;
    let mut length = 0;
    // SAFETY: request the buffer length without supplying a buffer.
    unsafe {
        GetTokenInformation(
            token.handle,
            TokenPrivileges,
            ptr::null_mut(),
            0,
            &mut length,
        )
    };
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0u32; (length as usize).div_ceil(std::mem::size_of::<u32>())];
    // SAFETY: buffer is aligned and covers the requested capacity.
    if unsafe {
        GetTokenInformation(
            token.handle,
            TokenPrivileges,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let length = length as usize;
    let offset = std::mem::offset_of!(TOKEN_PRIVILEGES, Privileges);
    let count = buffer[0] as usize;
    if length > buffer.len() * std::mem::size_of::<u32>()
        || length < offset
        || count > (length - offset) / std::mem::size_of::<LUID_AND_ATTRIBUTES>()
    {
        return Err(invalid(
            "Windows token returned malformed privilege information",
        ));
    }
    // SAFETY: the returned length covers each aligned privilege entry.
    let entries = unsafe {
        std::slice::from_raw_parts(
            buffer
                .as_ptr()
                .cast::<u8>()
                .add(offset)
                .cast::<LUID_AND_ATTRIBUTES>(),
            count,
        )
    };
    Ok(entries.iter().any(|entry| {
        entry.Luid.LowPart == restore.LowPart
            && entry.Luid.HighPart == restore.HighPart
            && entry.Attributes & SE_PRIVILEGE_ENABLED != 0
    }))
}

fn history_fence_token() -> io::Result<super::ProcessToken> {
    let token = super::ProcessToken::current_user()?;
    // MoveFileEx uses a backup-intent open. With SeRestorePrivilege that
    // open can obtain DELETE despite both the parent and origin DACLs.
    if restore_privilege_enabled(&token)? {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows SeRestorePrivilege bypasses the retained history fence",
        ));
    }
    Ok(token)
}

pub(crate) fn verify_fence_privileges() -> io::Result<()> {
    history_fence_token().map(drop)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn disable_restore_privilege_in_test_process() -> io::Result<()> {
    use windows_sys::Win32::Foundation::ERROR_NOT_ALL_ASSIGNED;
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, TOKEN_ADJUST_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let restore = restore_privilege()?;
    let mut handle = ptr::null_mut();
    // SAFETY: this fixture changes only its own process token so children
    // inherit the same normal file access as a non-backup process.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut handle,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcessToken returned an owned handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let disable = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: restore,
            Attributes: 0,
        }],
    };
    // SAFETY: disable is a valid one-entry adjustment and no previous state is requested.
    let changed = unsafe {
        AdjustTokenPrivileges(
            handle.as_raw_handle(),
            0,
            &disable,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    let error = io::Error::last_os_error();
    if changed == 0
        || !matches!(
            error.raw_os_error().map(|code| code as u32),
            Some(0 | ERROR_NOT_ALL_ASSIGNED)
        )
    {
        return Err(error);
    }
    Ok(())
}

/// The old provider and the user archive parent can inherit ordinary profile
/// rights. Read and traversal by another principal cannot replace a child
/// name. Only the user and the OS principals that administer their files may
/// alter this namespace.
pub(crate) fn verify_namespace_parent(directory: &File) -> io::Result<()> {
    verify_local_ntfs(directory)?;
    let token = super::ProcessToken::current_user()?;
    let user = token.user_sid();
    let descriptor = security(directory, user)?;
    verify_namespace_acl(dacl(descriptor.0)?, user)
}

fn verify_namespace_acl(acl: *mut ACL, user: PSID) -> io::Result<()> {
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
                        // security() matched the actual owner to this user.
                        || IsWellKnownSid(sid, WinCreatorOwnerRightsSid) != 0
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

fn has_delete_child_deny(acl: *mut ACL, user: PSID) -> io::Result<bool> {
    // SAFETY: the ACL comes from the live descriptor.
    if unsafe { (*acl).AceCount } == 0 {
        return Ok(false);
    }
    let first = read_ace(acl, 0)?;
    // SAFETY: GetAce returned a validated header.
    let header = unsafe { &*first };
    if header.AceType != ACCESS_DENIED_ACE_TYPE || header.AceFlags != 0 {
        return Ok(false);
    }
    // SAFETY: GetAce returned a validated header and the indicated ACE/SID.
    Ok(unsafe {
        let deny = &*first.cast::<ACCESS_DENIED_ACE>();
        let sid: PSID = (&raw const deny.SidStart).cast_mut().cast();
        deny.Mask == FILE_DELETE_CHILD && EqualSid(sid, user) != 0
    })
}

pub(crate) fn verify_parent_delete_fence(parent: &File) -> io::Result<()> {
    verify_local_ntfs(parent)?;
    let token = history_fence_token()?;
    let user = token.user_sid();
    let descriptor = security(parent, user)?;
    let acl = dacl(descriptor.0)?;
    verify_namespace_acl(acl, user)?;
    if !has_delete_child_deny(acl, user)? {
        return Err(invalid(
            "legacy provider still permits deleting protected children",
        ));
    }
    Ok(())
}

/// Close the alternative NTFS DELETE grant for the current user at the
/// legacy provider root. Keep each existing ACE and its inheritance flags.
/// Ordinary children can still be renamed using DELETE from their own ACL.
fn seal_parent_delete_route(parent: &File, path: &Path) -> io::Result<()> {
    let token = history_fence_token()?;
    let writable = open_verified_directory(parent, path, READ_CONTROL | WRITE_DAC)?;
    let user = token.user_sid();
    let descriptor = security(&writable, user)?;
    let acl = dacl(descriptor.0)?;
    verify_namespace_acl(acl, user)?;
    if !has_delete_child_deny(acl, user)? {
        // SAFETY: ACL and token/SID are live, and the deny stores the full SID
        // after its fixed header and mask.
        let (revision, count, bytes) = unsafe {
            (
                u32::from((*acl).AclRevision),
                u32::from((*acl).AceCount),
                u32::from((*acl).AclSize)
                    + std::mem::offset_of!(ACCESS_DENIED_ACE, SidStart) as u32
                    + GetLengthSid(user),
            )
        };
        let bytes =
            u16::try_from(bytes).map_err(|_| invalid("legacy provider ACL is too large"))?;
        let mut buffer = vec![0u32; usize::from(bytes).div_ceil(std::mem::size_of::<u32>())];
        let updated = buffer.as_mut_ptr().cast::<ACL>();
        // SAFETY: the output buffer is aligned and at least bytes long.
        // AddAccessDeniedAce appends the deny to the empty ACL with no inheritance.
        if unsafe { InitializeAcl(updated, u32::from(bytes), revision) } == 0
            || unsafe { AddAccessDeniedAce(updated, revision, FILE_DELETE_CHILD, user) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        for ordinal in 0..count {
            let ace = read_ace(acl, ordinal)?;
            // SAFETY: the ACE is live within the original ACL, and the output
            // has space for the original ACL plus one deny entry.
            if unsafe {
                AddAce(
                    updated,
                    revision,
                    u32::MAX,
                    ace.cast(),
                    u32::from((*ace).AceSize),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        set_parent_dacl(&writable, descriptor_control(descriptor.0)?, updated)?;
    }
    drop(writable);
    verify_parent_delete_fence(parent)?;
    flush_directory(parent, path)
}

fn set_parent_dacl(
    directory: &File,
    control: SECURITY_DESCRIPTOR_CONTROL,
    acl: *const ACL,
) -> io::Result<()> {
    let inheritance = SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED;
    let mut descriptor = MaybeUninit::<SECURITY_DESCRIPTOR>::uninit();
    let descriptor_ptr = descriptor.as_mut_ptr().cast();
    // SAFETY: the descriptor has the required size and alignment. The ACL
    // remains live until the native call has consumed the descriptor.
    if unsafe { InitializeSecurityDescriptor(descriptor_ptr, SECURITY_DESCRIPTOR_REVISION) } == 0
        || unsafe { SetSecurityDescriptorDacl(descriptor_ptr, 1, acl, 0) } == 0
        || unsafe {
            SetSecurityDescriptorControl(descriptor_ptr, inheritance, control & inheritance)
        } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // Set just this object. SetSecurityInfo can reapply inherited ACEs to
    // descendants, and its MAXIMUM_ALLOWED exception requests DELETE on
    // the parent, which conflicts with an ordinary frontend reader.
    // SAFETY: the verified handle has WRITE_DAC and the descriptor is live.
    let status = unsafe {
        super::NtSetSecurityObject(
            directory.as_raw_handle(),
            DACL_SECURITY_INFORMATION,
            descriptor_ptr,
        )
    };
    if status < 0 {
        return Err(super::nt_status_error(status));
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
pub(crate) fn seal(
    parent: &File,
    path: &Path,
    name: &OsStr,
    identity: FileIdentity,
) -> io::Result<()> {
    verify_local_ntfs(parent)?;
    let access = METADATA_ACCESS | FILE_LIST_DIRECTORY | WRITE_DAC | BARRIER_ACCESS | SYNCHRONIZE;
    let exclusive = open_directory(parent, name, access, 0)?;
    if super::windows_file_identity(&exclusive)? != identity || inspect(&exclusive)? {
        return Err(invalid("live legacy directory identity changed"));
    }
    // Without the parent deny, a prearmed collector can obtain DELETE
    // through the provider even though the origin grants no DELETE itself.
    seal_parent_delete_route(parent, path)?;
    let permissions = fence_acl()?;
    apply_protected_acl(&exclusive, &permissions)?;
    flush(&exclusive)
}

fn apply_protected_acl(
    directory: &impl AsRawHandle,
    permissions: &OwnerOnlySecurityAttributes,
) -> io::Result<()> {
    let acl = protected_acl(permissions.security_descriptor())?;
    set_dacl(
        directory,
        DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
        acl,
    )
}

fn set_dacl(directory: &impl AsRawHandle, flags: u32, acl: *mut ACL) -> io::Result<()> {
    // SAFETY: the caller holds WRITE_DAC on the validated directory and the
    // descriptor belongs to the live permissions buffer.
    let status = unsafe {
        SetSecurityInfo(
            directory.as_raw_handle(),
            SE_FILE_OBJECT,
            flags,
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

pub(crate) fn resume(
    parent: &File,
    path: &Path,
    name: &OsStr,
    identity: FileIdentity,
) -> io::Result<()> {
    verify_local_ntfs(parent)?;
    // Recovery may see an origin already sealed by an older publisher while
    // the parent still grants DELETE_CHILD. Exclude preopened DELETE handles.
    let reopened = open_directory(parent, name, METADATA_ACCESS | BARRIER_ACCESS, 0)?;
    if super::windows_file_identity(&reopened)? != identity || !inspect(&reopened)? {
        return Err(invalid("recovered legacy directory is not sealed"));
    }
    seal_parent_delete_route(parent, path)?;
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

        let profile = |sid: &str| {
            format!("D:P(A;;FA;;;{sid})(A;;FA;;;OW)(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x00100020;;;WD)")
        };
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
        let sandbox = open_absolute_directory_path_nofollow(&root).unwrap();
        let provider = OsStr::new("provider");
        drop(create_owner_only_directory_child(&sandbox, provider).unwrap());
        let parent = File::from(
            open_directory(
                &sandbox,
                provider,
                METADATA_ACCESS | WRITE_DAC | SYNCHRONIZE,
                SHARE_ALL,
            )
            .unwrap(),
        );
        if restore_privilege_enabled(&super::super::ProcessToken::current_user().unwrap()).unwrap()
        {
            assert_eq!(
                verify_fence_privileges().unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
        }
        disable_restore_privilege_in_test_process().unwrap();
        let provider_acl = OwnerOnlySecurityAttributes::for_current_user(|sid| {
            format!("D:P(A;OICI;FA;;;{sid})(A;OICI;0x00100020;;;WD)")
        })
        .unwrap();
        apply_protected_acl(&parent, &provider_acl).unwrap();
        let root = root.join(provider);
        flush_directory(&parent, &root).unwrap();
        let inherited_path = root.join("inherited-sibling");
        std::fs::create_dir(&inherited_path).unwrap();
        let inherited = open_absolute_directory_path_nofollow(&inherited_path).unwrap();
        let user = provider_acl.token.user_sid();
        let inherited_before = security(&inherited, user).unwrap();
        let name = OsStr::new("origin");
        let original = create_owner_only_directory_child(&parent, name).unwrap();
        let id = super::super::windows_file_identity(&original).unwrap();
        let sibling = OsStr::new("live-sibling");
        let unrelated = create_owner_only_directory_child(&parent, sibling).unwrap();
        let unrelated_id = super::super::windows_file_identity(&unrelated).unwrap();
        drop(unrelated);

        let verify_busy = |handle| {
            assert_eq!(
                seal(&parent, &root, name, id).unwrap_err().raw_os_error(),
                Some(32)
            );
            drop(handle);
            assert_eq!(observe(&parent, name).unwrap(), (id, false));
            let descriptor = security(&parent, user).unwrap();
            assert!(same_acl(
                dacl(descriptor.0).unwrap(),
                protected_acl(provider_acl.security_descriptor()).unwrap()
            )
            .unwrap());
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
        // A running frontend can keep the provider open for listing while
        // it waits for the first result. Setting the parent DACL must not
        // request DELETE and conflict with this ordinary reader.
        let listing = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY | SYNCHRONIZE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&root)
            .unwrap();
        seal(&parent, &root, name, id).unwrap();
        drop(listing);
        // Always restore the disposable fixture before assertions and cleanup.
        let parent_fenced = verify_parent_delete_fence(&parent);
        let observed = observe(&parent, name);

        // A staged origin can already have its own seal when recovery starts.
        // The old ACL alone must not be accepted as a committed namespace.
        apply_protected_acl(&parent, &provider_acl).unwrap();
        let missing_parent_fence = verify_parent_delete_fence(&parent);
        let reopened = resume(&parent, &root, name, id);
        let recovered_parent_fence = verify_parent_delete_fence(&parent);
        let inherited_after = security(&inherited, user).unwrap();
        let inherited_unchanged = same_acl(
            dacl(inherited_before.0).unwrap(),
            dacl(inherited_after.0).unwrap(),
        )
        .unwrap();
        drop(inherited);
        let old = open_directory_child_nofollow(&parent, name);
        // NTFS can grant DELETE via FILE_DELETE_CHILD on the parent even
        // when a SYNCHRONIZE-based MoveFileEx implementation refuses.
        let delete = open_directory(&parent, name, DELETE, SHARE_ALL).map(drop);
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

        parent_fenced.unwrap();
        assert_eq!(
            missing_parent_fence.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        recovered_parent_fence.unwrap();
        assert!(inherited_unchanged);
        assert_eq!(observed.unwrap(), (id, true));
        reopened.unwrap();
        assert_eq!(old.unwrap_err().raw_os_error(), Some(5));
        assert_eq!(delete.unwrap_err().raw_os_error(), Some(5));
        assert_eq!(moved.unwrap_err().raw_os_error(), Some(5));
        assert_eq!(
            observe(&parent, OsStr::new("other-name")).unwrap(),
            (unrelated_id, false)
        );
    }
}
