use crate::cache::{path_for_report, CacheAccess, CacheImpact, CacheReport, EagerCacheKey};
use crate::compile_transaction::CompileTransaction;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::path::PathBuf;
use unica_source_contract::events::DomainEvent;
use unica_source_contract::workspace::WorkspaceContext;

use crate::apply::{ApplyStagedState, ApplyStagingError};

// resource-limit: workspace.cache-state-conflict-retries
// class: retry
// unit: count
// scope: workspace
// value: 64
// resource: Число повторов атомарной публикации состояния кеша Unica при конфликте с параллельной публикацией.
// status: unproven
// origin: #266
// problem: неизвестно
// on-reach: ошибка «failed to atomically publish Unica cache state»
pub(crate) const CACHE_STATE_CONFLICT_RETRIES: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WorkspaceState {
    workspace_root: String,
    workspace_epoch: u64,
    caches: BTreeMap<String, CacheEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheEntry {
    status: CacheStatus,
    epoch: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum CacheStatus {
    Fresh,
    Stale,
}

pub struct WorkspaceStateRepository {
    state_path: PathBuf,
}

struct PlannedWorkspaceStateFile {
    path: PathBuf,
    preimage: Option<Vec<u8>>,
    postimage: Vec<u8>,
}

struct PlannedWorkspaceReport {
    report: CacheReport,
    state: Option<PlannedWorkspaceStateFile>,
    metadata: Vec<PlannedWorkspaceStateFile>,
}

impl PlannedWorkspaceReport {
    fn publication_paths(&self) -> Vec<PathBuf> {
        self.metadata
            .iter()
            .chain(self.state.iter())
            .map(|file| file.path.clone())
            .collect()
    }

    fn stage(self, transaction: &mut CompileTransaction) -> Result<CacheReport, String> {
        for file in self.metadata.into_iter().chain(self.state) {
            let PlannedWorkspaceStateFile {
                path,
                preimage,
                postimage,
            } = file;
            let expected_existing = preimage.is_some();
            let staged = match preimage {
                Some(preimage) => transaction.replace_bytes(&path, preimage, postimage),
                None => transaction.create_bytes(&path, postimage),
            };
            if let Err(error) = staged {
                if expected_existing
                    && fs::symlink_metadata(&path)
                        .is_err_and(|source| source.kind() == ErrorKind::NotFound)
                {
                    return Err(format!(
                        "cache publication target disappeared while staging: {}",
                        path.display()
                    ));
                }
                return Err(error);
            }
        }
        Ok(self.report)
    }
}

impl WorkspaceStateRepository {
    pub fn new(context: &WorkspaceContext) -> Self {
        Self {
            state_path: context.cache_root.join("state.json"),
        }
    }

    pub fn report(
        &self,
        context: &WorkspaceContext,
        events: &[DomainEvent],
        dry_run: bool,
        _cache_access: CacheAccess,
    ) -> Result<CacheReport, String> {
        for attempt in 0..=CACHE_STATE_CONFLICT_RETRIES {
            let plan = self.plan_report(context, events, dry_run)?;
            if plan.state.is_none() && plan.metadata.is_empty() {
                return Ok(plan.report);
            }
            let publication_paths = plan.publication_paths();
            let result = (|| -> Result<CacheReport, String> {
                let mut transaction = CompileTransaction::new();
                let mut report = plan.stage(&mut transaction)?;
                let commit = transaction.commit()?;
                report.publication_warnings = cache_cleanup_warnings(commit.cleanup_warnings);
                Ok(report)
            })();
            match result {
                Ok(report) => return Ok(report),
                Err(error)
                    if attempt < CACHE_STATE_CONFLICT_RETRIES
                        && is_retryable_cache_state_conflict(&error, &publication_paths) =>
                {
                    std::thread::yield_now();
                }
                Err(error) => {
                    return Err(format!(
                        "failed to atomically publish Unica cache state: {error}"
                    ));
                }
            }
        }
        unreachable!("bounded cache state retry loop always returns")
    }

    /// Stage the cache report in a caller-owned source transaction.
    ///
    /// Mutations that already own their publication transaction use this path
    /// so source bytes and cache state either commit or roll back together.
    /// A cache preimage conflict is surfaced to that transaction's caller; it
    /// is intentionally not retried after source publication.
    pub fn stage_report_in_transaction(
        &self,
        transaction: &mut CompileTransaction,
        context: &WorkspaceContext,
        events: &[DomainEvent],
        dry_run: bool,
        _cache_access: CacheAccess,
    ) -> Result<CacheReport, String> {
        self.plan_report(context, events, dry_run)?
            .stage(transaction)
    }

    pub(crate) fn stage_report_in_retained_apply(
        &self,
        state: &mut ApplyStagedState,
        cache_prefix: &Path,
        context: &WorkspaceContext,
        events: &[DomainEvent],
        dry_run: bool,
        _cache_access: CacheAccess,
    ) -> Result<CacheReport, ApplyStagingError> {
        let state_relative = cache_prefix.join("state.json");
        let state_preimage = state.read(&state_relative)?;
        let impact = CacheImpact::from_events(events);
        let mut metadata_preimages = BTreeMap::new();
        for name in &impact.eager_refresh {
            let key = EagerCacheKey::from_name(name).ok_or_else(|| {
                ApplyStagingError::new(
                    crate::apply::ApplyStagingErrorKind::Invariant,
                    format!("eager cache key is outside the closed catalog: {name}"),
                )
            })?;
            let relative = cache_prefix
                .join("caches")
                .join(format!("{}.json", key.as_str()));
            metadata_preimages.insert(name.clone(), state.read(&relative)?);
        }
        let plan = self
            .plan_report_from_preimages(
                context,
                events,
                dry_run,
                state_preimage,
                metadata_preimages,
            )
            .map_err(|error| {
                ApplyStagingError::new(crate::apply::ApplyStagingErrorKind::Invariant, error)
            })?;
        let report = plan.report.clone();
        for file in plan.metadata.into_iter().chain(plan.state) {
            let relative = file.path.strip_prefix(&context.cache_root).map_err(|_| {
                ApplyStagingError::new(
                    crate::apply::ApplyStagingErrorKind::ContainmentIdentity,
                    "cache artifact escaped the actor-owned cache root",
                )
            })?;
            let relative = cache_prefix.join(relative);
            match file.preimage {
                Some(preimage) => state.replace(relative, preimage, file.postimage)?,
                None => state.create(relative, file.postimage)?,
            }
        }
        Ok(report)
    }

    fn plan_report(
        &self,
        context: &WorkspaceContext,
        events: &[DomainEvent],
        dry_run: bool,
    ) -> Result<PlannedWorkspaceReport, String> {
        let (_, state_preimage) = self.load_snapshot(context)?;
        let impact = CacheImpact::from_events(events);
        let mut metadata_preimages = BTreeMap::new();
        for name in &impact.eager_refresh {
            let path = context
                .cache_root
                .join("caches")
                .join(format!("{name}.json"));
            let preimage = match fs::read(&path) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(format!(
                        "failed to read Unica cache metadata {}: {error}",
                        path.display()
                    ))
                }
            };
            metadata_preimages.insert(name.clone(), preimage);
        }
        self.plan_report_from_preimages(
            context,
            events,
            dry_run,
            state_preimage,
            metadata_preimages,
        )
    }

    fn plan_report_from_preimages(
        &self,
        context: &WorkspaceContext,
        events: &[DomainEvent],
        dry_run: bool,
        state_preimage: Option<Vec<u8>>,
        metadata_preimages: BTreeMap<String, Option<Vec<u8>>>,
    ) -> Result<PlannedWorkspaceReport, String> {
        let impact = CacheImpact::from_events(events);
        let mut state = state_preimage
            .as_deref()
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
            .unwrap_or_else(|| default_state(context));
        let mut invalidated = sorted(impact.invalidated);
        let mut refreshed = sorted(impact.eager_refresh);
        let lazy_rebuilt = Vec::new();
        let mut metadata = Vec::new();
        let mut write_state = false;

        if !events.is_empty() && !dry_run {
            for name in &invalidated {
                state.caches.insert(
                    name.clone(),
                    CacheEntry {
                        status: CacheStatus::Stale,
                        epoch: context.workspace_epoch,
                    },
                );
            }
            for name in &refreshed {
                state.caches.insert(
                    name.clone(),
                    CacheEntry {
                        status: CacheStatus::Fresh,
                        epoch: context.workspace_epoch,
                    },
                );
                metadata.push(self.plan_cache_metadata(
                    context,
                    name,
                    "eager",
                    metadata_preimages.get(name).cloned().flatten(),
                )?);
            }
            state.workspace_epoch = context.workspace_epoch;
            write_state = true;
        }

        if dry_run {
            refreshed.clear();
        }
        if events.is_empty() {
            invalidated.clear();
            refreshed.clear();
        }

        let mut stale = Vec::new();
        let mut fresh = Vec::new();
        for (name, entry) in &state.caches {
            match entry.status {
                CacheStatus::Fresh => fresh.push(name.clone()),
                CacheStatus::Stale => stale.push(name.clone()),
            }
        }

        let report = CacheReport {
            mode: if events.is_empty() {
                "read".to_string()
            } else if dry_run {
                "dry-run".to_string()
            } else {
                "applied".to_string()
            },
            root: path_for_report(&context.cache_root),
            workspace_epoch: context.workspace_epoch,
            events: events
                .iter()
                .map(|event| event.name().to_string())
                .collect(),
            invalidated,
            refreshed,
            lazy_rebuilt,
            stale,
            fresh,
            publication_warnings: Vec::new(),
        };
        let state = if write_state {
            let mut postimage =
                serde_json::to_vec_pretty(&state).map_err(|error| error.to_string())?;
            postimage.push(b'\n');
            Some(PlannedWorkspaceStateFile {
                path: self.state_path.clone(),
                preimage: state_preimage,
                postimage,
            })
        } else {
            None
        };
        Ok(PlannedWorkspaceReport {
            report,
            state,
            metadata,
        })
    }

    fn load_snapshot(
        &self,
        context: &WorkspaceContext,
    ) -> Result<(WorkspaceState, Option<Vec<u8>>), String> {
        match fs::read(&self.state_path) {
            Ok(bytes) => {
                let state =
                    serde_json::from_slice(&bytes).unwrap_or_else(|_| default_state(context));
                Ok((state, Some(bytes)))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok((default_state(context), None)),
            Err(error) => Err(format!(
                "failed to read Unica cache state {}: {error}",
                self.state_path.display()
            )),
        }
    }

    fn plan_cache_metadata(
        &self,
        context: &WorkspaceContext,
        name: &str,
        mode: &str,
        preimage: Option<Vec<u8>>,
    ) -> Result<PlannedWorkspaceStateFile, String> {
        let path = context
            .cache_root
            .join("caches")
            .join(format!("{name}.json"));
        let text = serde_json::json!({
            "name": name,
            "mode": mode,
            "workspaceEpoch": context.workspace_epoch,
        });
        let mut postimage = serde_json::to_vec_pretty(&text).map_err(|error| error.to_string())?;
        postimage.push(b'\n');
        Ok(PlannedWorkspaceStateFile {
            path,
            preimage,
            postimage,
        })
    }
}

fn default_state(context: &WorkspaceContext) -> WorkspaceState {
    WorkspaceState {
        workspace_root: context.workspace_root.display().to_string(),
        workspace_epoch: context.workspace_epoch,
        caches: BTreeMap::new(),
    }
}

fn sorted(values: std::collections::BTreeSet<String>) -> Vec<String> {
    values.into_iter().collect()
}

fn cache_cleanup_warnings(cleanup_warnings: Vec<String>) -> Vec<String> {
    if cleanup_warnings.is_empty() {
        return Vec::new();
    }
    let mut stderr = std::io::stderr().lock();
    for warning in &cleanup_warnings {
        let _ = writeln!(
            stderr,
            "Unica cache state committed with cleanup warning: {warning}"
        );
    }
    vec![format!(
        "cache state committed, but {} recovery or staging artifact(s) require cleanup; inspect the Unica server log",
        cleanup_warnings.len()
    )]
}

pub(crate) fn is_retryable_cache_state_conflict(error: &str, paths: &[PathBuf]) -> bool {
    let error = error.trim_end();
    let Some(conflict_prefix) = paths.iter().find_map(|path| {
        let suffix = format!(": {}", path.to_string_lossy());
        error.strip_suffix(&suffix)
    }) else {
        return false;
    };
    if [
        "; rollback encountered:",
        "; cleanup encountered:",
        "; cleanup warnings:",
    ]
    .iter()
    .any(|marker| conflict_prefix.contains(marker))
    {
        return false;
    }
    [
        "create-only compile target is already",
        "create-only publication target already exists",
        "publication target differs from the expected preimage",
        "publication target metadata changed before commit",
        "replacement target changed while planning",
        "registration target changed after planning",
        "registration target metadata changed after planning",
        "registration target disappeared before commit",
        "cache publication target disappeared while staging",
    ]
    .iter()
    .any(|marker| conflict_prefix.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile_transaction::CommitFailureKind;
    use crate::single_file_publisher::{
        with_before_commit_hook, with_publication_lock_contention_signal,
    };
    use std::sync::mpsc;
    use std::time::Duration;
    use unica_source_contract::events::DomainEventKind::{
        ModuleChanged, MxlChanged, SubsystemChanged,
    };

    fn report(context: &WorkspaceContext, events: &[DomainEvent]) -> CacheReport {
        WorkspaceStateRepository::new(context)
            .report(context, events, false, CacheAccess::default())
            .expect("cache report must succeed")
    }

    fn workspace_with_mxl_cache() -> (tempfile::TempDir, WorkspaceContext) {
        let root = tempfile::tempdir().unwrap();
        let context = WorkspaceContext {
            cwd: root.path().to_owned(),
            workspace_root: root.path().to_owned(),
            cache_root: root.path().join(".build/unica"),
            workspace_epoch: 1,
        };

        report(&context, &[DomainEvent::new(MxlChanged, "sheet")]);
        let saved = report(&context, &[]);
        assert_eq!(saved.stale, ["mxl_graph"]);
        assert_eq!(saved.fresh, ["metadata_graph"]);
        (root, context)
    }

    /// rule: INV.CACHE.EVENT-IMPACT-CLOSED
    #[test]
    fn report_replans_after_concurrent_cache_publication() {
        const TIMEOUT: Duration = Duration::from_secs(2);
        let (_root, context) = workspace_with_mxl_cache();
        let state = context.cache_root.join("state.json");
        let (start, ready) = mpsc::channel();
        let (contended, waiting) = mpsc::channel();

        let second = std::thread::scope(|scope| {
            let context = &context;
            let writer = scope.spawn(move || {
                ready
                    .recv_timeout(TIMEOUT)
                    .expect("first publication must reach state.json");
                with_publication_lock_contention_signal(contended, || {
                    report(context, &[DomainEvent::new(SubsystemChanged, "sales")])
                })
            });

            // Keep the original state readable until the second plan needs the same lock.
            with_before_commit_hook(
                move |target| {
                    assert_eq!(target, state);
                    start.send(()).unwrap();
                    waiting
                        .recv_timeout(TIMEOUT)
                        .expect("second publication must contend");
                },
                || report(context, &[DomainEvent::new(ModuleChanged, "module")]),
            );
            writer.join().unwrap()
        });

        for result in [second, report(&context, &[])] {
            assert_eq!(
                result.stale,
                [
                    "bsl_diagnostics",
                    "bsl_index",
                    "command_interface_graph",
                    "mxl_graph"
                ]
            );
            assert_eq!(result.fresh, ["metadata_graph", "subsystem_graph"]);
        }
    }

    /// rule: INV.CACHE.EVENT-IMPACT-CLOSED
    #[test]
    fn staged_cache_conflict_preserves_first_publication() {
        let (_root, context) = workspace_with_mxl_cache();
        let repository = WorkspaceStateRepository::new(&context);
        let state = context.cache_root.join("state.json");
        let subsystem = context.cache_root.join("caches/subsystem_graph.json");
        let original = fs::read(&state).unwrap();
        let stage = |event| {
            let mut transaction = CompileTransaction::new();
            repository
                .stage_report_in_transaction(
                    &mut transaction,
                    &context,
                    &[event],
                    false,
                    CacheAccess::default(),
                )
                .expect("both plans must stage against the original state");
            transaction
        };

        let first = stage(DomainEvent::new(ModuleChanged, "module"));
        let second = stage(DomainEvent::new(SubsystemChanged, "sales"));
        assert_eq!(fs::read(&state).unwrap(), original);
        assert!(!subsystem.try_exists().unwrap());

        first.commit().expect("module update must commit");
        let committed = fs::read(&state).unwrap();
        let saved = report(&context, &[]);
        assert_eq!(saved.stale, ["bsl_diagnostics", "bsl_index", "mxl_graph"]);
        assert_eq!(saved.fresh, ["metadata_graph"]);

        let conflict = second
            .commit_with_classified_post_validation(|| Ok(()))
            .expect_err("stale subsystem transaction must fail");
        assert_eq!(conflict.kind(), CommitFailureKind::ConcurrentModification);
        assert_eq!(fs::read(&state).unwrap(), committed);
        assert!(!subsystem.try_exists().unwrap());

        let reread = report(&context, &[]);
        assert_eq!(reread.stale, saved.stale);
        assert_eq!(reread.fresh, saved.fresh);
    }

    #[test]
    fn cache_conflict_classifier_requires_an_exact_planned_cache_path() {
        let root = PathBuf::from("/workspace");
        let state = root.join("state.json");
        let source = root.join("src/CommonModules/Shared/Ext/Module.bsl");

        assert!(is_retryable_cache_state_conflict(
            &format!(
                "create-only compile target is already an existing file: {}",
                state.display()
            ),
            std::slice::from_ref(&state),
        ));
        let recovery_named_state = PathBuf::from("/workspace/recovery-project/state.json");
        assert!(is_retryable_cache_state_conflict(
            &format!(
                "create-only publication target already exists: {}",
                recovery_named_state.display()
            ),
            std::slice::from_ref(&recovery_named_state),
        ));
        assert!(!is_retryable_cache_state_conflict(
            &format!(
                "publication target differs from the expected preimage: {}",
                source.display()
            ),
            std::slice::from_ref(&state),
        ));
        assert!(!is_retryable_cache_state_conflict(
            &format!(
                "publication target differs from the expected preimage: {}.backup",
                state.display()
            ),
            std::slice::from_ref(&state),
        ));
        assert!(!is_retryable_cache_state_conflict(
            &format!(
                "publication target differs from the expected preimage: {}; rollback encountered: recovery failed",
                state.display()
            ),
            std::slice::from_ref(&state),
        ));
        let warnings =
            cache_cleanup_warnings(vec![format!("{} could not be removed", state.display())]);
        assert_eq!(warnings.len(), 1);
        assert!(!warnings[0].contains(state.to_string_lossy().as_ref()));
    }
}
