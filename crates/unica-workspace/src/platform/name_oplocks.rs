//! Read-handle oplocks for the local NTFS name catalog. The caller also checks completion directly.
//! No request holds the lock while the actor does I/O or waits for another process.
use std::{
    cell::UnsafeCell,
    ffi::c_void,
    fs::File,
    os::windows::io::{AsRawHandle, FromRawHandle},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, OnceLock, Weak,
    },
    thread,
};
type H = *mut c_void;
use unica_source_contract::read::{ObservationHandle as Check, SourceObservation, WeakObservation};
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(attr: H, manual: i32, initial: i32, name: *const u16) -> H;
    fn WaitForSingleObject(h: H, ms: u32) -> u32;
    fn DeviceIoControl(
        f: H,
        ctl: u32,
        req: *const u32,
        len: u32,
        out: *mut u32,
        sz: u32,
        n: *mut u32,
        ov: *mut usize,
    ) -> i32;
    fn GetOverlappedResult(f: H, ov: *mut usize, n: *mut u32, wait: i32) -> i32;

    fn GetLastError() -> u32;
}
// Stable storage for REQUEST_OPLOCK_INPUT_BUFFER, REQUEST_OPLOCK_OUTPUT_BUFFER
// and OVERLAPPED (64-bit Windows only). The kernel may access these until
// completion, including after a caller drops the last file handle.
#[repr(C)]
struct Blocks {
    req: [u32; 3],
    out: [u32; 6],
    ov: [usize; 4],
}
struct Pending {
    file: Arc<File>,
    blocks: Option<Storage>,
}
impl Pending {
    fn ov(&self) -> *mut usize {
        unsafe { std::ptr::addr_of_mut!((*self.blocks.as_ref().unwrap().get()).ov).cast() }
    }
    fn pending(&self) -> bool {
        unsafe {
            GetOverlappedResult(self.file.as_raw_handle(), self.ov(), &mut 0, 0) == 0
                && GetLastError() == 996
        }
    }
}
type Storage = Box<UnsafeCell<Blocks>>;
static RETIRED: Mutex<Vec<Storage>> = Mutex::new(Vec::new());
fn io_complete(blocks: &Storage) -> bool {
    // Win64 HasOverlappedIoCompleted. The kernel owns the OVERLAPPED until completion.
    unsafe {
        AtomicUsize::from_ptr(std::ptr::addr_of_mut!((*blocks.get()).ov[0])).load(Ordering::Acquire)
            != 0x103
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        // The final handle close releases the oplock. Retain the buffers independently.
        let b = self
            .blocks
            .take()
            .expect("pending observation owns its buffers");
        if !io_complete(&b) {
            RETIRED.lock().unwrap_or_else(|e| e.into_inner()).push(b)
        }
    }
}

struct Entry(Mutex<Option<Pending>>, Option<Mutex<Vec<WeakObservation>>>);
impl Entry {
    fn subtree(&self) {
        if let Some(lock) = &self.1 {
            let children = std::mem::take(&mut *lock.lock().unwrap());
            for child in children.into_iter().rev().filter_map(|x| x.upgrade()) {
                child.release()
            }
        }
    }
}
impl SourceObservation for Entry {
    fn children(&self, edges: Vec<WeakObservation>) {
        if let Some(lock) = &self.1 {
            *lock.lock().unwrap() = edges;
        }
    }
    fn release(&self) {
        let p = self.0.lock().unwrap().take();
        if p.is_some() {
            self.subtree();
            drop(p)
        }
    }
    fn check(&self) -> bool {
        if !available() {
            self.release();
            return false;
        }
        let Ok(mut slot) = self.0.lock() else {
            return false;
        };
        let Some(p) = slot.as_ref() else { return false };
        if p.pending() {
            return true;
        }
        // A break can only evict. Never interpret the reason as proof of freshness.
        let finished = slot.take().unwrap();
        drop(slot);
        if self.1.is_some() {
            let mut bytes = 0;
            let rc = unsafe {
                GetOverlappedResult(finished.file.as_raw_handle(), finished.ov(), &mut bytes, 0)
            };
            if rc != 0 && bytes >= 16 {
                let info = unsafe {
                    std::ptr::read_volatile(std::ptr::addr_of!(
                        (*finished.blocks.as_ref().unwrap().get()).out
                    ))
                };
                if info[1] == 3 && info[2] == 1 && info[3] & 1 != 0 {
                    self.subtree();
                }
            }
        }
        drop(finished);
        false
    }
}
use std::sync::atomic::AtomicBool;
static UNAVAILABLE: AtomicBool = AtomicBool::new(false);
pub(crate) fn available() -> bool {
    !UNAVAILABLE.load(Ordering::Acquire)
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn WaitForMultipleObjects(n: u32, events: *const usize, all: i32, ms: u32) -> u32;
}
struct Group {
    event: std::os::windows::io::OwnedHandle,
    list: Mutex<Vec<Weak<Entry>>>,
    dirty: AtomicBool,
}
impl Group {
    fn scan(&self) {
        self.dirty.store(false, Ordering::Release);
        let mut list = std::mem::take(&mut *self.list.lock().unwrap());
        list.retain(|w| w.upgrade().is_some_and(|x| x.check()));
        let mut added = self.list.lock().unwrap();
        list.append(&mut added);
        *added = list;
    }
}
static NEXT: AtomicUsize = AtomicUsize::new(0);
// A single owner scans each group, including on wait failure. No event
// escapes initialization until the worker has been started successfully.
const GROUP_COUNT: usize = 64; // MAXIMUM_WAIT_OBJECTS
fn create_groups(
    mut event: impl FnMut() -> Option<std::os::windows::io::OwnedHandle>,
) -> Option<Vec<Group>> {
    (0..GROUP_COUNT)
        .map(|_| {
            Some(Group {
                event: event()?,
                list: Mutex::default(),
                dirty: AtomicBool::new(false),
            })
        })
        .collect()
}

fn new_event() -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::OwnedHandle;
    // SAFETY: unnamed auto-reset event, no inherited handle.
    let event = unsafe { CreateEventW(std::ptr::null_mut(), 0, 0, std::ptr::null()) };
    if event.is_null() {
        return None;
    }
    // SAFETY: CreateEventW returned one owned, non-null handle.
    Some(unsafe { OwnedHandle::from_raw_handle(event) })
}

fn retire_groups(groups: &[Group]) {
    for group in groups {
        let entries = std::mem::take(&mut *group.list.lock().unwrap());
        for entry in entries.into_iter().filter_map(|x| x.upgrade()) {
            entry.release();
        }
    }
}

// A failed wait invalidates every observation, including quiet groups.
fn fail_wait(groups: &[Group], unavailable: &AtomicBool) {
    unavailable.store(true, Ordering::Release);
    retire_groups(groups);
}
fn service(groups: &[Group]) {
    let ids = groups
        .iter()
        .map(|g| g.event.as_raw_handle() as usize)
        .collect::<Vec<_>>();
    let mut budget = 0;
    loop {
        // SAFETY: the owner retains all GROUP_COUNT events throughout the wait.
        let rc = unsafe { WaitForMultipleObjects(GROUP_COUNT as u32, ids.as_ptr(), 0, 12) };
        if let Some(g) = groups.get(rc as usize) {
            g.scan()
        } else if rc != 258 {
            fail_wait(groups, &UNAVAILABLE);
            // Readers holding a pin can complete after the last group drains.
            // Keep reaping their kernel buffers without starting new requests.
            loop {
                RETIRED.lock().unwrap().retain(|x| !io_complete(x));
                thread::sleep(std::time::Duration::from_millis(200));
            }
        }
        budget += 1;
        if rc == 258 || budget >= 16 {
            budget = 0;
            RETIRED.lock().unwrap().retain(|x| !io_complete(x));
            for g in groups {
                // A concurrent submission can reset an event. Scan dirty groups
                // even if the corresponding wakeup has already been consumed.
                if g.dirty.load(Ordering::Acquire)
                    || unsafe { WaitForSingleObject(g.event.as_raw_handle(), 0) } == 0
                {
                    g.scan()
                }
            }
        }
    }
}
fn hub() -> Option<&'static Group> {
    static HUB: OnceLock<Option<Arc<Vec<Group>>>> = OnceLock::new();
    let groups = HUB
        .get_or_init(|| {
            let groups = Arc::new(create_groups(new_event)?);
            let worker = Arc::clone(&groups);
            thread::Builder::new()
                .name("name-oplocks".into())
                .spawn(move || service(&worker))
                .ok()?;
            Some(groups)
        })
        .as_ref()?;
    Some(&groups[NEXT.fetch_add(1, Ordering::Relaxed) % groups.len()])
}

// A request thread may exit after replying. Submit asynchronous I/O from
// a persistent issuer; service breaks on a different, independent thread.
pub(crate) fn directory(file: File) -> Option<(Check, Pin)> {
    let entry = arm_entry(file, true)?;
    let pin = pin_for(entry.clone());
    Some((entry, pin))
}

fn pin_for(entry: Arc<Entry>) -> Pin {
    Arc::new(move || {
        let slot = entry.0.lock().ok()?;
        slot.as_ref()
            .filter(|p| p.pending())
            .map(|p| Arc::clone(&p.file))
    })
}
fn arm_entry(file: File, dir: bool) -> Option<Arc<Entry>> {
    use std::sync::mpsc::{channel, sync_channel, Sender, SyncSender};
    // resource-limit: find.observation-queue
    // class: concurrency
    // unit: count
    // scope: process
    // value: 8
    // resource: Очередь установки наблюдений над источниками поиска.
    // status: unproven
    // origin: #2841
    // problem: Задержка установки наблюдения при одновременных запросах.
    // on-reach: Для очередного объекта остаётся обычное чтение с проверкой.
    const QUEUE_CAPACITY: usize = 8;
    type Job = (Weak<Mutex<Option<File>>>, bool, Sender<Option<Arc<Entry>>>);
    static ISSUER: OnceLock<Option<SyncSender<Job>>> = OnceLock::new();
    let tx = ISSUER
        .get_or_init(|| {
            let (tx, rx) = sync_channel::<Job>(QUEUE_CAPACITY);
            thread::Builder::new()
                .name("name-oplock-issuer".into())
                .spawn(move || {
                    for (f, d, reply) in rx {
                        // A cancelled caller drops its file even if the issuer stalls.
                        if let Some(file) = f.upgrade() {
                            let _ =
                                reply.send(file.lock().unwrap().take().and_then(|f| issue(f, d)));
                        }
                    }
                })
                .ok()?;
            Some(tx)
        })
        .as_ref()?;
    let (done, take) = channel();
    let queued = Arc::new(Mutex::new(Some(file)));
    tx.try_send((Arc::downgrade(&queued), dir, done)).ok()?;
    loop {
        if stopped() || !available() {
            return None;
        }
        match take.recv_timeout(std::time::Duration::from_millis(5)) {
            Ok(issued) => return issued,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
        }
    }
}
fn issue(file: File, dir: bool) -> Option<Arc<Entry>> {
    if !available() {
        return None;
    }
    let hub = hub()?;
    let raw = file.as_raw_handle();
    let blocks = Box::new(UnsafeCell::new(Blocks {
        req: [(12 << 16) | 1, 3, 1],
        out: [0; 6],
        ov: [0, 0, 0, hub.event.as_raw_handle() as usize],
    }));
    // Issuing even a failed request can reset the shared event.
    struct Rescan(&'static Group);
    impl Drop for Rescan {
        fn drop(&mut self) {
            self.0.dirty.store(true, Ordering::Release)
        }
    }
    let _on_return = Rescan(hub);
    let b = blocks.get();
    unsafe {
        if DeviceIoControl(
            raw,
            0x90240,
            std::ptr::addr_of!((*b).req).cast(),
            12,
            std::ptr::addr_of_mut!((*b).out).cast(),
            24,
            &mut 0,
            std::ptr::addr_of_mut!((*b).ov).cast(),
        ) != 0
            || GetLastError() != 997
        {
            return None;
        }
    }
    let entry = Arc::new(Entry(
        Mutex::new(Some(Pending {
            file: Arc::new(file),
            blocks: Some(blocks),
        })),
        dir.then(Mutex::default),
    ));
    hub.list.lock().ok()?.push(Arc::downgrade(&entry));
    if !entry.check() {
        return None;
    }
    Some(entry)
}

type Stop = Box<dyn Fn() -> bool>;
thread_local! {
    static STOP: std::cell::RefCell<Option<Stop>> = const { std::cell::RefCell::new(None) };
}
pub(crate) fn stopped() -> bool {
    STOP.with(|s| s.borrow().as_ref().is_some_and(|check| check()))
}
pub struct WalkGuard(Option<Stop>);
impl Drop for WalkGuard {
    fn drop(&mut self) {
        STOP.replace(self.0.take());
    }
}
pub fn begin_work(check: Stop) -> WalkGuard {
    WalkGuard(STOP.replace(Some(check)))
}
pub(crate) type Pin = Arc<dyn Fn() -> Option<Arc<File>> + Send + Sync>;
#[derive(Clone)]
pub(crate) struct Slot {
    pub(crate) watch: Check,
    pub(crate) pin: Pin,
    node: Arc<Entry>,
}
impl Slot {
    pub(crate) fn add(&self, c: &Self) {
        if let Some(lock) = &self.node.1 {
            let mut children = lock.lock().unwrap();
            children.push(Arc::downgrade(&c.watch));
        }
        if !self.watch.check() {
            c.watch.release()
        }
    }
}
pub(crate) fn work(file: File, dir: bool, short: bool) -> Option<Slot> {
    let node = if short {
        issue(file, dir)
    } else {
        arm_entry(file, dir)
    }?;
    Some(Slot {
        watch: node.clone(),
        pin: pin_for(node.clone()),
        node,
    })
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn ReadFile(h: H, buf: *mut u8, len: u32, n: *mut u32, ov: *mut usize) -> i32;
    fn CancelIoEx(h: H, ov: *mut usize) -> i32;
}
// Do not remember a transient failure to allocate a handle on this thread.
fn read_event(
    cell: &std::cell::OnceCell<File>,
    create: impl FnOnce() -> std::io::Result<File>,
) -> std::io::Result<&File> {
    if cell.get().is_none() {
        let _ = cell.set(create()?);
    }
    Ok(cell.get().expect("a successful event is retained"))
}

pub(crate) fn read_at(
    file: &File,
    buf: &mut [u8],
    start: u64,
    watch: &Check,
) -> std::io::Result<usize> {
    use std::io;
    thread_local! {
        static EVENT: std::cell::OnceCell<File> = const { std::cell::OnceCell::new() };
    }
    EVENT.with(|event| {
        let ev = read_event(event, || {
            // SAFETY: an unnamed manual-reset event belongs to this reader.
            let handle = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, std::ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: transfer ownership of the fresh handle exactly once.
            Ok(unsafe { File::from_raw_handle(handle) })
        })?
        .as_raw_handle();
        let mut ov = [0usize, 0, start as usize, ev as usize];
        let mut got = 0;
        let h = file.as_raw_handle();
        unsafe {
            let rc = ReadFile(
                h,
                buf.as_mut_ptr(),
                buf.len().min(65536) as u32,
                std::ptr::null_mut(),
                ov.as_mut_ptr(),
            );
            if rc == 0 {
                match GetLastError() {
                    38 => return Ok(0),
                    997 => {}
                    _ => return Err(io::Error::last_os_error()),
                }
                while WaitForSingleObject(ev, 2) == 258 {
                    if !watch.check() || stopped() {
                        let _ = CancelIoEx(h, ov.as_mut_ptr());
                        break;
                    }
                }
            }
            if GetOverlappedResult(h, ov.as_mut_ptr(), &mut got, 1) == 0 {
                if GetLastError() == 38 {
                    return Ok(0);
                }
                return Err(io::Error::last_os_error());
            }
        }
        Ok(got as usize)
    })
}

pub(crate) fn again(watch: Check, dir: bool) -> Option<Slot> {
    let node = (watch as Arc<dyn std::any::Any + Send + Sync>)
        .downcast::<Entry>()
        .ok()?;
    if !node.check() || node.1.is_some() != dir {
        return None;
    }
    Some(Slot {
        watch: node.clone(),
        pin: pin_for(node.clone()),
        node,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn read_event_retries_after_a_temporary_failure() {
        let slot = std::cell::OnceCell::new();
        let err = read_event(&slot, || Err(std::io::Error::from_raw_os_error(4))).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(4));
        let handle = read_event(&slot, || Ok(File::from(new_event().unwrap())))
            .unwrap()
            .as_raw_handle();
        assert_eq!(
            read_event(&slot, || panic!("event already cached"))
                .unwrap()
                .as_raw_handle(),
            handle
        );
    }
    #[test]
    fn incomplete_event_set_is_never_published() {
        let mut created = 0;
        let groups = create_groups(|| {
            created += 1;
            if created == 3 {
                None
            } else {
                new_event()
            }
        });
        assert!(groups.is_none());
        assert_eq!(created, 3);
    }

    #[test]
    fn failed_wait_releases_live_files_and_stops_reuse() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("entry.xml");
        std::fs::write(&path, b"first").unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(7)
            .custom_flags(0x40000000)
            .open(&path)
            .unwrap();
        let Some(guard) = arm_entry(file, false) else {
            // The host may not support oplocks. Exercise a closed registry as well.
            let failed = AtomicBool::new(false);
            fail_wait(&[], &failed);
            assert!(failed.load(Ordering::Acquire));
            return;
        };
        let groups = create_groups(new_event).unwrap();
        groups
            .last()
            .unwrap()
            .list
            .lock()
            .unwrap()
            .push(Arc::downgrade(&guard));
        let failed = AtomicBool::new(false);
        fail_wait(&groups, &failed);
        assert!(failed.load(Ordering::Acquire));
        assert!(guard.0.lock().unwrap().is_none());
        assert!(!guard.check());
        std::fs::rename(path, dir.path().join("renamed.xml")).unwrap();
    }
}
