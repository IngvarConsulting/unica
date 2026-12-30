//! Retained, relative reads for ranked name search on local NTFS.
use super::*;
use crate::platform::name_oplocks::{self as w, Slot};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::io::AsRawHandle;
use std::sync::Arc;
use unica_source_contract::read::{
    DirectoryBinding, DirectoryObservationGuard, FileMetadata, FileReadPort, ObservationHandle,
    ReadFile, SourceDirectory, SourceDirectoryReadPort, SourceEntry, SourceFile,
    SourceFileReadPort, SourceNameComparator, SourceNameComparison,
};
fn changed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "search object no longer bound")
}
#[derive(Clone)]
enum Handle {
    Root(RetainedDirectoryCapability),
    Watch(Slot),
    Plain(Arc<File>),
}
struct Node {
    parent: Option<Arc<Self>>,
    name: OsString,
    path: PathBuf,
    id: FileIdentity,
    dir: bool,
    hold: Handle,
    recovered: std::sync::Mutex<Option<Arc<Node>>>,
}
#[derive(Clone)]
pub(crate) struct View(Arc<Node>);
impl std::fmt::Debug for View {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ObservedDirectory")
    }
}
fn named(file: &File, name: &OsStr, flags: u32) -> Option<DirectoryBinding> {
    let mut name = relative_child_name(name).ok()?;
    let len = u16::try_from(name.len().checked_mul(2)?).ok()?;
    let mut u = NtUnicodeString {
        length: len,
        maximum_length: len,
        buffer: name.as_mut_ptr(),
    };
    let mut a = NtObjectAttributes {
        length: std::mem::size_of::<NtObjectAttributes>() as u32,
        root_directory: file.as_raw_handle(),
        object_name: &mut u,
        attributes: flags,
        security_descriptor: std::ptr::null_mut(),
        security_quality_of_service: std::ptr::null_mut(),
    };
    let mut io = NtIoStatusBlock {
        status: NtIoStatusStatus { status: 0 },
        information: 0,
    };
    let mut buf = [0i64; 13];
    let rc = unsafe { query_binding_by_name(&mut a, &mut io, buf.as_mut_ptr(), 104, 77) };
    binding_fields(rc, io.information, buf)
}
impl View {
    pub(crate) fn resume(
        &self,
        n: &OsStr,
        id: FileIdentity,
        g: ObservationHandle,
    ) -> Option<SourceFile> {
        resume(self, n, id, g)
    }
    pub(crate) fn root(cap: &RetainedDirectoryCapability) -> Self {
        Self(Arc::new(Node {
            parent: None,
            name: OsString::new(),
            path: cap.path().to_owned(),
            id: cap.identity(),
            dir: true,
            recovered: Default::default(),
            hold: Handle::Root(cap.clone()),
        }))
    }
    pub(crate) fn directory(&self, n: &OsStr) -> io::Result<SourceDirectory> {
        let x = self.0.open(n, true, false)?;
        Ok(SourceDirectory::from_port(Self(x)))
    }
    pub(crate) fn regular(&self, n: &OsStr) -> io::Result<SourceFile> {
        let x = self.0.open(n, false, false)?;
        Ok(SourceFile::from_port(Self(x)))
    }
    pub(crate) fn any(&self, n: &OsStr) -> io::Result<SourceEntry> {
        // A successful typed open already proves the kind. Otherwise classify as before.
        if Path::new(n).extension() == Some(OsStr::new("xml")) {
            if let Ok(q) = self.regular(n) {
                return Ok(SourceEntry::RegularFile(q));
            }
        } else if let Ok(q) = self.directory(n) {
            return Ok(SourceEntry::Directory(q));
        }
        let p = self.0.current()?;
        let child = open_classified_child(&p, n)?;
        match child.kind {
            OpenedChildKind::ReparsePoint => Ok(SourceEntry::ReparsePoint),
            OpenedChildKind::Unsupported => Ok(SourceEntry::Unsupported),
            k => {
                let y = self.0.open(n, k == OpenedChildKind::Directory, false)?;
                if child.identity != y.id {
                    return Err(changed());
                }
                Ok(if y.dir {
                    SourceEntry::Directory(SourceDirectory::from_port(Self(y)))
                } else {
                    SourceEntry::RegularFile(SourceFile::from_port(Self(y)))
                })
            }
        }
    }
}
impl Node {
    // Operations outside the optimized walk use the normal reader. Follow
    // retained parents only and recheck each identity before handing it out.
    fn ordinary_directory(&self) -> io::Result<SourceDirectory> {
        if let Handle::Root(root) = &self.hold {
            return Ok(crate::read::retained_source_directory(root.clone()));
        }
        let parent = self
            .parent
            .as_ref()
            .ok_or_else(changed)?
            .ordinary_directory()?;
        let dir = parent.retain_directory_child(&self.name)?;
        if dir.identity() != self.id {
            return Err(changed());
        }
        Ok(dir)
    }

    fn pin(&self) -> io::Result<Arc<File>> {
        match &self.hold {
            Handle::Root(cap) => Ok(Arc::new(cap.try_clone_directory()?)),
            Handle::Plain(x) => Ok(x.clone()),
            Handle::Watch(slot) => (slot.pin)().ok_or_else(changed),
        }
    }
    fn parent_pin(&self) -> io::Result<(Arc<File>, Option<Slot>)> {
        let get = |n: &Node| {
            n.pin().map(|f| {
                (
                    f,
                    match &n.hold {
                        Handle::Watch(s) => Some(s.clone()),
                        _ => None,
                    },
                )
            })
        };
        if !self.dir || !matches!(&self.hold, Handle::Watch(_)) {
            return get(self);
        }
        if let Ok(q) = get(self) {
            return Ok(q);
        }
        let mut lock = self.recovered.lock().map_err(|_| changed())?;
        if let Some(q) = lock.as_ref().and_then(|n| get(n).ok()) {
            return Ok(q);
        }
        let fresh = self.rebound()?;
        let q = get(&fresh)?;
        *lock = Some(fresh);
        Ok(q)
    }
    fn current(&self) -> io::Result<Arc<File>> {
        self.parent_pin().map(|q| q.0)
    }
    fn rebound(&self) -> io::Result<Arc<Node>> {
        let parent = self.parent.as_ref().ok_or_else(changed)?;
        let fresh = parent.open(&self.name, self.dir, true)?;
        if fresh.id != self.id {
            return Err(changed());
        }
        Ok(fresh)
    }
    fn validate(&self) -> io::Result<()> {
        if let Handle::Root(cap) = &self.hold {
            return cap.validate_named_identity();
        }
        self.parent.as_ref().ok_or_else(changed)?.validate()?;
        self.rebound().map(drop)
    }
    fn open(self: &Arc<Self>, name: &OsStr, dir: bool, brief: bool) -> io::Result<Arc<Self>> {
        let (base, parent_slot) = self.parent_pin()?;
        let access = if dir { 0x120081 } else { 0x80100080 };
        let flags = if dir { 0x210001 } else { 0x210040 };
        let attempt = open_relative_child_handle(&base, name, access, 0, 1, flags, 7, None);
        let can_id = attempt
            .as_ref()
            .err()
            .is_none_or(|e| e.raw_os_error() == Some(300));
        let guarded = match attempt {
            Ok(handle) => w::work(File::from(handle), dir, brief),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(e),
            Err(_) => None,
        };
        // The break can win even before the first pin. No identity has
        // been accepted yet, so use the same path as an unavailable watch.
        let pinned = guarded.and_then(|slot| {
            let file = (slot.pin)()?;
            Some((slot, file))
        });
        let (id, hold) = if let Some((slot, f)) = pinned {
            let info = windows_file_information(&*f)?;
            let ty = windows_child_kind(info.dwFileAttributes);
            if ty
                != if dir {
                    OpenedChildKind::Directory
                } else {
                    OpenedChildKind::RegularFile
                }
            {
                return Err(changed());
            }
            if let Some(parent) = parent_slot {
                parent.add(&slot)
            }
            let id = identity_from_information(&info);
            if !dir && !slot.watch.check() {
                let (plain, current) = open_identified_regular_child(&base, name)?;
                if current != id {
                    return Err(changed());
                }
                (id, Handle::Plain(Arc::new(plain)))
            } else {
                (id, Handle::Watch(slot))
            }
        } else {
            let by_id = if !dir && can_id {
                by_reference(&base, name, self.id)?
            } else {
                None
            };
            let (f, id) = if let Some(pair) = by_id {
                pair
            } else {
                if dir {
                    open_identified_directory_child(&base, name)?
                } else {
                    open_identified_regular_child(&base, name)?
                }
            };
            (id, Handle::Plain(Arc::new(f)))
        };
        #[cfg(any(test, feature = "test-support"))]
        if dir {
            retained_read_probe::record_directory_open(&self.path, name)
        } else if !brief {
            retained_read_probe::record(|| {
                retained_read_probe::RetainedRead::Opened(self.path.join(name))
            })
        }
        Ok(Arc::new(Self {
            parent: Some(self.clone()),
            name: name.to_owned(),
            path: self.path.join(name),
            id,
            dir,
            hold,
            recovered: Default::default(),
        }))
    }
    fn lost_file_watch(&self) -> bool {
        !self.dir && matches!(&self.hold, Handle::Watch(slot) if !slot.watch.check())
    }
    fn reopen_file(&self) -> io::Result<File> {
        let base = self.parent.as_ref().ok_or_else(changed)?.current()?;
        let (file, id) = open_identified_regular_child(&base, &self.name)?;
        if id != self.id {
            return Err(changed());
        }
        Ok(file)
    }
    fn file_for_metadata(&self) -> io::Result<Arc<File>> {
        match self.pin() {
            Err(_) if self.lost_file_watch() => self.reopen_file().map(Arc::new),
            result => result,
        }
    }
    fn read(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let f = self.pin()?;
        match &self.hold {
            Handle::Watch(x) => w::read_at(&f, buf, offset, &x.watch),
            _ => {
                use std::os::windows::fs::FileExt;
                f.seek_read(buf, offset)
            }
        }
    }
    fn verify(&self) -> io::Result<()> {
        let checked = if let Handle::Watch(slot) = &self.hold {
            if !self.dir && slot.watch.check() {
                let base = self.parent.as_ref().ok_or_else(changed)?.current()?;
                let same = bound_id(&base, &self.name) == Some(local_id(self.id));
                same && slot.watch.check()
            } else {
                false
            }
        } else {
            false
        };
        if checked {
            Ok(())
        } else {
            self.rebound().map(drop)
        }
    }
}
struct Compare(bool);
impl SourceNameComparison for Compare {
    fn names_equivalent(&self, a: &OsStr, b: &OsStr) -> io::Result<bool> {
        if a == b {
            Ok(true)
        } else {
            host_component_names_equivalent(a, b, self.0)
        }
    }
}
impl SourceDirectoryReadPort for View {
    fn resume_observed_file(
        &self,
        n: &OsStr,
        id: FileIdentity,
        g: ObservationHandle,
    ) -> Option<SourceFile> {
        self.resume(n, id, g)
    }
    fn binding_key(&self) -> Option<DirectoryBinding> {
        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record_validation(&self.0.path);
        let p = self.0.parent.as_ref()?.current().ok()?;
        let key = named(
            &p,
            &self.0.name,
            relative_child_object_attributes(&p).ok()? | 0x1000,
        )?;
        if self.0.id.stable_bytes()[8..] != key[0].to_le_bytes() {
            return None;
        }
        Some(key)
    }
    fn observation(&self) -> Option<DirectoryObservationGuard> {
        if let Handle::Root(cap) = &self.0.hold {
            return cap.observation();
        }
        let Handle::Watch(slot) = &self.0.hold else {
            return None;
        };
        if !slot.watch.check() {
            return None;
        }
        #[cfg(any(test, feature = "test-support"))]
        let path = self.0.path.clone();
        let get = slot.pin.clone();
        let flags = relative_child_object_attributes(&*get()?).ok()? | 0x1000;
        Some((
            slot.watch.clone(),
            Arc::new(move |n| {
                #[cfg(any(test, feature = "test-support"))]
                retained_read_probe::record_validation(&path.join(n));
                let pin = get()?;
                named(&pin, n, flags)
            }),
        ))
    }
    fn path(&self) -> &Path {
        &self.0.path
    }
    fn identity(&self) -> FileIdentity {
        self.0.id
    }
    fn directory_stamp(&self) -> io::Result<FileStamp> {
        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record_validation(&self.0.path);
        stamp_for_identity(&*self.0.current()?, self.0.id)
    }
    fn named_identity_matches(&self) -> io::Result<bool> {
        self.0.validate().map(|_| true)
    }
    fn validate_named_identity(&self) -> io::Result<()> {
        self.0.validate()
    }
    fn child_names_equivalent(&self, a: &OsStr, b: &OsStr) -> io::Result<bool> {
        self.child_name_comparator()?.names_equivalent(a, b)
    }
    fn child_name_comparator(&self) -> io::Result<SourceNameComparator> {
        Ok(SourceNameComparator::from_port(Compare(
            filesystem_case_sensitive_for_directory(&*self.0.current()?)?,
        )))
    }
    fn retain_directory_child(&self, n: &OsStr) -> io::Result<SourceDirectory> {
        self.directory(n)
    }
    fn retain_regular_child(&self, n: &OsStr) -> io::Result<SourceFile> {
        self.regular(n)
    }
    fn retain_immediate_child_nofollow(&self, n: &OsStr) -> io::Result<SourceEntry> {
        self.any(n)
    }
    fn read_immediate_names_with_limit(
        &self,
        lim: Option<usize>,
        c: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<Vec<OsString>> {
        let p = self.0.current()?;
        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record(|| {
            retained_read_probe::RetainedRead::Listed(self.0.path.clone())
        });
        read_directory_names_with_limit(&p, lim, c)
    }
    fn visit_immediate_names(
        &self,
        v: &mut dyn FnMut(OsString) -> io::Result<()>,
    ) -> io::Result<()> {
        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record(|| {
            retained_read_probe::RetainedRead::Listed(self.0.path.clone())
        });
        visit_directory_names(&*self.0.current()?, v)
    }
    fn read_relative_regular_bounded(&self, path: &Path, max: usize) -> io::Result<Vec<u8>> {
        self.0
            .ordinary_directory()?
            .read_relative_regular_bounded(path, max)
    }
    fn visit_relative_regular_chunks(
        &self,
        path: &Path,
        checkpoint: &mut dyn FnMut() -> io::Result<()>,
        visit: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<u64> {
        self.0
            .ordinary_directory()?
            .visit_relative_regular_chunks(path, checkpoint, visit)
    }
    fn read_relative_regular_prefix(&self, path: &Path, max: usize) -> io::Result<Vec<u8>> {
        self.0
            .ordinary_directory()?
            .read_relative_regular_prefix(path, max)
    }
    fn relative_file_stamp(&self, p: &Path) -> io::Result<Option<FileStamp>> {
        self.0.ordinary_directory()?.relative_file_stamp(p)
    }
    fn open_relative_regular_nofollow(&self, path: &Path) -> io::Result<ReadFile> {
        self.0
            .ordinary_directory()?
            .open_relative_regular_nofollow(path)
    }
}

impl SourceFileReadPort for View {
    fn observation(&self) -> Option<ObservationHandle> {
        let Handle::Watch(slot) = &self.0.hold else {
            return None;
        };
        slot.watch.check().then(|| slot.watch.clone())
    }
    fn stamp(&self) -> io::Result<FileStamp> {
        stamp_for_identity(&*self.0.file_for_metadata()?, self.0.id)
    }
    fn identity(&self) -> FileIdentity {
        self.0.id
    }
    fn read_bounded(&self, max: usize) -> io::Result<Vec<u8>> {
        let mut b = Vec::new();
        let mut f = Stream::new(self.clone()).take((max as u64).saturating_add(1));
        f.read_to_end(&mut b)?;
        if b.len() > max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "limit"));
        }
        Ok(b)
    }
    fn try_clone_file(&self) -> io::Result<ReadFile> {
        Ok(ReadFile::from_port(Stream::new(self.clone())))
    }
    fn hard_link_count(&self) -> io::Result<u64> {
        hard_link_count(&*self.0.file_for_metadata()?)
    }
    fn validate_named_identity(&self) -> io::Result<()> {
        self.0.validate()
    }
    fn open_named_identity_for_read(&self) -> io::Result<ReadFile> {
        self.0.validate()?;
        self.try_clone_file()
    }
    fn validate_named_identity_relative(&self) -> io::Result<()> {
        self.0.verify()
    }
}
#[derive(Debug)]
struct Stream {
    v: View,
    at: std::sync::Mutex<u64>,
    fallback: std::sync::OnceLock<File>,
}
impl Stream {
    fn new(v: View) -> Self {
        Self {
            v,
            at: std::sync::Mutex::new(0),
            fallback: Default::default(),
        }
    }
}
impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_shared(buf)
    }
}
impl Seek for Stream {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.seek_shared(pos)
    }
}
impl FileReadPort for Stream {
    fn metadata(&self) -> io::Result<FileMetadata> {
        let m = self.v.0.file_for_metadata()?.metadata()?;
        Ok(FileMetadata::from_observation(m.len(), m.is_file()))
    }
    fn identity(&self) -> io::Result<FileIdentity> {
        Ok(self.v.0.id)
    }
    fn stamp(&self) -> io::Result<FileStamp> {
        SourceFileReadPort::stamp(&self.v)
    }
    fn hard_link_count(&self) -> io::Result<u64> {
        SourceFileReadPort::hard_link_count(&self.v)
    }
    fn try_clone_reader(&self) -> io::Result<ReadFile> {
        self.v.try_clone_file()
    }
    fn read_shared(&self, buf: &mut [u8]) -> io::Result<usize> {
        let mut pos = self.at.lock().unwrap();
        use std::os::windows::fs::FileExt;
        if w::stopped() {
            return Err(io::Error::other("read stopped"));
        }
        // A break before the first byte is not a read failure. Keep the
        // reopened handle for this stream only. Never splice a prefix from
        // an interrupted read and a suffix from another handle.
        let n = if let Some(file) = self.fallback.get() {
            file.seek_read(buf, *pos)?
        } else {
            match self.v.0.read(buf, *pos) {
                Err(_) if *pos == 0 && !w::stopped() && self.v.0.lost_file_watch() => {
                    let file = self.v.0.reopen_file()?;
                    let n = file.seek_read(buf, 0)?;
                    let _ = self.fallback.set(file);
                    n
                }
                result => result?,
            }
        };
        *pos += n as u64;
        Ok(n)
    }
    fn seek_shared(&self, origin: SeekFrom) -> io::Result<u64> {
        let mut pos = self.at.lock().unwrap();
        *pos = match origin {
            SeekFrom::Start(x) => x,
            SeekFrom::Current(x) => pos.checked_add_signed(x).ok_or_else(changed)?,
            SeekFrom::End(x) => self
                .v
                .0
                .file_for_metadata()?
                .metadata()?
                .len()
                .checked_add_signed(x)
                .ok_or_else(changed)?,
        };
        Ok(*pos)
    }
}

// NTFS fallback: take a reference from the retained parent's immediate
// child and verify that same binding before permitting any read.
#[repr(C)]
struct FileRef {
    size: u32,
    kind: u32,
    key: [u64; 2],
}
type HandlePtr = *mut std::ffi::c_void;
#[link(name = "kernel32")]
unsafe extern "system" {
    #[link_name = "OpenFileById"]
    fn open_file_by_id(
        base: HandlePtr,
        key: *const FileRef,
        access: u32,
        share: u32,
        attr: HandlePtr,
        opts: u32,
    ) -> HandlePtr;
}
fn bound_id(base: &File, n: &OsStr) -> Option<u64> {
    let mut v = relative_child_name(n).ok()?;
    let len = u16::try_from(v.len().checked_mul(2)?).ok()?;
    let mut s = NtUnicodeString {
        length: len,
        maximum_length: len,
        buffer: v.as_mut_ptr(),
    };
    let mut a = NtObjectAttributes {
        length: std::mem::size_of::<NtObjectAttributes>() as u32,
        root_directory: base.as_raw_handle(),
        object_name: &mut s,
        attributes: relative_child_object_attributes(base).ok()? | 0x1000,
        security_descriptor: std::ptr::null_mut(),
        security_quality_of_service: std::ptr::null_mut(),
    };
    let mut ios = NtIoStatusBlock {
        status: NtIoStatusStatus { status: 0 },
        information: 0,
    };
    let mut b = [0i64; 13];
    let rc = unsafe { query_binding_by_name(&mut a, &mut ios, b.as_mut_ptr(), 104, 77) };
    if rc != 0
        || ios.information != 104
        || b[0] == 0
        || b[11] != b[0]
        || b[12] != 0
        || windows_child_kind(b[7] as u32) != OpenedChildKind::RegularFile
    {
        return None;
    }
    Some(b[0] as u64)
}
fn local_id(id: FileIdentity) -> u64 {
    u64::from_le_bytes(id.stable_bytes()[8..].try_into().unwrap())
}
fn by_reference(
    base: &File,
    n: &OsStr,
    parent: FileIdentity,
) -> io::Result<Option<(File, FileIdentity)>> {
    use std::os::windows::io::FromRawHandle;

    let Some(key) = bound_id(base, n) else {
        return Ok(None);
    };
    let desc = FileRef {
        size: 24,
        kind: 0,
        key: [key, 0],
    };
    let h = unsafe {
        open_file_by_id(
            base.as_raw_handle(),
            &desc,
            0x80100080,
            7,
            std::ptr::null_mut(),
            0x00200000,
        )
    };
    if h as isize == -1 {
        return Ok(None);
    }
    let f = unsafe { File::from_raw_handle(h) };
    let info = windows_file_information(&f)?;
    let id = identity_from_information(&info);
    if windows_child_kind(info.dwFileAttributes) != OpenedChildKind::RegularFile
        || local_id(id) != key
        || id.stable_bytes()[..8] != parent.stable_bytes()[..8]
        || bound_id(base, n) != Some(key)
    {
        return Err(changed());
    }
    Ok(Some((f, id)))
}
fn resume(
    view: &View,
    name: &OsStr,
    expected: FileIdentity,
    watch: ObservationHandle,
) -> Option<SourceFile> {
    let slot = w::again(watch, false)?;
    let base = view.0.current().ok()?;
    if bound_id(&base, name)? != local_id(expected) {
        return None;
    }
    let f = (slot.pin)()?;
    let info = windows_file_information(&*f).ok()?;
    if identity_from_information(&info) != expected
        || windows_child_kind(info.dwFileAttributes) != OpenedChildKind::RegularFile
        || !slot.watch.check()
    {
        return None;
    }
    let node = Node {
        parent: Some(view.0.clone()),
        name: name.to_owned(),
        path: view.0.path.join(name),
        id: expected,
        dir: false,
        hold: Handle::Watch(slot),
        recovered: Default::default(),
    };
    Some(SourceFile::from_port(View(Arc::new(node))))
}

impl RetainedDirectoryCapability {
    pub(crate) fn observation(
        &self,
    ) -> Option<unica_source_contract::read::DirectoryObservationGuard> {
        use std::os::windows::fs::OpenOptionsExt;
        let f = if let Some(edge) = self.parent.as_ref() {
            fs::File::from(
                open_relative_child_handle(
                    &edge.directory.retained.directory,
                    &edge.name,
                    0x120081,
                    0,
                    1,
                    0x00200001,
                    7,
                    None,
                )
                .ok()?,
            )
        } else {
            fs::OpenOptions::new()
                .access_mode(0x120081)
                .share_mode(7)
                .custom_flags(0x42200000)
                .open(&self.path)
                .ok()?
        };
        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record_validation(self.path());
        if file_identity(&f).ok()? != self.identity() {
            return None;
        }
        let flags = relative_child_object_attributes(&self.retained.directory).ok()? | 0x1000;
        let (check, pin) = crate::platform::name_oplocks::directory(f)?;
        #[cfg(any(test, feature = "test-support"))]
        let path = self.path().to_owned();
        Some((
            check,
            std::sync::Arc::new(move |name| {
                #[cfg(any(test, feature = "test-support"))]
                retained_read_probe::record_validation(&path.join(name));
                named(&*pin()?, name, flags)
            }),
        ))
    }
    pub(crate) fn binding_key(&self) -> Option<unica_source_contract::read::DirectoryBinding> {
        use std::os::windows::io::AsRawHandle;
        #[cfg(any(test, feature = "test-support"))]
        retained_read_probe::record_validation(self.path());
        let mut io = NtIoStatusBlock {
            status: NtIoStatusStatus { status: 0 },
            information: 0,
        };
        let mut buf = [0i64; 13];
        let rc = unsafe {
            query_binding_by_handle(
                self.retained.directory.as_raw_handle(),
                &mut io,
                buf.as_mut_ptr(),
                104,
                77,
            )
        };
        binding_fields(rc, io.information, buf)
    }
}

#[link(name = "ntdll")]
unsafe extern "system" {
    #[link_name = "NtQueryInformationFile"]
    fn query_binding_by_handle(
        h: *mut std::ffi::c_void,
        io: *mut NtIoStatusBlock,
        b: *mut i64,
        len: u32,
        class: u32,
    ) -> i32;
}
fn binding_fields(rc: i32, n: usize, b: [i64; 13]) -> Option<[i64; 9]> {
    if rc != 0 || n != 104 {
        return None;
    }
    validate_directory_attributes(b[7] as u32).ok()?;
    Some([
        b[0],
        b[1],
        b[3],
        b[4],
        b[6],
        b[7] as u32 as i64,
        b[10],
        b[11],
        b[12],
    ])
}

type NameQuery = unsafe extern "system" fn(
    *mut NtObjectAttributes,
    *mut NtIoStatusBlock,
    *mut i64,
    u32,
    u32,
) -> i32;
fn by_name_api() -> Option<NameQuery> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    static QUERY: std::sync::OnceLock<Option<NameQuery>> = std::sync::OnceLock::new();
    *QUERY.get_or_init(|| unsafe {
        let module = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
        if module.is_null() {
            return None;
        }
        let address = GetProcAddress(module, c"NtQueryInformationByName".as_ptr().cast())?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            NameQuery,
        >(address))
    })
}
unsafe fn query_binding_by_name(
    a: *mut NtObjectAttributes,
    io: *mut NtIoStatusBlock,
    b: *mut i64,
    len: u32,
    class: u32,
) -> i32 {
    by_name_api().map_or(-1, |f| unsafe { f(a, io, b, len, class) })
}
pub(super) fn supported(cap: &RetainedDirectoryCapability) -> bool {
    if !w::available() {
        return false;
    }
    by_name_api().is_some()
        && windows_history::verify_local_ntfs(&cap.retained.directory).is_ok()
        && cap.binding_key().is_some()
}

/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
#[test]
fn name_reader_reopens_only_the_bound_file_after_a_break_before_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap();
    let file = path.join("A.xml");
    std::fs::write(&file, b"initial").unwrap();
    let cap = RetainedDirectoryCapability::open(&path).unwrap();
    let view = View::root(&cap);
    let source = view.regular(OsStr::new("A.xml")).unwrap();
    let Some(watch) = source.observation() else {
        // The ordinary path applies on filesystems without RH support.
        assert_eq!(source.read_bounded(32).unwrap(), b"initial");
        return;
    };
    let mut stream = source.try_clone_file().unwrap();
    watch.release();
    source.validate_named_identity_relative().unwrap();
    assert!(source.observation().is_none());
    std::fs::write(&file, b"current contents").unwrap();
    let mut bytes = [0; 7];
    stream.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"current");
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b" contents");
    assert_eq!(source.read_bounded(32).unwrap(), b"current contents");
    assert!(source.stamp().is_ok());
    drop(stream);
    std::fs::rename(&file, path.join("Old.xml")).unwrap();
    std::fs::write(&file, b"replacement").unwrap();
    assert!(source.read_bounded(32).is_err());
    assert!(source.stamp().is_err());
}
