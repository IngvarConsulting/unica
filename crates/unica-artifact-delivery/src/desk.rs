//! Exact, producer-owned acquisition and verification of immutable artifacts.
use crate::shared::{
    ArtifactReady, DeliveryFailure, DeliveryFailureClass, DeliveryWorkKey, EngineDeliveryState,
};
use crate::{
    BootstrapError, DeliveryForm, DownloadObserver, Downloader, Failure, HostTarget,
    HttpDownloader, RuntimeInstaller, RuntimeManifest,
};
use serde_json::json;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use unica_work_control::cancellation::CancellationToken;
use unica_work_control::progress::{ProgressEvent, ProgressSink};
use unica_work_control::shared_work::{
    SharedWork, SharedWorkError, SharedWorkLifetime, SharedWorkProgress, SharedWorkSnapshot,
};
/// Ключ, под которым ход доставки едет в `notifications/progress`.
pub const DELIVERY_PROGRESS_META_KEY: &str = "io.unica/deliveryProgress";

/// Как часто вызывающий узнаёт, что доставка идёт.
///
/// Загрузчик считает байты каждые 64 КБ — на быстром канале это сотни сообщений
/// в секунду. Вызывающему столько не нужно, а хосту столько вредно.
const DELIVERY_PROGRESS_STEP: Duration = Duration::from_millis(500);

/// Кто ведёт учёт идущих доставок.
pub struct DeliveryDesk {
    exact: SharedWork<DeliveryWorkKey, ArtifactReady, DeliveryFailure>,
    downloader: Arc<dyn Downloader>,
}

impl Default for DeliveryDesk {
    fn default() -> Self {
        Self {
            exact: SharedWork::new(SharedWorkLifetime::ProducerBound),
            downloader: Arc::new(HttpDownloader::default()),
        }
    }
}

impl DeliveryDesk {
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_downloader_for_test(downloader: Arc<dyn Downloader>) -> Self {
        Self {
            exact: SharedWork::new(SharedWorkLifetime::ProducerBound),
            downloader,
        }
    }
    #[allow(dead_code)] // Canonical daemon handlers join here after durable task handoff.
    pub fn join<W>(
        &self,
        key: DeliveryWorkKey,
        work: W,
    ) -> unica_work_control::shared_work::SharedWorkLease<
        DeliveryWorkKey,
        ArtifactReady,
        DeliveryFailure,
    >
    where
        W: FnOnce(
                unica_work_control::shared_work::SharedWorkProducer,
            ) -> Result<ArtifactReady, DeliveryFailure>
            + Send
            + 'static,
    {
        let expected = key.clone();
        self.exact.join_or_start(key, move |producer| {
            let ready = work(producer)?;
            if ready.identity() != &expected {
                return Err(DeliveryFailure::new(
                    DeliveryFailureClass::Internal,
                    "artifact-ready identity differs from exact delivery key",
                ));
            }
            Ok(ready)
        })
    }

    pub fn request<W>(
        &self,
        key: DeliveryWorkKey,
        work: W,
        window: Duration,
        cancellation: &CancellationToken,
        progress: &dyn ProgressSink,
    ) -> EngineDeliveryState
    where
        W: FnOnce(
                unica_work_control::shared_work::SharedWorkProducer,
            ) -> Result<ArtifactReady, DeliveryFailure>
            + Send
            + 'static,
    {
        self.request_with_poll_step(
            key,
            work,
            Some(window),
            cancellation,
            progress,
            DELIVERY_PROGRESS_STEP,
        )
    }

    fn request_with_poll_step<W>(
        &self,
        key: DeliveryWorkKey,
        work: W,
        window: Option<Duration>,
        cancellation: &CancellationToken,
        progress: &dyn ProgressSink,
        poll_step: Duration,
    ) -> EngineDeliveryState
    where
        W: FnOnce(
                unica_work_control::shared_work::SharedWorkProducer,
            ) -> Result<ArtifactReady, DeliveryFailure>
            + Send
            + 'static,
    {
        let artifact = key.artifact().to_string();
        let lease = self.join(key, work);
        let deadline = window.map(|window| {
            Instant::now()
                + if lease.started_here() {
                    window
                } else {
                    Duration::ZERO
                }
        });
        loop {
            let remaining = deadline
                .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                .unwrap_or(poll_step);
            let cancelled_before_wait = cancellation.is_cancelled();
            let wait = if cancelled_before_wait {
                Duration::ZERO
            } else {
                remaining.min(poll_step)
            };
            let snapshot = lease.wait_timeout(wait);
            match snapshot {
                SharedWorkSnapshot::Ready(ready) => return EngineDeliveryState::Ready(ready),
                SharedWorkSnapshot::Failed(error) => {
                    let failure = match &*error {
                        SharedWorkError::Producer(failure) => Arc::clone(failure),
                        SharedWorkError::ProducerPanicked => Arc::new(DeliveryFailure::new(
                            DeliveryFailureClass::Internal,
                            "engine delivery worker panicked",
                        )),
                        SharedWorkError::ProducerSpawnFailed => Arc::new(DeliveryFailure::new(
                            DeliveryFailureClass::Internal,
                            "engine delivery worker could not start",
                        )),
                    };
                    return EngineDeliveryState::Failed {
                        artifact: artifact.clone(),
                        failure,
                    };
                }
                SharedWorkSnapshot::Running {
                    progress: moved,
                    elapsed,
                } => {
                    if cancellation.is_cancelled() {
                        return EngineDeliveryState::Working {
                            artifact: artifact.clone(),
                            received: moved.completed,
                            total: moved.total,
                            poll_interval_ms: poll_hint(moved, elapsed),
                        };
                    }
                    publish_exact(&artifact, moved, progress);
                    if remaining.is_zero() {
                        return EngineDeliveryState::Working {
                            artifact: artifact.clone(),
                            received: moved.completed,
                            total: moved.total,
                            poll_interval_ms: poll_hint(moved, elapsed),
                        };
                    }
                }
            }
        }
    }
}

fn poll_hint(progress: SharedWorkProgress, elapsed: Duration) -> Option<u64> {
    let total = progress.total?;
    if progress.completed == 0 || progress.completed >= total || elapsed.is_zero() {
        return None;
    }
    let remaining =
        (total - progress.completed) as f64 / (progress.completed as f64 / elapsed.as_secs_f64());
    Some((remaining * 1000.0).max(1000.0) as u64)
}

fn publish_exact(artifact: &str, moved: SharedWorkProgress, progress: &dyn ProgressSink) {
    progress.publish(ProgressEvent {
        meta_key: DELIVERY_PROGRESS_META_KEY,
        payload: json!({
            "artifact": artifact,
            "receivedBytes": moved.completed,
            "totalBytes": moved.total,
        }),
        progress: moved.completed as f64,
        total: moved.total.unwrap_or(0) as f64,
        message: match moved.total {
            Some(total) => format!(
                "delivering {artifact}: {} of {total} bytes",
                moved.completed
            ),
            None => format!("delivering {artifact}: {} bytes", moved.completed),
        },
    });
}

/// Progress observed by a canonical waiter is retained until its bounded
/// response is built. The daemon protocol does not stream MCP notifications;
/// the response carries the final observed byte count and total instead.
#[derive(Default)]
pub struct CanonicalDeliveryProgress {
    latest: std::sync::Mutex<Option<ProgressEvent>>,
}

impl ProgressSink for CanonicalDeliveryProgress {
    fn publish(&self, event: ProgressEvent) {
        if let Ok(mut latest) = self.latest.lock() {
            *latest = Some(event);
        }
    }
}

impl CanonicalDeliveryProgress {
    pub fn observed(&self, artifact: &str) -> Option<(u64, Option<u64>)> {
        let latest = self.latest.lock().ok()?;
        let event = latest.as_ref()?;
        if event.meta_key != DELIVERY_PROGRESS_META_KEY
            || event.payload["artifact"].as_str()? != artifact
        {
            return None;
        }
        Some((
            event.payload["receivedBytes"].as_u64()?,
            event.payload["totalBytes"].as_u64(),
        ))
    }
}

/// Что нужно доставить, чтобы у инструмента появился движок.
///
/// Заказ существует только там, где источник известен: в кеше артефактов и в
/// манифесте поставки. Исходный чекаут ни того, ни другого не несёт — там
/// инструменты собирает `scripts/ci/build-unica-tools.py`, и доставке взяться
/// неоткуда.
pub struct EngineOrder {
    artifact: String,
    pub manifest_path: PathBuf,
    cache_root: PathBuf,
}

pub struct PreparedEngineOrder {
    artifact: String,
    manifest: RuntimeManifest,
    host: HostTarget,
    cache_root: PathBuf,
    identity: DeliveryWorkKey,
}

impl EngineOrder {
    pub fn new(artifact: String, manifest_path: PathBuf, cache_root: PathBuf) -> Self {
        Self {
            artifact,
            manifest_path,
            cache_root,
        }
    }
    pub fn deliver(
        self,
        desk: &DeliveryDesk,
        synchronization_window: impl FnOnce() -> Duration,
        cancellation: &CancellationToken,
        progress: &dyn ProgressSink,
    ) -> EngineDeliveryState {
        self.deliver_with_wait(
            desk,
            || Some(synchronization_window()),
            cancellation,
            progress,
        )
    }

    /// Wait for the verified artifact inside an explicit installation task.
    /// A caller joining an existing download waits for that same result.
    pub fn deliver_to_completion(
        self,
        desk: &DeliveryDesk,
        cancellation: &CancellationToken,
        progress: &dyn ProgressSink,
    ) -> EngineDeliveryState {
        self.deliver_with_wait(desk, || None, cancellation, progress)
    }

    fn deliver_with_wait(
        self,
        desk: &DeliveryDesk,
        synchronization_window: impl FnOnce() -> Option<Duration>,
        cancellation: &CancellationToken,
        progress: &dyn ProgressSink,
    ) -> EngineDeliveryState {
        let order = self;
        let artifact = order.artifact().to_owned();
        let prepared = match order.prepare() {
            Ok(prepared) => prepared,
            Err(failure) => {
                return EngineDeliveryState::Failed {
                    artifact,
                    failure: Arc::new(failure),
                }
            }
        };
        let identity = prepared.identity().clone();
        let window = synchronization_window();
        let downloader = Arc::clone(&desk.downloader);
        match desk.request_with_poll_step(
            identity.clone(),
            move |delivery| prepared.acquire(delivery, downloader),
            window,
            cancellation,
            progress,
            DELIVERY_PROGRESS_STEP,
        ) {
            EngineDeliveryState::Ready(ready) => {
                debug_assert_eq!(ready.identity(), &identity);
                debug_assert!(ready.install_root().is_absolute());
                EngineDeliveryState::Ready(ready)
            }
            state => state,
        }
    }

    pub fn artifact(&self) -> &str {
        &self.artifact
    }

    pub fn prepare(self) -> Result<PreparedEngineOrder, DeliveryFailure> {
        let manifest = RuntimeManifest::load(&self.manifest_path).map_err(classify_failure)?;
        manifest
            .validate(env!("CARGO_PKG_VERSION"))
            .map_err(classify_failure)?;
        let host = HostTarget::current().map_err(classify_failure)?;
        let artifact = manifest
            .artifact(&self.artifact)
            .map_err(classify_failure)?;
        let target = manifest
            .artifact_target(&self.artifact, host)
            .map_err(classify_failure)?;
        let form = match DeliveryForm::of(&target.asset.media_type) {
            Some(DeliveryForm::Archive) => crate::shared::DeliveryFormIdentity::Archive,
            Some(DeliveryForm::ZipArchive) => crate::shared::DeliveryFormIdentity::ZipArchive,
            Some(DeliveryForm::File) => crate::shared::DeliveryFormIdentity::File,
            None => {
                return Err(DeliveryFailure::new(
                    DeliveryFailureClass::Configuration,
                    format!(
                        "artifact {} has unsupported delivery media type {}",
                        self.artifact, target.asset.media_type
                    ),
                ))
            }
        };
        let identity = DeliveryWorkKey::new(
            self.artifact.clone(),
            artifact.version.clone(),
            host.as_str(),
            target.asset.sha256.clone(),
            form,
        )?;
        Ok(PreparedEngineOrder {
            artifact: self.artifact,
            manifest,
            host,
            cache_root: self.cache_root,
            identity,
        })
    }
}

impl PreparedEngineOrder {
    pub fn identity(&self) -> &DeliveryWorkKey {
        &self.identity
    }

    pub fn manifest(&self) -> &RuntimeManifest {
        &self.manifest
    }

    /// Check the installer's first required directory without creating a cache.
    pub fn cache_path_allows_delivery(&self) -> bool {
        if !self.cache_root.is_absolute() {
            return false;
        }
        let locks = self.cache_root.join(crate::cache::DELIVERY_LOCK_DIRECTORY);
        for path in locks.ancestors() {
            match std::fs::metadata(path) {
                Ok(metadata) => return metadata.is_dir(),
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    // A dangling alias is occupied even when its target is absent.
                    if !matches!(std::fs::symlink_metadata(path), Err(error) if error.kind() == ErrorKind::NotFound)
                    {
                        return false;
                    }
                }
                Err(_) => return false,
            }
        }
        false
    }

    /// Доставить артефакт тем же установщиком, что ставит ядро.
    pub fn acquire(
        self,
        delivery: unica_work_control::shared_work::SharedWorkProducer,
        downloader: Arc<dyn Downloader>,
    ) -> Result<ArtifactReady, DeliveryFailure> {
        RuntimeInstaller::new(self.cache_root, env!("CARGO_PKG_VERSION"), downloader)
            .ensure_artifact(
                &self.manifest,
                &self.artifact,
                self.host,
                &WatchingExact(delivery),
            )
            .map_err(classify_failure)
            .and_then(|root| ArtifactReady::new(self.identity, root))
    }
}

pub fn classify_failure(error: BootstrapError) -> DeliveryFailure {
    let class = match error.failure() {
        Failure::Network
            if error.network_failure()
                == Some(unica_network::NetworkFailure::UntrustedCertificate) =>
        {
            DeliveryFailureClass::UntrustedCertificate
        }
        Failure::Network => DeliveryFailureClass::Network,
        Failure::Timeout => DeliveryFailureClass::Timeout,
        Failure::Disk => DeliveryFailureClass::Disk,
        Failure::Checksum => DeliveryFailureClass::Checksum,
        Failure::Configuration => DeliveryFailureClass::Configuration,
        Failure::Internal => DeliveryFailureClass::Internal,
    };
    DeliveryFailure::new(class, error.to_string())
}

struct WatchingExact(unica_work_control::shared_work::SharedWorkProducer);

impl DownloadObserver for WatchingExact {
    fn transferred(&self, received: u64, total: Option<u64>) {
        self.0.report(received, total);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;
    use crate::shared::DeliveryFormIdentity;
    pub fn absolute_install_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("unica-engine-delivery-{name}"));
        assert!(root.is_absolute(), "test install root must be absolute");
        root
    }
    pub fn exact_delivery_key(sha256: char) -> DeliveryWorkKey {
        DeliveryWorkKey::new(
            "archive-tools",
            "1.33.0",
            "darwin-arm64",
            sha256.to_string().repeat(64),
            DeliveryFormIdentity::Archive,
        )
        .expect("valid delivery key")
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{absolute_install_root, exact_delivery_key};
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::thread;
    use unica_work_control::progress::NoopProgressSink;
    const WIDE: Duration = Duration::from_secs(5);
    #[derive(Default)]
    struct Heard {
        events: Mutex<Vec<ProgressEvent>>,
    }

    impl ProgressSink for Heard {
        fn publish(&self, event: ProgressEvent) {
            self.events.lock().expect("events").push(event);
        }
    }

    fn desk() -> DeliveryDesk {
        DeliveryDesk::default()
    }
    /// rule: CTR.APP.EXACT-SHARED-DELIVERY
    #[test]
    fn exact_delivery_progress_is_projected_to_the_owning_waiter() {
        let desk = desk();
        let key = exact_delivery_key('0');
        let release = Arc::new(AtomicBool::new(false));
        let heard = Heard::default();
        let outcome = desk.request(
            key.clone(),
            {
                let release = Arc::clone(&release);
                move |producer| {
                    producer.report(1024, Some(4096));
                    while !release.load(Ordering::SeqCst) {
                        thread::yield_now();
                    }
                    ArtifactReady::new(key, absolute_install_root("progress"))
                }
            },
            Duration::from_millis(20),
            &CancellationToken::new(),
            &heard,
        );
        release.store(true, Ordering::SeqCst);

        assert!(matches!(
            outcome,
            EngineDeliveryState::Working {
                received: 1024,
                total: Some(4096),
                ..
            }
        ));
        let events = heard.events.lock().expect("events");
        assert!(
            !events.is_empty(),
            "the waiting caller must receive progress"
        );
        assert!(events.iter().any(|event| {
            event
                .payload
                .get("receivedBytes")
                .and_then(|value| value.as_u64())
                == Some(1024)
                && event
                    .payload
                    .get("totalBytes")
                    .and_then(|value| value.as_u64())
                    == Some(4096)
                && event.progress == 1024.0
                && event.total == 4096.0
        }));
        assert!(events.iter().all(|event| {
            event.meta_key == DELIVERY_PROGRESS_META_KEY
                && event
                    .payload
                    .get("artifact")
                    .and_then(|value| value.as_str())
                    == Some("archive-tools")
        }));
    }
    /// rule: CTR.APP.EXACT-SHARED-DELIVERY
    #[test]
    fn cancelling_one_delivery_follower_does_not_stop_the_process_owned_producer() {
        let desk = Arc::new(desk());
        let key = exact_delivery_key('9');
        let producers = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let owner = {
            let desk = Arc::clone(&desk);
            let key = key.clone();
            let producers = Arc::clone(&producers);
            let started = Arc::clone(&started);
            let release = Arc::clone(&release);
            thread::spawn(move || {
                desk.request(
                    key.clone(),
                    move |producer| {
                        producers.fetch_add(1, Ordering::SeqCst);
                        started.store(true, Ordering::SeqCst);
                        while !release.load(Ordering::SeqCst) {
                            assert!(
                                !producer.is_cancelled(),
                                "process-owned delivery inherited follower cancellation"
                            );
                            thread::yield_now();
                        }
                        ArtifactReady::new(key, absolute_install_root("owner"))
                    },
                    WIDE,
                    &CancellationToken::new(),
                    &NoopProgressSink,
                )
            })
        };
        while !started.load(Ordering::SeqCst) {
            thread::yield_now();
        }
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let follower = desk.request(
            key,
            |_| panic!("a follower must not start another producer"),
            WIDE,
            &cancelled,
            &NoopProgressSink,
        );
        assert!(matches!(follower, EngineDeliveryState::Working { .. }));

        release.store(true, Ordering::SeqCst);
        assert!(matches!(
            owner.join().unwrap(),
            EngineDeliveryState::Ready(_)
        ));
        assert_eq!(producers.load(Ordering::SeqCst), 1);
    }
    /// rule: CTR.APP.EXACT-SHARED-DELIVERY
    #[test]
    fn pre_cancelled_delivery_returns_before_polling_and_never_publishes_progress() {
        let desk = Arc::new(desk());
        let key = exact_delivery_key('8');
        let producers = Arc::new(AtomicUsize::new(0));
        let progress = Arc::new(Heard::default());
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let requester = {
            let desk = Arc::clone(&desk);
            let key = key.clone();
            let producers = Arc::clone(&producers);
            let progress = Arc::clone(&progress);
            thread::spawn(move || {
                let outcome = desk.request_with_poll_step(
                    key.clone(),
                    move |_| {
                        producers.fetch_add(1, Ordering::SeqCst);
                        started_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        ArtifactReady::new(key, absolute_install_root("pre-cancelled"))
                    },
                    Some(WIDE),
                    &cancelled,
                    progress.as_ref(),
                    Duration::from_secs(30),
                );
                result_tx.send(outcome).unwrap();
            })
        };
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("producer starts independently of the cancelled observer");

        let early = result_rx.recv_timeout(Duration::from_secs(2));
        if early.is_err() {
            release_tx.send(()).unwrap();
            requester.join().unwrap();
            panic!("a pre-cancelled observer entered the injected 30 s progress polling step");
        }
        let outcome = early.unwrap();
        assert!(matches!(outcome, EngineDeliveryState::Working { .. }));
        assert!(
            progress.events.lock().expect("events").is_empty(),
            "a pre-cancelled observer must not publish delivery progress"
        );

        let follower = desk.join(key, |_| {
            panic!("the non-cancelled follower must join the process-owned producer")
        });
        release_tx.send(()).unwrap();
        requester.join().unwrap();
        assert!(matches!(
            follower.wait_timeout(Duration::from_secs(2)),
            SharedWorkSnapshot::Ready(_)
        ));
        assert_eq!(producers.load(Ordering::SeqCst), 1);
    }
    /// rule: CTR.APP.EXACT-SHARED-DELIVERY
    #[test]
    fn two_worktrees_join_one_identical_immutable_delivery() {
        let desk = Arc::new(desk());
        let key = exact_delivery_key('a');
        let producers = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicBool::new(false));

        let owner = {
            let desk = Arc::clone(&desk);
            let key = key.clone();
            let producers = Arc::clone(&producers);
            let release = Arc::clone(&release);
            let started = Arc::clone(&started);
            thread::spawn(move || {
                desk.request(
                    key.clone(),
                    move |producer| {
                        producers.fetch_add(1, Ordering::SeqCst);
                        producer.report(1024, Some(4096));
                        started.store(true, Ordering::SeqCst);
                        while !release.load(Ordering::SeqCst) {
                            thread::yield_now();
                        }
                        ArtifactReady::new(key, absolute_install_root("from-worktree-a"))
                    },
                    WIDE,
                    &CancellationToken::new(),
                    &NoopProgressSink,
                )
            })
        };
        while !started.load(Ordering::SeqCst) {
            thread::yield_now();
        }

        let follower = desk.request(
            key,
            |_| panic!("worktree B must join worktree A's immutable delivery"),
            WIDE,
            &CancellationToken::new(),
            &NoopProgressSink,
        );
        assert!(matches!(follower, EngineDeliveryState::Working { .. }));
        release.store(true, Ordering::SeqCst);
        assert!(matches!(
            owner.join().unwrap(),
            EngineDeliveryState::Ready(_)
        ));
        assert_eq!(producers.load(Ordering::SeqCst), 1);
    }
    /// rule: CTR.APP.EXACT-SHARED-DELIVERY
    #[test]
    fn different_delivery_sha256_values_never_share() {
        let desk = desk();
        let producers = Arc::new(AtomicUsize::new(0));

        let first = desk.request(
            exact_delivery_key('b'),
            {
                let producers = Arc::clone(&producers);
                move |_| {
                    producers.fetch_add(1, Ordering::SeqCst);
                    ArtifactReady::new(exact_delivery_key('b'), absolute_install_root("b"))
                }
            },
            WIDE,
            &CancellationToken::new(),
            &NoopProgressSink,
        );
        let second = desk.request(
            exact_delivery_key('c'),
            {
                let producers = Arc::clone(&producers);
                move |_| {
                    producers.fetch_add(1, Ordering::SeqCst);
                    ArtifactReady::new(exact_delivery_key('c'), absolute_install_root("c"))
                }
            },
            WIDE,
            &CancellationToken::new(),
            &NoopProgressSink,
        );

        assert!(matches!(first, EngineDeliveryState::Ready(_)));
        assert!(matches!(second, EngineDeliveryState::Ready(_)));
        assert_eq!(producers.load(Ordering::SeqCst), 2);
    }
    /// rule: CTR.APP.EXACT-SHARED-DELIVERY
    #[test]
    fn interrupted_archive_is_a_classified_failure_and_never_artifact_ready() {
        let desk = desk();
        let outcome = desk.request(
            exact_delivery_key('d'),
            |_| {
                Err(DeliveryFailure::new(
                    DeliveryFailureClass::Network,
                    "connection reset",
                ))
            },
            WIDE,
            &CancellationToken::new(),
            &NoopProgressSink,
        );

        let EngineDeliveryState::Failed { failure, .. } = outcome else {
            panic!("an interrupted archive must not become ArtifactReady");
        };
        assert_eq!(failure.class(), DeliveryFailureClass::Network);
    }
}
