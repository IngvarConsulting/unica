use super::*;
use crate::desk::classify_failure;
use crate::shared::DeliveryFailureClass;
use crate::{HostTarget, RuntimeInstaller, RuntimeManifest};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::ErrorKind;
use std::sync::mpsc;
use std::time::Instant;

const FILE: &[u8] = b"0123456789";
const WAIT: Duration = Duration::from_secs(5);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        Self(scratch("response"))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(self.0.parent().unwrap()).unwrap();
    }
}

struct AfterSeven<'a> {
    observer: &'a dyn DownloadObserver,
    notify: mpsc::Sender<()>,
}

impl DownloadObserver for AfterSeven<'_> {
    fn transferred(&self, received: u64, total: Option<u64>) {
        self.observer.transferred(received, total);
        if received == 7 {
            let _ = self.notify.send(());
        }
    }
}

/// Один запрос на явное обращение. Внутренний transfer получает настоящий
/// сетевой ответ, путь и наблюдателя передаёт вызывающий.
#[derive(Clone, Copy)]
struct Reply<'a> {
    offset: u64,
    head: &'a str,
    body: &'a [u8],
    extra_after_seven: bool,
}

impl<'a> Reply<'a> {
    const fn new(offset: u64, head: &'a str, body: &'a [u8]) -> Self {
        Self {
            offset,
            head,
            body,
            extra_after_seven: false,
        }
    }

    fn send(&self, listener: TcpListener, written: mpsc::Receiver<()>) {
        listener.set_nonblocking(true).unwrap();
        let start = Instant::now();
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(err) if err.kind() == ErrorKind::WouldBlock && start.elapsed() < WAIT => {
                    thread::park_timeout(Duration::from_millis(5));
                }
                Err(err) => panic!("missing request: {err}"),
            }
        };
        drop(listener);
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        stream.set_write_timeout(Some(WAIT)).unwrap();
        let mut ranges = Vec::new();
        for line in BufReader::new(&stream).lines() {
            let line = line.unwrap();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("range") {
                    ranges.push(value.trim().to_owned());
                }
            }
        }

        let expected = (self.offset > 0).then(|| format!("bytes={}-", self.offset));
        assert_eq!(ranges, expected.as_slice());
        let mut response =
            format!("HTTP/1.1 {}\r\nConnection: close\r\n\r\n", self.head).into_bytes();
        response.extend_from_slice(self.body);
        stream.write_all(&response).unwrap();
        if self.extra_after_seven {
            written.recv_timeout(WAIT).expect("prefix was not saved");
            stream.write_all(b"!").unwrap();
        }
    }

    fn transfer(&self, path: &Path, observer: &dyn DownloadObserver) -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/asset?key=private-value",
            listener.local_addr().unwrap()
        );
        let (notify, written) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(move || self.send(listener, written));
            local().transfer(&url, path, &AfterSeven { observer, notify })
        })
    }
}

impl Downloader for Reply<'_> {
    fn download(&self, _url: &str, path: &Path, observer: &dyn DownloadObserver) -> Result<()> {
        self.transfer(path, observer)
    }
}

const SHORT: Reply<'_> = Reply::new(
    4,
    "206 Partial Content\r\nContent-Range: bytes 4-6/10\r\nContent-Length: 3",
    b"456",
);
const TAIL: Reply<'_> = Reply::new(
    7,
    "206 Partial Content\r\nContent-Range: bytes 7-9/10\r\nContent-Length: 3",
    b"789",
);

fn assert_progress(watched: Watched, start: u64, end: u64, total: Option<u64>) {
    let events = watched.seen.into_inner().unwrap();
    assert_eq!(events.first(), Some(&(start, total)), "{events:?}");
    assert_eq!(events.last(), Some(&(end, total)), "{events:?}");
    assert!(events.iter().all(|(_, size)| *size == total), "{events:?}");
    assert!(
        events.windows(2).all(|pair| pair[0].0 <= pair[1].0),
        "{events:?}"
    );
}

fn assert_incomplete(error: BootstrapError) {
    let failure = classify_failure(error);
    assert_eq!(failure.class(), DeliveryFailureClass::Network);
    let diagnostic = failure.legacy_diagnostic();
    for detail in ["incomplete", "7 of 10 bytes", "run again"] {
        assert!(diagnostic.contains(detail), "{detail}: {diagnostic}");
    }
    assert!(!diagnostic.contains("private-value"), "{diagnostic}");
}

/// rule: INV.PKG.DOWNLOAD-PROGRESS-RECOVERY
/// rule: INV.PKG.RESUMABLE-DOWNLOAD
#[test]
fn a_short_range_survives_until_the_next_explicit_request() {
    for completion in [
        TAIL,
        Reply::new(7, "200 OK\r\nContent-Length: 10", FILE),
        Reply::new(7, "200 OK", FILE),
    ] {
        let scratch = Scratch::new();
        let path = &scratch.0;
        fs::write(path, &FILE[..4]).unwrap();

        let watched = Watched::default();
        let error = SHORT
            .transfer(path, &watched)
            .expect_err("three bytes do not finish the file");
        assert_incomplete(error);
        assert_progress(watched, 4, 7, Some(10));
        assert_eq!(fs::read(path).unwrap(), FILE[..7]);

        let watched = Watched::default();
        completion.transfer(path, &watched).unwrap();
        let start = if completion.head.starts_with("206") {
            7
        } else {
            0
        };
        let total = completion.head.contains("Content-Length").then_some(10);
        assert_progress(watched, start, 10, total);
        assert_eq!(fs::read(path).unwrap(), FILE);
    }
}

/// rule: INV.PKG.DOWNLOAD-PROGRESS-RECOVERY
#[test]
fn one_byte_is_a_valid_range_but_not_the_rest_of_the_file() {
    let scratch = Scratch::new();
    fs::write(&scratch.0, &FILE[..4]).unwrap();
    let watched = Watched::default();
    let reply = Reply::new(
        4,
        "206 Partial Content\r\nContent-Range: bytes 4-4/10",
        b"4",
    );
    let result = reply.transfer(&scratch.0, &watched);

    assert_progress(watched, 4, 5, Some(10));
    assert_eq!(fs::read(&scratch.0).unwrap(), FILE[..5]);
    assert_eq!(result.unwrap_err().failure(), Failure::Network);
}

/// rule: INV.PKG.RESUMABLE-DOWNLOAD
#[test]
fn only_the_full_size_in_the_range_is_a_known_total() {
    for (size, total) in [("10", Some(10)), ("*", None)] {
        for length in ["", "\r\nContent-Length: 6"] {
            let head = format!("206 Partial Content\r\nContent-Range: Bytes 4-9/{size}{length}");
            let scratch = Scratch::new();
            fs::write(&scratch.0, &FILE[..4]).unwrap();
            let watched = Watched::default();
            let result = Reply::new(4, &head, &FILE[4..]).transfer(&scratch.0, &watched);
            if total.is_some() {
                result.unwrap();
            } else {
                assert_eq!(result.unwrap_err().failure(), Failure::Network);
            }
            assert_progress(watched, 4, 10, total);
            assert_eq!(fs::read(&scratch.0).unwrap(), FILE);
        }
    }
}

/// rule: INV.PKG.RESUMABLE-DOWNLOAD
#[test]
fn an_interrupted_range_keeps_the_received_prefix_even_without_content_length() {
    for size in ["10", "*"] {
        for length in ["\r\nContent-Length: 6", ""] {
            let head = format!("206 Partial Content\r\nContent-Range: bytes 4-9/{size}{length}");
            let scratch = Scratch::new();
            fs::write(&scratch.0, &FILE[..4]).unwrap();
            let watched = Watched::default();
            let error = Reply::new(4, &head, b"456")
                .transfer(&scratch.0, &watched)
                .unwrap_err();

            assert_eq!(error.failure(), Failure::Network);
            assert_eq!(fs::read(&scratch.0).unwrap(), FILE[..7]);
            assert_progress(watched, 4, 7, (size == "10").then_some(10));
            if size == "10" {
                assert_incomplete(error);
            }
            TAIL.transfer(&scratch.0, &SilentDownload).unwrap();
            assert_eq!(fs::read(&scratch.0).unwrap(), FILE);
        }
    }
}

/// rule: INV.PKG.RESUMABLE-DOWNLOAD
#[test]
fn excess_bytes_are_refused_even_when_sent_after_the_declared_range() {
    for delayed in [false, true] {
        let scratch = Scratch::new();
        fs::write(&scratch.0, &FILE[..4]).unwrap();
        let body: &[u8] = if delayed { b"456" } else { b"456!" };
        let mut reply = Reply::new(
            4,
            "206 Partial Content\r\nContent-Range: bytes 4-6/10",
            body,
        );
        reply.extra_after_seven = delayed;
        let watched = Watched::default();
        let error = reply.transfer(&scratch.0, &watched).unwrap_err();

        assert_eq!(error.failure(), Failure::Network);
        assert!(error.to_string().contains("exceed"), "{error}");
        assert_progress(watched, 4, 7, Some(10));
        assert_eq!(fs::read(&scratch.0).unwrap(), FILE[..7]);
    }
}

/// rule: INV.PKG.RESUMABLE-DOWNLOAD
#[test]
fn an_unusable_range_never_changes_the_original_prefix() {
    for range in [
        "",
        "bytes 5-7/10",
        "bytes 3-5/10",
        "bytes 4-3/10",
        "bytes 4-6/6",
        "bytes 4-7/10",
        "bytes 4-6",
        "bytes +4-6/10",
        "items 4-6/10",
        "private-header",
        "bytes 4-18446744073709551615/*",
        "bytes 4-6/18446744073709551616",
    ] {
        let scratch = Scratch::new();
        fs::write(&scratch.0, &FILE[..4]).unwrap();
        let mut head = String::from("206 Partial Content\r\nContent-Length: 3");
        if !range.is_empty() {
            head.push_str(&format!("\r\nContent-Range: {range}"));
        }
        let error = Reply::new(4, &head, b"456")
            .transfer(&scratch.0, &SilentDownload)
            .unwrap_err();

        assert_eq!(error.failure(), Failure::Network, "{range}");
        assert_eq!(fs::read(&scratch.0).unwrap(), FILE[..4], "{range}");
        assert!(!error.to_string().contains("private-"), "{error}");
    }
}

#[test]
fn a_range_without_a_requested_prefix_is_a_network_error() {
    let scratch = Scratch::new();
    let reply = Reply::new(
        0,
        "206 Partial Content\r\nContent-Range: bytes 0-2/10",
        b"012",
    );
    let error = reply.transfer(&scratch.0, &SilentDownload).unwrap_err();

    assert_eq!(error.failure(), Failure::Network);
    assert!(!scratch.0.try_exists().unwrap());
}

fn manifest() -> RuntimeManifest {
    let repository = "https://github.com/IngvarConsulting/unica";
    let hash = format!("{:x}", Sha256::digest(FILE));
    let mut core = json!({});
    let mut engine = json!({});
    for host in HostTarget::ALL {
        let target = host.as_str();
        let executable = format!("bin/{target}/{}", host.executable_name());
        let archive = format!("unica-runtime-{target}.tar.gz");
        core[target] = json!({
            "asset": {
                "name": archive, "mediaType": "application/gzip", "sha256": hash,
                "url": format!("{repository}/releases/download/v1/{archive}")
            },
            "files": [{"path": executable, "sha256": hash, "executable": true}],
            "entrypoint": executable
        });
        engine[target] = json!({
            "asset": {
                "name": "engine", "mediaType": "application/octet-stream", "sha256": hash,
                "url": "https://github.com/IngvarConsulting/unica-toolchain/releases/download/v1/engine"
            },
            "files": [{"path": "engine", "sha256": hash}]
        });
    }
    serde_json::from_value(json!({
        "schemaVersion": 2, "pluginVersion": "1",
        "source": {"repository": repository, "commit": "a".repeat(40)},
        "release": {"repository": repository, "tag": "v1"},
        "artifacts": {
            "unica": {"role": "core", "version": "1", "targets": core},
            "engine": {"role": "engine", "version": "1", "targets": engine}
        }
    }))
    .unwrap()
}

fn install(cache: &Path, reply: Reply<'static>) -> Result<PathBuf> {
    RuntimeInstaller::new(cache.to_owned(), "1", Arc::new(reply)).ensure_artifact(
        &manifest(),
        "engine",
        HostTarget::LinuxX64,
        &SilentDownload,
    )
}

/// rule: INV.PKG.DOWNLOAD-PROGRESS-RECOVERY
/// rule: INV.PKG.RESUMABLE-DOWNLOAD
/// rule: INV.PKG.CORRUPT-ARCHIVE-NOT-READY
#[test]
fn the_installer_keeps_an_incomplete_range_but_discards_a_corrupt_complete_file() {
    for corrupt in [false, true] {
        let scratch = Scratch::new();
        let cache = &scratch.0;
        let interrupted = Reply::new(0, "200 OK\r\nContent-Length: 10", b"0123");
        assert_eq!(
            install(cache, interrupted).unwrap_err().failure(),
            Failure::Network
        );
        let partial = fs::read_dir(cache.join(".partial/engine"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(fs::read(&partial).unwrap(), FILE[..4]);

        let error = install(cache, SHORT).unwrap_err();
        assert!(!cache.join("engine").try_exists().unwrap());
        assert_eq!(
            fs::read(&partial).ok().as_deref(),
            Some(&FILE[..7]),
            "{error}"
        );
        assert_incomplete(error);

        if corrupt {
            let bad = Reply {
                body: b"78!",
                ..TAIL
            };
            assert_eq!(
                install(cache, bad).unwrap_err().failure(),
                Failure::Checksum
            );
            assert!(!cache.join("engine").try_exists().unwrap());
        } else {
            let root = install(cache, TAIL).expect("install the verified engine");
            assert!(root.join(".ready.json").is_file());
            assert_eq!(fs::read(root.join("engine")).unwrap(), FILE);
        }
        assert!(!partial.try_exists().unwrap());
    }
}

/// rule: INV.PKG.RESUMABLE-DOWNLOAD
#[test]
fn a_range_past_the_end_still_requires_the_checksum() {
    for bytes in [FILE, b"012345678!" as &[u8]] {
        let scratch = Scratch::new();
        let cache = &scratch.0;
        let interrupted = Reply::new(0, "200 OK\r\nContent-Length: 11", bytes);
        assert_eq!(
            install(cache, interrupted).unwrap_err().failure(),
            Failure::Network
        );

        let refusal = Reply::new(
            10,
            "416 Range Not Satisfiable\r\nContent-Range: bytes */10",
            b"",
        );
        let result = install(cache, refusal);
        if bytes == FILE {
            assert_eq!(fs::read(result.unwrap().join("engine")).unwrap(), FILE);
        } else {
            assert_eq!(result.unwrap_err().failure(), Failure::Checksum);
            assert!(!cache.join("engine").try_exists().unwrap());
        }
    }
}

/// rule: INV.PKG.RESUMABLE-DOWNLOAD
/// rule: INV.PKG.CORRUPT-ARCHIVE-NOT-READY
#[test]
fn an_unknown_total_keeps_the_range_until_the_next_request_confirms_the_end() {
    for head in [
        "206 Partial Content\r\nContent-Range: bytes 4-6/*",
        "206 Partial Content\r\nContent-Range: bytes 4-6/*\r\nContent-Length: 3",
    ] {
        let scratch = Scratch::new();
        let cache = &scratch.0;
        let first = Reply::new(0, "200 OK\r\nContent-Length: 10", b"0123");
        assert_eq!(
            install(cache, first).unwrap_err().failure(),
            Failure::Network
        );
        let short = Reply::new(4, head, b"456");
        assert_eq!(
            install(cache, short).unwrap_err().failure(),
            Failure::Network
        );
        assert!(!cache.join("engine").exists());
        let root = install(cache, TAIL).unwrap();
        assert_eq!(fs::read(root.join("engine")).unwrap(), FILE);
    }
    for tail in [b"456789", b"45678!"] {
        let scratch = Scratch::new();
        let cache = &scratch.0;
        let first = Reply::new(0, "200 OK\r\nContent-Length: 10", b"0123");
        assert_eq!(
            install(cache, first).unwrap_err().failure(),
            Failure::Network
        );
        let unknown = Reply::new(4, "206 Partial Content\r\nContent-Range: bytes 4-9/*", tail);
        assert_eq!(
            install(cache, unknown).unwrap_err().failure(),
            Failure::Network
        );
        assert!(!cache.join("engine").exists());
        let end = Reply::new(
            10,
            "416 Range Not Satisfiable\r\nContent-Range: bytes */10",
            b"",
        );
        let result = install(cache, end);
        if tail == b"456789" {
            assert_eq!(fs::read(result.unwrap().join("engine")).unwrap(), FILE);
        } else {
            assert_eq!(result.unwrap_err().failure(), Failure::Checksum);
            assert!(!cache.join("engine").exists());
        }
    }
}
