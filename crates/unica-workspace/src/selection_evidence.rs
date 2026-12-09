use unica_source_contract::portable_path::PortablePathExt;
use unica_source_contract::read::SourceMapDiscoveryError;
use unica_source_contract::{ProjectSourceMap, SourceFormat, SourceSetKind, SourceSetState};
use unica_work_control::cancellation::CancellationToken;
use unica_work_control::provider_deadline::ProviderDeadline;

use crate::platform::filesystem::{
    is_link_loop_error, FileIdentity, RetainedChildCapability, RetainedDirectoryCapability,
    RetainedRegularFileCapability,
};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

mod source_create;
use source_create::SourceCreateEvidence;

// resource-limit: workspace.selection-read-chunk-bytes
// class: step
// unit: bytes
// scope: file
// value: 65536
// resource: Размер одной порции чтения и сравнения входа карты исходников при удержании свидетельства выбора.
// status: unproven
// origin: коммит 644c01fba (feat: retain source selection evidence for apply)
// problem: неизвестно
// on-reach: файл читается и сравнивается следующей порцией после проверки
const SELECTION_READ_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy)]
struct SelectionEvidenceBudgets {
    exact_bytes: Option<usize>,
    exact_work_bytes: Option<usize>,
    evidence_records: Option<usize>,
    enumerated_members: Option<usize>,
    unique_directories: Option<usize>,
    route_and_name_bytes: Option<usize>,
}

impl SelectionEvidenceBudgets {
    const fn unbounded() -> Self {
        Self {
            exact_bytes: None,
            exact_work_bytes: None,
            evidence_records: None,
            enumerated_members: None,
            unique_directories: None,
            route_and_name_bytes: None,
        }
    }

    fn actor_admission() -> Self {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(test) = actor_selection_test_budgets() {
            return test;
        }
        Self::unbounded()
    }
}

struct SelectionEvidenceUsage {
    budgets: SelectionEvidenceBudgets,
    exact_retained_bytes: usize,
    exact_work_bytes: usize,
    evidence_records: usize,
    enumerated_members: usize,
    unique_directories: usize,
    route_and_name_bytes: usize,
}

impl SelectionEvidenceUsage {
    fn actor_admission() -> Self {
        Self {
            budgets: SelectionEvidenceBudgets::actor_admission(),
            exact_retained_bytes: 0,
            exact_work_bytes: 0,
            evidence_records: 0,
            enumerated_members: 0,
            unique_directories: 0,
            route_and_name_bytes: 0,
        }
    }

    fn ensure_exact_bytes(&self, bytes: usize) -> Result<(), String> {
        ensure_budget(
            self.exact_retained_bytes,
            bytes,
            self.budgets.exact_bytes,
            "project source-map actor exact-byte budget",
            "bytes",
        )
    }

    fn commit_exact_bytes(&mut self, bytes: usize) {
        self.exact_retained_bytes += bytes;
    }

    fn charge_exact_work(&mut self, bytes: usize) -> Result<(), String> {
        let next = self.exact_work_bytes.checked_add(bytes).ok_or_else(|| {
            "project source-map actor exact-work byte count overflowed".to_string()
        })?;
        if let Some(limit) = self.budgets.exact_work_bytes {
            if next > limit {
                return Err(format!(
                    "project source-map actor exact-work budget exceeds {limit} bytes"
                ));
            }
        }
        self.exact_work_bytes = next;
        Ok(())
    }

    fn ensure_records(&self, records: usize) -> Result<(), String> {
        ensure_budget(
            self.evidence_records,
            records,
            self.budgets.evidence_records,
            "project source-map actor evidence-record budget",
            "entries",
        )
    }

    fn commit_records(&mut self, records: usize) {
        self.evidence_records += records;
    }

    fn ensure_members(&self, members: usize) -> Result<(), String> {
        ensure_budget(
            self.enumerated_members,
            members,
            self.budgets.enumerated_members,
            "project source-map actor enumerated-member budget",
            "entries",
        )
    }

    fn commit_members(&mut self, members: usize) {
        self.enumerated_members += members;
    }

    fn remaining_members(&self) -> Option<usize> {
        self.budgets
            .enumerated_members
            .map(|limit| limit.saturating_sub(self.enumerated_members))
    }

    fn remaining_records(&self) -> Option<usize> {
        self.budgets
            .evidence_records
            .map(|limit| limit.saturating_sub(self.evidence_records))
    }

    fn remaining_route_and_name_bytes(&self) -> Option<usize> {
        self.budgets
            .route_and_name_bytes
            .map(|limit| limit.saturating_sub(self.route_and_name_bytes))
    }

    fn ensure_directory(&self, route_bytes: usize) -> Result<(), String> {
        ensure_budget(
            self.unique_directories,
            1,
            self.budgets.unique_directories,
            "project source-map actor unique-directory budget",
            "entries",
        )?;
        self.ensure_route_bytes(route_bytes)
    }

    fn commit_directory(&mut self, route_bytes: usize) {
        self.unique_directories += 1;
        self.evidence_records += 1;
        self.route_and_name_bytes += route_bytes;
    }

    fn ensure_route_bytes(&self, bytes: usize) -> Result<(), String> {
        ensure_budget(
            self.route_and_name_bytes,
            bytes,
            self.budgets.route_and_name_bytes,
            "project source-map actor route/name budget",
            "bytes",
        )
    }

    fn commit_route_bytes(&mut self, bytes: usize) {
        self.route_and_name_bytes += bytes;
    }
}

fn ensure_budget(
    current: usize,
    additional: usize,
    limit: Option<usize>,
    label: &str,
    unit: &str,
) -> Result<(), String> {
    let total = current
        .checked_add(additional)
        .ok_or_else(|| format!("{label} count overflowed"))?;
    if let Some(limit) = limit {
        if total > limit {
            return Err(format!("{label} exceeds {limit} {unit}"));
        }
    }
    Ok(())
}

fn checked_route_byte_count(parts: impl IntoIterator<Item = usize>) -> Result<usize, String> {
    parts.into_iter().try_fold(0_usize, |total, bytes| {
        total
            .checked_add(bytes)
            .ok_or_else(|| "project source-map actor route/name byte count overflowed".to_string())
    })
}

fn retained_route_bytes(path: &Path) -> usize {
    path.as_os_str().as_encoded_bytes().len()
}

fn retained_name_bytes(name: &std::ffi::OsStr) -> usize {
    name.as_encoded_bytes().len()
}

#[cfg(any(test, feature = "test-support"))]
type ActorSelectionTestBudgets = SelectionEvidenceBudgets;

#[cfg(any(test, feature = "test-support"))]
impl ActorSelectionTestBudgets {
    const fn generous() -> Self {
        Self::unbounded()
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static ACTOR_SELECTION_TEST_BUDGETS: std::cell::Cell<Option<ActorSelectionTestBudgets>> = const {
        std::cell::Cell::new(None)
    };
    static PASS_COMPARISON_TEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const {
        std::cell::RefCell::new(None)
    };
    static REGULAR_PATH_CHILD_OPEN_ATTEMPTS: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    static REGULAR_EXACT_READ_ATTEMPTS: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    static REGULAR_EXACT_READ_BYTES: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    static REGULAR_EXACT_MAX_BUFFER_BYTES: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    static REGULAR_EXACT_AFTER_READ_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const {
        std::cell::RefCell::new(None)
    };
    static MEMBERSHIP_ENUMERATION_ATTEMPTS: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    static MEMBERSHIP_CHILD_OPEN_ATTEMPTS: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    static MEMBERSHIP_MAX_HELPER_RESULT_LENGTH: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
}

#[cfg(any(test, feature = "test-support"))]
struct ActorSelectionTestBudgetGuard;

#[cfg(any(test, feature = "test-support"))]
impl Drop for ActorSelectionTestBudgetGuard {
    fn drop(&mut self) {
        ACTOR_SELECTION_TEST_BUDGETS.with(|slot| slot.set(None));
    }
}

#[cfg(any(test, feature = "test-support"))]
fn install_actor_selection_test_budgets(
    budgets: ActorSelectionTestBudgets,
) -> ActorSelectionTestBudgetGuard {
    ACTOR_SELECTION_TEST_BUDGETS.with(|slot| {
        assert!(slot.replace(Some(budgets)).is_none());
    });
    ActorSelectionTestBudgetGuard
}

#[cfg(any(test, feature = "test-support"))]
#[allow(dead_code)]
fn actor_selection_test_budgets() -> Option<ActorSelectionTestBudgets> {
    ACTOR_SELECTION_TEST_BUDGETS.with(std::cell::Cell::get)
}

#[cfg(feature = "test-support")]
struct PassComparisonTestHookGuard;

#[cfg(feature = "test-support")]
impl Drop for PassComparisonTestHookGuard {
    fn drop(&mut self) {
        PASS_COMPARISON_TEST_HOOK.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

#[cfg(feature = "test-support")]
fn install_pass_comparison_test_hook(hook: impl FnOnce() + 'static) -> PassComparisonTestHookGuard {
    PASS_COMPARISON_TEST_HOOK.with(|slot| {
        assert!(slot.borrow_mut().replace(Box::new(hook)).is_none());
    });
    PassComparisonTestHookGuard
}

#[cfg(any(test, feature = "test-support"))]
#[allow(dead_code)]
fn run_pass_comparison_test_hook() {
    PASS_COMPARISON_TEST_HOOK.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook();
        }
    });
}

#[cfg(any(test, feature = "test-support"))]
fn record_regular_path_child_open_attempt() {
    REGULAR_PATH_CHILD_OPEN_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
}

#[cfg(test)]
fn reset_regular_path_child_open_attempts() {
    REGULAR_PATH_CHILD_OPEN_ATTEMPTS.with(|attempts| attempts.set(0));
}

#[cfg(test)]
fn regular_path_child_open_attempts() -> usize {
    REGULAR_PATH_CHILD_OPEN_ATTEMPTS.with(std::cell::Cell::get)
}

#[cfg(any(test, feature = "test-support"))]
fn reset_regular_exact_read_metrics() {
    REGULAR_EXACT_READ_ATTEMPTS.with(|attempts| attempts.set(0));
    REGULAR_EXACT_READ_BYTES.with(|bytes| bytes.set(0));
    REGULAR_EXACT_MAX_BUFFER_BYTES.with(|bytes| bytes.set(0));
}

#[cfg(any(test, feature = "test-support"))]
fn record_regular_exact_read_attempt() {
    REGULAR_EXACT_READ_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
}

#[cfg(any(test, feature = "test-support"))]
fn record_regular_exact_read_bytes(bytes: usize) {
    REGULAR_EXACT_READ_BYTES.with(|observed| observed.set(observed.get() + bytes));
}

#[cfg(any(test, feature = "test-support"))]
fn record_regular_exact_buffer_bytes(bytes: usize) {
    REGULAR_EXACT_MAX_BUFFER_BYTES.with(|observed| observed.set(observed.get().max(bytes)));
}

#[cfg(any(test, feature = "test-support"))]
fn regular_exact_read_metrics() -> (usize, usize, usize) {
    (
        REGULAR_EXACT_READ_ATTEMPTS.with(std::cell::Cell::get),
        REGULAR_EXACT_READ_BYTES.with(std::cell::Cell::get),
        REGULAR_EXACT_MAX_BUFFER_BYTES.with(std::cell::Cell::get),
    )
}

#[cfg(any(test, feature = "test-support"))]
struct RegularExactAfterReadHookGuard;

#[cfg(any(test, feature = "test-support"))]
impl Drop for RegularExactAfterReadHookGuard {
    fn drop(&mut self) {
        REGULAR_EXACT_AFTER_READ_HOOK.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

#[cfg(any(test, feature = "test-support"))]
fn install_regular_exact_after_read_hook(
    hook: impl FnOnce() + 'static,
) -> RegularExactAfterReadHookGuard {
    REGULAR_EXACT_AFTER_READ_HOOK.with(|slot| {
        assert!(slot.borrow_mut().replace(Box::new(hook)).is_none());
    });
    RegularExactAfterReadHookGuard
}

#[cfg(any(test, feature = "test-support"))]
fn run_regular_exact_after_read_hook() {
    REGULAR_EXACT_AFTER_READ_HOOK.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook();
        }
    });
}

#[cfg(test)]
fn reset_membership_test_metrics() {
    MEMBERSHIP_ENUMERATION_ATTEMPTS.with(|attempts| attempts.set(0));
    MEMBERSHIP_CHILD_OPEN_ATTEMPTS.with(|attempts| attempts.set(0));
    MEMBERSHIP_MAX_HELPER_RESULT_LENGTH.with(|length| length.set(0));
}

#[cfg(any(test, feature = "test-support"))]
fn record_membership_enumeration_attempt() {
    MEMBERSHIP_ENUMERATION_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
}

#[cfg(any(test, feature = "test-support"))]
fn record_membership_child_open_attempt() {
    MEMBERSHIP_CHILD_OPEN_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
}

#[cfg(any(test, feature = "test-support"))]
fn record_membership_helper_result_length(length: usize) {
    MEMBERSHIP_MAX_HELPER_RESULT_LENGTH.with(|observed| observed.set(observed.get().max(length)));
}

#[cfg(test)]
fn membership_test_metrics() -> (usize, usize, usize) {
    (
        MEMBERSHIP_ENUMERATION_ATTEMPTS.with(std::cell::Cell::get),
        MEMBERSHIP_CHILD_OPEN_ATTEMPTS.with(std::cell::Cell::get),
        MEMBERSHIP_MAX_HELPER_RESULT_LENGTH.with(std::cell::Cell::get),
    )
}

pub struct ResolvedProjectSourceAdmission {
    map: ProjectSourceMap,
    evidence: RetainedSourceSelectionEvidence,
}

pub struct RetainedSourceSelectionEvidence {
    workspace: RetainedDirectoryCapability,
    directories: BTreeMap<PathBuf, RetainedDirectoryCapability>,
    paths: BTreeMap<PathBuf, RetainedPathObservation>,
    memberships: BTreeMap<PathBuf, Vec<SelectionMember>>,
    admitted_semantic: CompleteProjectSourceSelection,
    discovery: Arc<dyn unica_source_contract::read::SourceMapDiscovery>,
    source_create: Option<SourceCreateEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CompleteProjectSourceSelection {
    workspace_root: PathBuf,
    config_present: bool,
    configured_format_raw: Option<String>,
    source_sets: Vec<CompleteSourceSetSelection>,
    effective_source_set: Option<String>,
    effective_source_root: Option<String>,
    source_selection_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CompleteSourceSetSelection {
    name: String,
    kind: SourceSetKind,
    path: String,
    source_format: SourceFormat,
    source_state: SourceSetState,
    format_evidence: Vec<String>,
    format_probe_error: Option<String>,
}

enum RetainedPathObservation {
    RegularFile {
        parent: PathBuf,
        name: OsString,
        identity: FileIdentity,
        bytes: Option<Arc<[u8]>>,
    },
    OversizedRegularFile {
        parent: PathBuf,
        name: OsString,
        identity: FileIdentity,
        maximum: usize,
    },
    UnresolvedRoute {
        ancestor: PathBuf,
        route: Vec<OsString>,
        classification: SelectionPathClassification,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectionPathClassification {
    Absent,
    Directory,
    RegularFile,
    ReparseOrUnsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SelectionMember {
    name: OsString,
    kind: SelectionMemberKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectionMemberKind {
    Directory,
    RegularFile,
    ReparseOrUnsupported,
}

/// Only exact entries created or held by the current publication journal.
pub(crate) type PublishedRootMembers = BTreeMap<OsString, (SelectionMemberKind, FileIdentity)>;

struct SelectionPassSnapshot {
    workspace: FileIdentity,
    directories: BTreeMap<PathBuf, FileIdentity>,
    paths: BTreeMap<PathBuf, SnapshotPathObservation>,
    memberships: BTreeMap<PathBuf, Vec<SelectionMember>>,
}

enum SnapshotPathObservation {
    RegularFile {
        parent: PathBuf,
        name: OsString,
        identity: FileIdentity,
        bytes: Option<Arc<[u8]>>,
    },
    OversizedRegularFile {
        parent: PathBuf,
        name: OsString,
        identity: FileIdentity,
        maximum: usize,
    },
    UnresolvedRoute {
        ancestor: PathBuf,
        route: Vec<OsString>,
        classification: SelectionPathClassification,
    },
}

use unica_source_contract::read::SelectionRegularObservation;

pub(crate) enum RetainedDirectoryObservation {
    Present(RetainedDirectoryCapability),
    AbsentOrWrongKind,
    PermissionDenied(String),
}

pub(crate) struct RetainedMembershipEntry {
    pub(crate) name: OsString,
    pub(crate) directory: Option<RetainedDirectoryCapability>,
}

pub(crate) struct RetainedSelectionPass {
    workspace: RetainedDirectoryCapability,
    directories: BTreeMap<PathBuf, RetainedDirectoryCapability>,
    paths: BTreeMap<PathBuf, RetainedPathObservation>,
    memberships: BTreeMap<PathBuf, Vec<SelectionMember>>,
    usage: SelectionEvidenceUsage,
}

impl std::fmt::Debug for ResolvedProjectSourceAdmission {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResolvedProjectSourceAdmission")
            .field("source_sets", &self.map.source_sets.len())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for RetainedSourceSelectionEvidence {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RetainedSourceSelectionEvidence")
            .field(
                "input_count",
                &(self.paths.len() + self.memberships.len() + self.directories.len()),
            )
            .finish_non_exhaustive()
    }
}

impl ResolvedProjectSourceAdmission {
    /// The physical workspace root held by source-map admission.
    pub fn workspace_path(&self) -> &Path {
        self.evidence.workspace_path()
    }

    pub fn map(&self) -> &ProjectSourceMap {
        &self.map
    }

    pub fn source_root_identity(&self, relative: &Path) -> Option<FileIdentity> {
        self.evidence.source_root_identity(relative)
    }

    pub fn into_evidence(self) -> RetainedSourceSelectionEvidence {
        self.evidence
    }
}

fn retain_source_selection_workspace(
    workspace_root: &Path,
) -> Result<RetainedDirectoryCapability, String> {
    let canonical_workspace = crate::paths::normalize_path_identity(workspace_root)?;
    let workspace = RetainedDirectoryCapability::open(&canonical_workspace).map_err(|error| {
        format!("project source-map workspace cannot be retained without following links: {error}")
    })?;
    workspace
        .validate_named_identity()
        .map_err(|error| format!("project source-map workspace identity changed: {error}"))?;
    Ok(workspace)
}

/// Opens a single read pass for queries that do not retain evidence for a later write.
pub fn open_source_selection_read_pass(
    workspace_root: &Path,
) -> Result<impl unica_source_contract::read::SourceSelectionReadPass, String> {
    RetainedSelectionPass::new(retain_source_selection_workspace(workspace_root)?)
}

pub fn discover_project_source_admission(
    workspace_root: &Path,
    discovery: Arc<dyn unica_source_contract::read::SourceMapDiscovery>,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<ResolvedProjectSourceAdmission, String> {
    discover_project_source_admission_detailed(workspace_root, discovery, checkpoint)
        .map_err(Into::into)
}

pub fn discover_project_source_admission_detailed(
    workspace_root: &Path,
    discovery: Arc<dyn unica_source_contract::read::SourceMapDiscovery>,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<ResolvedProjectSourceAdmission, SourceMapDiscoveryError> {
    checkpoint()?;
    let workspace = retain_source_selection_workspace(workspace_root)?;
    let (first_map, first_pass) =
        discover_source_map_pass(workspace.clone(), discovery.as_ref(), checkpoint)?;
    let first_semantic = CompleteProjectSourceSelection::from_map(&first_map, workspace.path());
    drop(first_map);
    let first_snapshot = first_pass.into_snapshot();
    checkpoint()?;
    let (second_map, second_pass) =
        discover_source_map_pass(workspace.clone(), discovery.as_ref(), checkpoint)?;
    workspace
        .validate_named_identity()
        .map_err(|error| format!("project source-map workspace identity changed: {error}"))?;

    let second_semantic = CompleteProjectSourceSelection::from_map(&second_map, workspace.path());
    #[cfg(any(test, feature = "test-support"))]
    run_pass_comparison_test_hook();
    checkpoint()?;
    if !first_semantic.matches_checkpointed(&second_semantic, checkpoint)?
        || !first_snapshot.matches_pass_checkpointed(&second_pass, checkpoint)?
    {
        return Err(SourceMapDiscoveryError::Discovery(
            "project source-map changed during retained actor admission".to_string(),
        ));
    }
    checkpoint()?;
    Ok(ResolvedProjectSourceAdmission {
        map: second_map,
        evidence: RetainedSourceSelectionEvidence {
            workspace,
            directories: second_pass.directories,
            paths: second_pass.paths,
            memberships: second_pass.memberships,
            admitted_semantic: second_semantic,
            discovery,
            source_create: None,
        },
    })
}

fn discover_source_map_pass(
    workspace: RetainedDirectoryCapability,
    discovery: &dyn unica_source_contract::read::SourceMapDiscovery,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<(ProjectSourceMap, RetainedSelectionPass), SourceMapDiscoveryError> {
    let mut pass = RetainedSelectionPass::new(workspace)?;
    let map = discovery.discover(&mut pass, checkpoint)?;
    Ok((map, pass))
}

impl unica_source_contract::read::SourceSelectionReadPass for RetainedSelectionPass {
    fn workspace_path(&self) -> &Path {
        self.workspace_path()
    }
    fn remaining_member_budget(&self) -> Option<usize> {
        self.remaining_member_budget()
    }
    fn observe_regular(
        &mut self,
        relative: &Path,
        maximum_bytes: usize,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<SelectionRegularObservation, String> {
        self.observe_regular(relative, maximum_bytes, checkpoint)
    }
    fn observe_regular_unbounded(
        &mut self,
        relative: &Path,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<SelectionRegularObservation, String> {
        self.observe_regular_unbounded(relative, checkpoint)
    }
    fn observe_regular_presence(
        &mut self,
        relative: &Path,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<SelectionRegularObservation, String> {
        self.observe_regular_presence(relative, checkpoint)
    }
    fn observe_directory(
        &mut self,
        relative: &Path,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<unica_source_contract::read::SelectionDirectoryObservation, String> {
        self.observe_directory(relative, checkpoint)
            .map(|observation| match observation {
                RetainedDirectoryObservation::Present(directory) => {
                    unica_source_contract::read::SelectionDirectoryObservation::Present(
                        crate::read::retained_source_directory(directory),
                    )
                }
                RetainedDirectoryObservation::AbsentOrWrongKind => {
                    unica_source_contract::read::SelectionDirectoryObservation::AbsentOrWrongKind
                }
                RetainedDirectoryObservation::PermissionDenied(reason) => {
                    unica_source_contract::read::SelectionDirectoryObservation::PermissionDenied(
                        reason,
                    )
                }
            })
    }
    fn observe_membership_with_limit(
        &mut self,
        relative: &Path,
        directory: &unica_source_contract::read::SourceDirectory,
        maximum_entries: Option<usize>,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<Vec<unica_source_contract::read::SelectionMembershipEntry>, String> {
        let retained = self.directories.get(relative).cloned().ok_or_else(|| {
            "source selection directory was not observed by this retained pass".to_string()
        })?;
        if retained.identity() != directory.identity() || retained.path() != directory.path() {
            return Err(
                "source selection membership belongs to another retained directory".to_string(),
            );
        }
        self.observe_membership_with_limit(relative, &retained, maximum_entries, checkpoint)
            .map(|entries| {
                entries
                    .into_iter()
                    .map(
                        |entry| unica_source_contract::read::SelectionMembershipEntry {
                            name: entry.name,
                            directory: entry.directory.map(crate::read::retained_source_directory),
                        },
                    )
                    .collect()
            })
    }
}

impl CompleteProjectSourceSelection {
    fn from_map(map: &ProjectSourceMap, workspace_root: &Path) -> Self {
        let mut source_sets = map
            .source_sets
            .iter()
            .map(|source| CompleteSourceSetSelection {
                name: source.name.clone(),
                kind: source.kind,
                path: source.path.clone(),
                source_format: source.source_format,
                source_state: source.source_state,
                format_evidence: source.format_evidence.clone(),
                format_probe_error: source.format_probe_error.clone(),
            })
            .collect::<Vec<_>>();
        source_sets.sort();
        Self {
            workspace_root: workspace_root.to_path_buf(),
            config_present: map.config_path.is_some(),
            configured_format_raw: map.configured_format_raw.clone(),
            source_sets,
            effective_source_set: map.effective_source_set.clone(),
            effective_source_root: map.effective_source_root.clone(),
            source_selection_error: map.source_selection_error.clone(),
        }
    }
}

impl RetainedSelectionPass {
    pub(crate) fn remaining_member_budget(&self) -> Option<usize> {
        self.usage.remaining_members()
    }

    pub(crate) fn new(workspace: RetainedDirectoryCapability) -> Result<Self, String> {
        let mut pass = Self {
            workspace: workspace.clone(),
            directories: BTreeMap::new(),
            paths: BTreeMap::new(),
            memberships: BTreeMap::new(),
            usage: SelectionEvidenceUsage::actor_admission(),
        };
        pass.record_directory(PathBuf::new(), workspace)?;
        Ok(pass)
    }

    pub fn workspace_path(&self) -> &Path {
        self.workspace.path()
    }

    pub(crate) fn observe_regular(
        &mut self,
        relative: &Path,
        max_bytes: usize,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<SelectionRegularObservation, String> {
        self.observe_regular_internal(relative, Some(max_bytes), true, checkpoint)
    }

    pub(crate) fn observe_regular_unbounded(
        &mut self,
        relative: &Path,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<SelectionRegularObservation, String> {
        self.observe_regular_internal(relative, None, true, checkpoint)
    }

    pub(crate) fn observe_regular_presence(
        &mut self,
        relative: &Path,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<SelectionRegularObservation, String> {
        self.observe_regular_internal(relative, None, false, checkpoint)
    }

    fn observe_regular_internal(
        &mut self,
        relative: &Path,
        max_bytes: Option<usize>,
        capture_bytes: bool,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<SelectionRegularObservation, String> {
        checkpoint()?;
        let components = normal_components(relative)?;
        let Some((name, parents)) = components.split_last() else {
            return Ok(SelectionRegularObservation::WrongKind);
        };
        let mut ancestor = self.workspace.clone();
        for (index, component) in parents.iter().enumerate() {
            checkpoint()?;
            let prefix = relative_prefix(&components, index + 1);
            match self.retain_directory_component(&ancestor, &prefix, component)? {
                Ok(RetainedChildCapability::Directory(directory)) => {
                    ancestor = directory;
                }
                Ok(child) => {
                    self.record_unresolved(
                        relative_prefix(&components, index),
                        relative,
                        &components[index..],
                        classification_of_child(&child),
                    )?;
                    return Ok(SelectionRegularObservation::WrongKind);
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    self.record_unresolved(
                        relative_prefix(&components, index),
                        relative,
                        &components[index..],
                        SelectionPathClassification::Absent,
                    )?;
                    return Ok(SelectionRegularObservation::Absent);
                }
                Err(error) if open_error_is_wrong_kind(&error) => {
                    self.record_unresolved(
                        relative_prefix(&components, index),
                        relative,
                        &components[index..],
                        SelectionPathClassification::ReparseOrUnsupported,
                    )?;
                    return Ok(SelectionRegularObservation::WrongKind);
                }
                Err(error) => {
                    return Err(format!(
                        "project source-map route {} cannot be inspected: {error}",
                        relative.portable()
                    ));
                }
            }
        }
        checkpoint()?;
        if !self.paths.contains_key(relative) {
            let parent = relative_prefix(&components, parents.len());
            let route_bytes = checked_route_byte_count([
                retained_route_bytes(relative),
                retained_route_bytes(&parent),
                retained_name_bytes(name),
            ])?;
            self.usage.ensure_records(1)?;
            self.usage.ensure_route_bytes(route_bytes)?;
        }
        #[cfg(any(test, feature = "test-support"))]
        record_regular_path_child_open_attempt();
        match ancestor.retain_immediate_child_nofollow(name) {
            Ok(RetainedChildCapability::RegularFile(file)) => {
                file.validate_named_identity().map_err(|error| {
                    format!(
                        "project source-map input {} identity changed before read: {error}",
                        relative.portable()
                    )
                })?;
                let parent = relative_prefix(&components, parents.len());
                let identity = file.identity();
                let (existing_bytes, existing_oversized) = match self.paths.get(relative) {
                    Some(RetainedPathObservation::RegularFile {
                        parent: expected_parent,
                        name: expected_name,
                        identity: expected_identity,
                        bytes,
                    }) if *expected_parent == parent
                        && *expected_name == *name
                        && *expected_identity == identity =>
                    {
                        (Some(bytes.clone()), false)
                    }
                    Some(RetainedPathObservation::OversizedRegularFile {
                        parent: expected_parent,
                        name: expected_name,
                        identity: expected_identity,
                        maximum,
                    }) if *expected_parent == parent
                        && *expected_name == *name
                        && *expected_identity == identity
                        && Some(*maximum) == max_bytes =>
                    {
                        (None, true)
                    }
                    Some(_) => return Err(observation_changed(relative)),
                    None => (None, false),
                };
                let bytes = if capture_bytes {
                    let file_bytes = usize::try_from(
                        file.try_clone_file()
                            .and_then(|file| file.metadata())
                            .map_err(|error| {
                                format!(
                                    "project source-map input {} length cannot be inspected: {error}",
                                    relative.portable()
                                )
                            })?
                            .len(),
                    )
                    .map_err(|_| {
                        format!(
                            "project source-map input {} length is not representable",
                            relative.portable()
                        )
                    })?;
                    self.usage.charge_exact_work(file_bytes)?;
                    if let Some(maximum) = max_bytes.filter(|maximum| file_bytes > *maximum) {
                        file.validate_named_identity().map_err(|error| {
                            format!(
                                "project source-map input {} identity changed after length probe: {error}",
                                relative.portable()
                            )
                        })?;
                        drop(file);
                        self.record_oversized_regular(
                            relative,
                            parent,
                            name.clone(),
                            identity,
                            maximum,
                        )?;
                        return Ok(SelectionRegularObservation::Oversized);
                    }
                    if existing_oversized {
                        return Err(observation_changed(relative));
                    }
                    if let Some(Some(canonical)) = existing_bytes {
                        if !stream_regular_exact_matches(&file, canonical.as_ref(), checkpoint)? {
                            return Err(observation_changed(relative));
                        }
                        Some(canonical)
                    } else {
                        self.usage.ensure_exact_bytes(file_bytes)?;
                        Some(Arc::<[u8]>::from(read_regular_exact(
                            &file, max_bytes, checkpoint,
                        )?))
                    }
                } else {
                    None
                };
                file.validate_named_identity().map_err(|error| {
                    format!(
                        "project source-map input {} identity changed after read: {error}",
                        relative.portable()
                    )
                })?;
                drop(file);
                self.record_regular(
                    relative,
                    parent,
                    name.clone(),
                    identity,
                    bytes.clone(),
                    checkpoint,
                )?;
                Ok(match bytes {
                    Some(bytes) => SelectionRegularObservation::Exact(bytes),
                    None => SelectionRegularObservation::Present,
                })
            }
            Ok(child) => {
                self.record_unresolved(
                    relative_prefix(&components, parents.len()),
                    relative,
                    std::slice::from_ref(name),
                    classification_of_child(&child),
                )?;
                Ok(SelectionRegularObservation::WrongKind)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.record_unresolved(
                    relative_prefix(&components, parents.len()),
                    relative,
                    std::slice::from_ref(name),
                    SelectionPathClassification::Absent,
                )?;
                Ok(SelectionRegularObservation::Absent)
            }
            Err(error) if open_error_is_wrong_kind(&error) => {
                self.record_unresolved(
                    relative_prefix(&components, parents.len()),
                    relative,
                    std::slice::from_ref(name),
                    SelectionPathClassification::ReparseOrUnsupported,
                )?;
                Ok(SelectionRegularObservation::WrongKind)
            }
            Err(error) => Err(format!(
                "project source-map input {} cannot be inspected: {error}",
                relative.portable()
            )),
        }
    }

    pub(crate) fn observe_directory(
        &mut self,
        relative: &Path,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<RetainedDirectoryObservation, String> {
        checkpoint()?;
        let components = normal_components(relative)?;
        let mut ancestor = self.workspace.clone();
        for (index, component) in components.iter().enumerate() {
            checkpoint()?;
            let prefix = relative_prefix(&components, index + 1);
            match self.retain_directory_component(&ancestor, &prefix, component)? {
                Ok(RetainedChildCapability::Directory(directory)) => {
                    ancestor = directory;
                }
                Ok(child) => {
                    self.record_unresolved(
                        relative_prefix(&components, index),
                        relative,
                        &components[index..],
                        classification_of_child(&child),
                    )?;
                    return Ok(RetainedDirectoryObservation::AbsentOrWrongKind);
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    self.record_unresolved(
                        relative_prefix(&components, index),
                        relative,
                        &components[index..],
                        SelectionPathClassification::Absent,
                    )?;
                    return Ok(RetainedDirectoryObservation::AbsentOrWrongKind);
                }
                Err(error) if open_error_is_wrong_kind(&error) => {
                    self.record_unresolved(
                        relative_prefix(&components, index),
                        relative,
                        &components[index..],
                        SelectionPathClassification::ReparseOrUnsupported,
                    )?;
                    return Ok(RetainedDirectoryObservation::AbsentOrWrongKind);
                }
                Err(error) => {
                    let reason = format!(
                        "project source-map directory {} cannot be inspected: {error}",
                        relative.portable()
                    );
                    if error.kind() == ErrorKind::PermissionDenied {
                        return Ok(RetainedDirectoryObservation::PermissionDenied(reason));
                    }
                    return Err(reason);
                }
            }
        }
        ancestor.validate_named_identity().map_err(|error| {
            format!(
                "project source-map directory {} identity changed: {error}",
                relative.portable()
            )
        })?;
        Ok(RetainedDirectoryObservation::Present(ancestor))
    }

    #[cfg(test)]
    pub(crate) fn observe_membership(
        &mut self,
        relative: &Path,
        directory: &RetainedDirectoryCapability,
        limit: usize,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<Vec<RetainedMembershipEntry>, String> {
        self.observe_membership_with_limit(relative, directory, Some(limit), checkpoint)
    }

    pub(crate) fn observe_membership_with_limit(
        &mut self,
        relative: &Path,
        directory: &RetainedDirectoryCapability,
        limit: Option<usize>,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<Vec<RetainedMembershipEntry>, String> {
        directory.validate_named_identity().map_err(|error| {
            format!(
                "project source-map directory {} identity changed before enumeration: {error}",
                relative.portable()
            )
        })?;
        let new_membership = !self.memberships.contains_key(relative);
        if let Some(limit) = limit.filter(|_| new_membership) {
            // Only injected constraints reserve a caller's enumeration allowance.
            // Unbounded production accounting charges actual observations below.
            let requested_records = 1_usize.saturating_add(limit);
            if self
                .usage
                .remaining_records()
                .is_some_and(|remaining| requested_records > remaining)
            {
                self.usage.ensure_records(requested_records)?;
            }
            let minimum_requested_route_bytes =
                retained_route_bytes(relative).saturating_add(limit);
            if self
                .usage
                .remaining_route_and_name_bytes()
                .is_some_and(|remaining| minimum_requested_route_bytes > remaining)
            {
                self.usage
                    .ensure_route_bytes(minimum_requested_route_bytes)?;
            }
        }
        let remaining_members = self.usage.remaining_members();
        if remaining_members == Some(0) {
            self.usage.ensure_members(1)?;
        }
        if let Some(limit) = limit {
            if remaining_members.is_some_and(|remaining| limit > remaining) {
                self.usage.ensure_members(limit)?;
            }
        }
        let mut checkpoint_error = None;
        #[cfg(any(test, feature = "test-support"))]
        record_membership_enumeration_attempt();
        let names = directory.read_immediate_names_with_limit(limit, || match checkpoint() {
            Ok(()) => Ok(()),
            Err(reason) => {
                checkpoint_error = Some(reason);
                Err(std::io::Error::new(
                    ErrorKind::Interrupted,
                    "project source-map checkpoint stopped enumeration",
                ))
            }
        });
        if let Some(reason) = checkpoint_error {
            return Err(reason);
        }
        let names = names.map_err(|error| {
            if let Some(total_limit) = self.usage.budgets.enumerated_members {
                if remaining_members == limit && limit.is_some() {
                    return format!(
                        "project source-map actor enumerated-member budget exceeds {total_limit} entries"
                    );
                }
            }
            format!(
                "project source-map directory {} cannot be enumerated: {error}",
                relative.portable()
            )
        })?;
        #[cfg(any(test, feature = "test-support"))]
        record_membership_helper_result_length(names.len());
        self.usage.ensure_members(names.len())?;
        let membership_records = names.len().checked_add(1).ok_or_else(|| {
            "project source-map actor membership record count overflowed".to_string()
        })?;
        let membership_route_bytes = checked_route_byte_count(
            std::iter::once(retained_route_bytes(relative))
                .chain(names.iter().map(|name| retained_name_bytes(name))),
        )?;
        if new_membership {
            self.usage.ensure_records(membership_records)?;
            self.usage.ensure_route_bytes(membership_route_bytes)?;
        }
        let pending_membership_records = if new_membership {
            membership_records
        } else {
            0
        };
        let pending_membership_route_bytes = if new_membership {
            membership_route_bytes
        } else {
            0
        };
        let mut members = Vec::with_capacity(names.len());
        let mut result = Vec::with_capacity(names.len());
        for name in names {
            checkpoint()?;
            let child_route = relative.join(&name);
            if !self.directories.contains_key(&child_route) {
                let child_route_bytes = retained_route_bytes(&child_route);
                self.usage.ensure_directory(child_route_bytes)?;
                self.usage.ensure_records(
                    pending_membership_records.checked_add(1).ok_or_else(|| {
                        "project source-map actor membership record count overflowed".to_string()
                    })?,
                )?;
                self.usage.ensure_route_bytes(checked_route_byte_count([
                    pending_membership_route_bytes,
                    child_route_bytes,
                ])?)?;
            }
            #[cfg(any(test, feature = "test-support"))]
            record_membership_child_open_attempt();
            let (kind, child_directory) = match directory.retain_immediate_child_nofollow(&name) {
                Ok(RetainedChildCapability::Directory(child)) => {
                    self.record_directory(child_route, child.clone())?;
                    (SelectionMemberKind::Directory, Some(child))
                }
                Ok(RetainedChildCapability::RegularFile(_)) => {
                    (SelectionMemberKind::RegularFile, None)
                }
                Ok(
                    RetainedChildCapability::ReparsePoint | RetainedChildCapability::Unsupported,
                ) => (SelectionMemberKind::ReparseOrUnsupported, None),
                Err(error) if open_error_is_wrong_kind(&error) => {
                    (SelectionMemberKind::ReparseOrUnsupported, None)
                }
                Err(error) => {
                    return Err(format!(
                        "project source-map directory member {} changed during enumeration: {error}",
                        Path::new(relative).join(&name).portable()
                    ));
                }
            };
            members.push(SelectionMember {
                name: name.clone(),
                kind,
            });
            result.push(RetainedMembershipEntry {
                name,
                directory: child_directory,
            });
        }
        directory.validate_named_identity().map_err(|error| {
            format!(
                "project source-map directory {} identity changed after enumeration: {error}",
                relative.portable()
            )
        })?;
        match self.memberships.get(relative) {
            Some(existing) if existing == &members => {}
            Some(_) => return Err(observation_changed(relative)),
            None => {
                self.usage.ensure_records(membership_records)?;
                self.usage.ensure_route_bytes(membership_route_bytes)?;
                self.memberships.insert(relative.to_path_buf(), members);
                self.usage.commit_records(membership_records);
                self.usage.commit_route_bytes(membership_route_bytes);
            }
        }
        self.usage.commit_members(result.len());
        Ok(result)
    }

    fn retain_directory_component(
        &mut self,
        ancestor: &RetainedDirectoryCapability,
        relative: &Path,
        name: &std::ffi::OsStr,
    ) -> Result<Result<RetainedChildCapability, std::io::Error>, String> {
        if let Some(existing) = self.directories.get(relative) {
            existing
                .validate_named_identity()
                .map_err(|_| observation_changed(relative))?;
            return Ok(Ok(RetainedChildCapability::Directory(existing.clone())));
        }
        self.usage.ensure_records(1)?;
        self.usage
            .ensure_directory(retained_route_bytes(relative))?;
        let child = ancestor.retain_immediate_child_nofollow(name);
        if let Ok(RetainedChildCapability::Directory(directory)) = &child {
            self.record_directory(relative.to_path_buf(), directory.clone())?;
        }
        Ok(child)
    }

    fn record_directory(
        &mut self,
        relative: PathBuf,
        directory: RetainedDirectoryCapability,
    ) -> Result<(), String> {
        match self.directories.get(&relative) {
            Some(existing) if existing.identity() == directory.identity() => Ok(()),
            Some(_) => Err(observation_changed(&relative)),
            None => {
                let route_bytes = retained_route_bytes(&relative);
                self.usage.ensure_records(1)?;
                self.usage.ensure_directory(route_bytes)?;
                self.directories.insert(relative, directory);
                self.usage.commit_directory(route_bytes);
                Ok(())
            }
        }
    }

    fn record_unresolved(
        &mut self,
        ancestor: PathBuf,
        relative: &Path,
        route: &[OsString],
        classification: SelectionPathClassification,
    ) -> Result<(), String> {
        let existing_matches = self.paths.get(relative).is_some_and(|existing| {
            matches!(
                existing,
                RetainedPathObservation::UnresolvedRoute {
                    ancestor: expected_ancestor,
                    route: expected_route,
                    classification: expected_classification,
                } if expected_ancestor == &ancestor
                    && expected_route == route
                    && *expected_classification == classification
            )
        });
        match self.paths.get(relative) {
            Some(_) if existing_matches => Ok(()),
            Some(_) => Err(observation_changed(relative)),
            None => {
                let route_bytes = checked_route_byte_count(
                    [
                        retained_route_bytes(relative),
                        retained_route_bytes(&ancestor),
                    ]
                    .into_iter()
                    .chain(route.iter().map(|name| retained_name_bytes(name))),
                )?;
                self.usage.ensure_records(1)?;
                self.usage.ensure_route_bytes(route_bytes)?;
                let observed = RetainedPathObservation::UnresolvedRoute {
                    ancestor: ancestor.clone(),
                    route: route.to_vec(),
                    classification,
                };
                self.paths.insert(relative.to_path_buf(), observed);
                self.usage.commit_records(1);
                self.usage.commit_route_bytes(route_bytes);
                Ok(())
            }
        }
    }

    fn record_regular(
        &mut self,
        relative: &Path,
        parent: PathBuf,
        name: OsString,
        identity: FileIdentity,
        bytes: Option<Arc<[u8]>>,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        let observed = RetainedPathObservation::RegularFile {
            parent: parent.clone(),
            name: name.clone(),
            identity,
            bytes: bytes.clone(),
        };
        if let Some(existing) = self.paths.get_mut(relative) {
            match (existing, observed) {
                (
                    RetainedPathObservation::RegularFile {
                        parent: expected_parent,
                        name: expected_name,
                        identity: expected_identity,
                        bytes: expected_bytes,
                    },
                    RetainedPathObservation::RegularFile {
                        parent,
                        name,
                        identity,
                        bytes,
                    },
                ) if *expected_parent == parent
                    && *expected_name == name
                    && *expected_identity == identity =>
                {
                    match (expected_bytes.as_ref(), bytes) {
                        (Some(expected), Some(current)) => {
                            if !checkpointed_bytes_equal(expected, &current, checkpoint)? {
                                return Err(observation_changed(relative));
                            }
                        }
                        (None, Some(current)) => {
                            self.usage.ensure_exact_bytes(current.len())?;
                            self.usage.commit_exact_bytes(current.len());
                            *expected_bytes = Some(current);
                        }
                        (Some(_), None) | (None, None) => {}
                    }
                    Ok(())
                }
                _ => Err(observation_changed(relative)),
            }
        } else {
            let route_bytes = checked_route_byte_count([
                retained_route_bytes(relative),
                retained_route_bytes(&parent),
                retained_name_bytes(&name),
            ])?;
            self.usage.ensure_records(1)?;
            self.usage.ensure_route_bytes(route_bytes)?;
            if let Some(bytes) = &bytes {
                self.usage.ensure_exact_bytes(bytes.len())?;
            }
            self.paths.insert(relative.to_path_buf(), observed);
            self.usage.commit_records(1);
            self.usage.commit_route_bytes(route_bytes);
            if let Some(bytes) = bytes {
                self.usage.commit_exact_bytes(bytes.len());
            }
            Ok(())
        }
    }

    fn record_oversized_regular(
        &mut self,
        relative: &Path,
        parent: PathBuf,
        name: OsString,
        identity: FileIdentity,
        maximum: usize,
    ) -> Result<(), String> {
        let existing_matches = matches!(
            self.paths.get(relative),
            Some(RetainedPathObservation::OversizedRegularFile {
                parent: expected_parent,
                name: expected_name,
                identity: expected_identity,
                maximum: expected_maximum,
            }) if *expected_parent == parent
                && *expected_name == name
                && *expected_identity == identity
                && *expected_maximum == maximum
        );
        match self.paths.get(relative) {
            Some(_) if existing_matches => Ok(()),
            Some(_) => Err(observation_changed(relative)),
            None => {
                let route_bytes = checked_route_byte_count([
                    retained_route_bytes(relative),
                    retained_route_bytes(&parent),
                    retained_name_bytes(&name),
                ])?;
                self.usage.ensure_records(1)?;
                self.usage.ensure_route_bytes(route_bytes)?;
                self.paths.insert(
                    relative.to_path_buf(),
                    RetainedPathObservation::OversizedRegularFile {
                        parent,
                        name,
                        identity,
                        maximum,
                    },
                );
                self.usage.commit_records(1);
                self.usage.commit_route_bytes(route_bytes);
                Ok(())
            }
        }
    }

    fn into_snapshot(self) -> SelectionPassSnapshot {
        SelectionPassSnapshot {
            workspace: self.workspace.identity(),
            directories: self
                .directories
                .into_iter()
                .map(|(relative, directory)| (relative, directory.identity()))
                .collect(),
            paths: self
                .paths
                .into_iter()
                .map(|(relative, observation)| {
                    let snapshot = match observation {
                        RetainedPathObservation::RegularFile {
                            parent,
                            name,
                            identity,
                            bytes,
                        } => SnapshotPathObservation::RegularFile {
                            parent,
                            name,
                            identity,
                            bytes,
                        },
                        RetainedPathObservation::OversizedRegularFile {
                            parent,
                            name,
                            identity,
                            maximum,
                        } => SnapshotPathObservation::OversizedRegularFile {
                            parent,
                            name,
                            identity,
                            maximum,
                        },
                        RetainedPathObservation::UnresolvedRoute {
                            ancestor,
                            route,
                            classification,
                        } => SnapshotPathObservation::UnresolvedRoute {
                            ancestor,
                            route,
                            classification,
                        },
                    };
                    (relative, snapshot)
                })
                .collect(),
            memberships: self.memberships,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn observation_counts_for_test(&self) -> (usize, usize, usize, usize) {
        let (regular, unresolved) = self
            .paths
            .values()
            .fold((0, 0), |counts, input| match input {
                RetainedPathObservation::RegularFile { .. }
                | RetainedPathObservation::OversizedRegularFile { .. } => (counts.0 + 1, counts.1),
                RetainedPathObservation::UnresolvedRoute { .. } => (counts.0, counts.1 + 1),
            });
        (
            self.directories.len(),
            regular,
            unresolved,
            self.memberships.len(),
        )
    }
}

fn observation_changed(relative: &Path) -> String {
    format!(
        "project source-map actor observation changed within one pass: {}",
        relative.portable()
    )
}

impl CompleteProjectSourceSelection {
    fn matches_checkpointed(
        &self,
        other: &Self,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<bool, String> {
        checkpoint()?;
        if !checkpointed_path_equal(&self.workspace_root, &other.workspace_root, checkpoint)?
            || self.config_present != other.config_present
            || !checkpointed_optional_string_equal(
                self.configured_format_raw.as_deref(),
                other.configured_format_raw.as_deref(),
                checkpoint,
            )?
            || self.source_sets.len() != other.source_sets.len()
            || !checkpointed_optional_string_equal(
                self.effective_source_set.as_deref(),
                other.effective_source_set.as_deref(),
                checkpoint,
            )?
            || !checkpointed_optional_string_equal(
                self.effective_source_root.as_deref(),
                other.effective_source_root.as_deref(),
                checkpoint,
            )?
            || !checkpointed_optional_string_equal(
                self.source_selection_error.as_deref(),
                other.source_selection_error.as_deref(),
                checkpoint,
            )?
        {
            return Ok(false);
        }
        for (left, right) in self.source_sets.iter().zip(&other.source_sets) {
            checkpoint()?;
            if left.kind != right.kind
                || left.source_state != right.source_state
                || left.source_format != right.source_format
                || !checkpointed_bytes_equal(
                    left.name.as_bytes(),
                    right.name.as_bytes(),
                    checkpoint,
                )?
                || !checkpointed_bytes_equal(
                    left.path.as_bytes(),
                    right.path.as_bytes(),
                    checkpoint,
                )?
                || left.format_evidence.len() != right.format_evidence.len()
                || !checkpointed_optional_string_equal(
                    left.format_probe_error.as_deref(),
                    right.format_probe_error.as_deref(),
                    checkpoint,
                )?
            {
                return Ok(false);
            }
            for (left_evidence, right_evidence) in
                left.format_evidence.iter().zip(&right.format_evidence)
            {
                if !checkpointed_bytes_equal(
                    left_evidence.as_bytes(),
                    right_evidence.as_bytes(),
                    checkpoint,
                )? {
                    return Ok(false);
                }
            }
        }
        checkpoint()?;
        Ok(true)
    }
}

impl SelectionPassSnapshot {
    fn matches_pass_checkpointed(
        &self,
        pass: &RetainedSelectionPass,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<bool, String> {
        checkpoint()?;
        if self.workspace != pass.workspace.identity()
            || self.directories.len() != pass.directories.len()
            || self.paths.len() != pass.paths.len()
            || self.memberships.len() != pass.memberships.len()
        {
            return Ok(false);
        }
        for ((left_route, left_identity), (right_route, right_directory)) in
            self.directories.iter().zip(&pass.directories)
        {
            checkpoint()?;
            if !checkpointed_path_equal(left_route, right_route, checkpoint)?
                || *left_identity != right_directory.identity()
            {
                return Ok(false);
            }
        }
        for ((left_route, left), (right_route, right)) in self.paths.iter().zip(&pass.paths) {
            checkpoint()?;
            if !checkpointed_path_equal(left_route, right_route, checkpoint)?
                || !snapshot_path_matches(left, right, checkpoint)?
            {
                return Ok(false);
            }
        }
        for ((left_route, left), (right_route, right)) in
            self.memberships.iter().zip(&pass.memberships)
        {
            checkpoint()?;
            if !checkpointed_path_equal(left_route, right_route, checkpoint)?
                || left.len() != right.len()
            {
                return Ok(false);
            }
            for (left_member, right_member) in left.iter().zip(right) {
                checkpoint()?;
                if left_member.kind != right_member.kind
                    || !checkpointed_bytes_equal(
                        left_member.name.as_encoded_bytes(),
                        right_member.name.as_encoded_bytes(),
                        checkpoint,
                    )?
                {
                    return Ok(false);
                }
            }
        }
        checkpoint()?;
        Ok(true)
    }
}

fn snapshot_path_matches(
    snapshot: &SnapshotPathObservation,
    retained: &RetainedPathObservation,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<bool, String> {
    match (snapshot, retained) {
        (
            SnapshotPathObservation::RegularFile {
                parent: left_parent,
                name: left_name,
                identity: left_identity,
                bytes: left_bytes,
            },
            RetainedPathObservation::RegularFile {
                parent: right_parent,
                name: right_name,
                identity: right_identity,
                bytes: right_bytes,
            },
        ) => {
            if *left_identity != *right_identity
                || !checkpointed_path_equal(left_parent, right_parent, checkpoint)?
                || !checkpointed_bytes_equal(
                    left_name.as_encoded_bytes(),
                    right_name.as_encoded_bytes(),
                    checkpoint,
                )?
            {
                return Ok(false);
            }
            match (left_bytes, right_bytes) {
                (Some(left), Some(right)) => checkpointed_bytes_equal(left, right, checkpoint),
                (None, None) => Ok(true),
                _ => Ok(false),
            }
        }
        (
            SnapshotPathObservation::OversizedRegularFile {
                parent: left_parent,
                name: left_name,
                identity: left_identity,
                maximum: left_maximum,
            },
            RetainedPathObservation::OversizedRegularFile {
                parent: right_parent,
                name: right_name,
                identity: right_identity,
                maximum: right_maximum,
            },
        ) => Ok(*left_identity == *right_identity
            && *left_maximum == *right_maximum
            && checkpointed_path_equal(left_parent, right_parent, checkpoint)?
            && checkpointed_bytes_equal(
                left_name.as_encoded_bytes(),
                right_name.as_encoded_bytes(),
                checkpoint,
            )?),
        (
            SnapshotPathObservation::UnresolvedRoute {
                ancestor: left_ancestor,
                route: left_route,
                classification: left_classification,
            },
            RetainedPathObservation::UnresolvedRoute {
                ancestor: right_ancestor,
                route: right_route,
                classification: right_classification,
            },
        ) => {
            if left_classification != right_classification
                || left_route.len() != right_route.len()
                || !checkpointed_path_equal(left_ancestor, right_ancestor, checkpoint)?
            {
                return Ok(false);
            }
            for (left, right) in left_route.iter().zip(right_route) {
                if !checkpointed_bytes_equal(
                    left.as_encoded_bytes(),
                    right.as_encoded_bytes(),
                    checkpoint,
                )? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn checkpointed_optional_string_equal(
    left: Option<&str>,
    right: Option<&str>,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<bool, String> {
    match (left, right) {
        (Some(left), Some(right)) => {
            checkpointed_bytes_equal(left.as_bytes(), right.as_bytes(), checkpoint)
        }
        (None, None) => Ok(true),
        _ => Ok(false),
    }
}

fn checkpointed_path_equal(
    left: &Path,
    right: &Path,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<bool, String> {
    checkpointed_bytes_equal(
        left.as_os_str().as_encoded_bytes(),
        right.as_os_str().as_encoded_bytes(),
        checkpoint,
    )
}

fn checkpointed_bytes_equal(
    left: &[u8],
    right: &[u8],
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<bool, String> {
    if left.len() != right.len() {
        return Ok(false);
    }
    for (left, right) in left
        .chunks(SELECTION_READ_CHUNK_BYTES)
        .zip(right.chunks(SELECTION_READ_CHUNK_BYTES))
    {
        checkpoint()?;
        if left != right {
            return Ok(false);
        }
        checkpoint()?;
    }
    Ok(true)
}

impl RetainedSourceSelectionEvidence {
    /// The retained workspace root every observation key is relative to.
    pub fn workspace_path(&self) -> &Path {
        self.workspace.path()
    }

    pub(crate) fn workspace_directory(&self) -> &RetainedDirectoryCapability {
        &self.workspace
    }

    pub fn validate(
        &self,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), SourceSelectionEvidenceError> {
        self.validate_complete_pass(None, deadline, cancellation)?;
        self.validate_complete_pass(None, deadline, cancellation)
    }

    pub(crate) fn created_source_workspace_identity(&self) -> Option<FileIdentity> {
        self.source_create
            .as_ref()
            .map(|_| self.workspace.identity())
    }

    /// Final validation after a retained apply published its files. A file the
    /// apply itself replaced legitimately carries a new identity, so for those
    /// paths (workspace-relative, with their planned post-images) the identity
    /// check yields to a byte check, and the project source map is discovered
    /// again to prove the admitted selection semantics did not move.
    pub fn validate_final_with_published(
        &self,
        published: &BTreeMap<PathBuf, Vec<u8>>,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), SourceSelectionEvidenceError> {
        self.validate_published_source(published, None, deadline, cancellation)
    }

    pub(crate) fn validate_published_source(
        &self,
        published: &BTreeMap<PathBuf, Vec<u8>>,
        root_members: Option<(&Path, &PublishedRootMembers)>,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), SourceSelectionEvidenceError> {
        if let Some(create) = &self.source_create {
            return self.validate_created_source(create, deadline, cancellation);
        }
        let touches_retained = published
            .keys()
            .any(|relative| self.paths.contains_key(relative));
        let root_members = root_members
            .filter(|(root, members)| !members.is_empty() && self.memberships.contains_key(*root));
        if !touches_retained && root_members.is_none() {
            return self.validate(deadline, cancellation);
        }
        self.validate_retained_pass(Some(published), None, root_members, deadline, cancellation)?;
        let mut checkpoint =
            || selection_checkpoint(deadline, cancellation).map_err(|error| error.to_string());
        let (map, _pass) = discover_source_map_pass(
            self.workspace.clone(),
            self.discovery.as_ref(),
            &mut checkpoint,
        )
        .map_err(SourceSelectionEvidenceError::provider)?;
        let semantic = CompleteProjectSourceSelection::from_map(&map, self.workspace.path());
        drop(map);
        let unchanged = self
            .admitted_semantic
            .matches_checkpointed(&semantic, &mut checkpoint)
            .map_err(SourceSelectionEvidenceError::provider)?;
        if !unchanged {
            return Err(SourceSelectionEvidenceError::changed(
                "project source-map semantics changed with the published files",
            ));
        }
        self.validate_retained_pass(Some(published), None, root_members, deadline, cancellation)
    }

    fn validate_complete_pass(
        &self,
        published: Option<&BTreeMap<PathBuf, Vec<u8>>>,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), SourceSelectionEvidenceError> {
        self.validate_retained_pass(published, None, None, deadline, cancellation)
    }

    fn validate_retained_pass(
        &self,
        published: Option<&BTreeMap<PathBuf, Vec<u8>>>,
        created_root: Option<&Path>,
        root_members: Option<(&Path, &PublishedRootMembers)>,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), SourceSelectionEvidenceError> {
        selection_checkpoint(deadline, cancellation)?;
        self.workspace
            .validate_named_identity()
            .map_err(changed_identity)?;
        if self.admitted_semantic.workspace_root != self.workspace.path() {
            return Err(SourceSelectionEvidenceError::provider(
                "project source-map semantic workspace does not match retained authority",
            ));
        }
        for directory in self.directories.values() {
            selection_checkpoint(deadline, cancellation)?;
            directory
                .validate_named_identity()
                .map_err(changed_identity)?;
            selection_checkpoint(deadline, cancellation)?;
        }
        for (relative, observation) in &self.paths {
            selection_checkpoint(deadline, cancellation)?;
            if created_root.is_some_and(|root| relative.starts_with(root)) {
                continue;
            }
            let planned = published.and_then(|published| published.get(relative));
            match observation {
                RetainedPathObservation::RegularFile {
                    parent,
                    name,
                    identity,
                    bytes,
                } => {
                    let parent = self.directories.get(parent).ok_or_else(|| {
                        SourceSelectionEvidenceError::provider(
                            "project source-map retained file parent authority is unavailable",
                        )
                    })?;
                    parent.validate_named_identity().map_err(changed_identity)?;
                    let file = match parent.retain_immediate_child_nofollow(name) {
                        Ok(RetainedChildCapability::RegularFile(file)) => file,
                        Ok(_) => {
                            return Err(SourceSelectionEvidenceError::changed(
                                "project source-map retained file kind changed",
                            ));
                        }
                        Err(error)
                            if error.kind() == ErrorKind::NotFound
                                || open_error_is_wrong_kind(&error) =>
                        {
                            return Err(SourceSelectionEvidenceError::changed(
                                "project source-map retained file changed",
                            ));
                        }
                        Err(error) => {
                            return Err(SourceSelectionEvidenceError::provider(format!(
                                "project source-map retained file cannot be reopened: {error}"
                            )));
                        }
                    };
                    match planned {
                        // The apply replaced this file itself, so its bytes
                        // must be exactly the planned post-image whether or
                        // not the admission retained the original bytes.
                        Some(post_image) => {
                            validate_regular_bytes(&file, post_image, deadline, cancellation)?;
                        }
                        None => {
                            if file.identity() != *identity {
                                return Err(SourceSelectionEvidenceError::changed(
                                    "project source-map retained file identity changed",
                                ));
                            }
                            if let Some(bytes) = bytes {
                                validate_regular_bytes(&file, bytes, deadline, cancellation)?;
                            }
                        }
                    }
                    file.validate_named_identity_relative()
                        .map_err(changed_identity)?;
                    drop(file);
                    parent.validate_named_identity().map_err(changed_identity)?;
                }
                RetainedPathObservation::OversizedRegularFile {
                    parent,
                    name,
                    identity,
                    maximum,
                } => {
                    let parent = self.directories.get(parent).ok_or_else(|| {
                        SourceSelectionEvidenceError::provider(
                            "project source-map retained oversized-file parent authority is unavailable",
                        )
                    })?;
                    parent.validate_named_identity().map_err(changed_identity)?;
                    let file = match parent.retain_immediate_child_nofollow(name) {
                        Ok(RetainedChildCapability::RegularFile(file)) => file,
                        Ok(_) => {
                            return Err(SourceSelectionEvidenceError::changed(
                                "project source-map oversized terminal file kind changed",
                            ));
                        }
                        Err(error)
                            if error.kind() == ErrorKind::NotFound
                                || open_error_is_wrong_kind(&error) =>
                        {
                            return Err(SourceSelectionEvidenceError::changed(
                                "project source-map oversized terminal file changed",
                            ));
                        }
                        Err(error) => {
                            return Err(SourceSelectionEvidenceError::provider(format!(
                                "project source-map oversized terminal file cannot be reopened: {error}"
                            )));
                        }
                    };
                    if let Some(post_image) = planned {
                        // The apply replaced this terminal itself: the new
                        // identity is legitimate, the bytes must be the plan.
                        validate_regular_bytes(&file, post_image, deadline, cancellation)?;
                    } else {
                        if file.identity() != *identity {
                            return Err(SourceSelectionEvidenceError::changed(
                                "project source-map oversized terminal file identity changed",
                            ));
                        }
                        let current_length = file
                            .try_clone_file()
                            .and_then(|file| file.metadata())
                            .map_err(changed_identity)?
                            .len();
                        if current_length <= *maximum as u64 {
                            return Err(SourceSelectionEvidenceError::changed(
                                "project source-map oversized terminal classification changed",
                            ));
                        }
                    }
                    file.validate_named_identity_relative()
                        .map_err(changed_identity)?;
                    drop(file);
                    parent.validate_named_identity().map_err(changed_identity)?;
                }
                RetainedPathObservation::UnresolvedRoute {
                    ancestor,
                    route,
                    classification,
                } => {
                    let ancestor = self.directories.get(ancestor).ok_or_else(|| {
                        SourceSelectionEvidenceError::provider(
                            "project source-map unresolved ancestor authority is unavailable",
                        )
                    })?;
                    validate_unresolved_route(ancestor, route, *classification)?;
                }
            }
            selection_checkpoint(deadline, cancellation)?;
        }
        for (relative, members) in &self.memberships {
            selection_checkpoint(deadline, cancellation)?;
            if created_root == Some(relative.as_path()) {
                continue;
            }
            let directory = self.directories.get(relative).ok_or_else(|| {
                SourceSelectionEvidenceError::provider(
                    "project source-map membership directory authority is unavailable",
                )
            })?;
            let extra = root_members
                .filter(|(root, _)| *root == relative)
                .map(|(_, extra)| extra);
            validate_membership(directory, members, extra, deadline, cancellation)?;
            selection_checkpoint(deadline, cancellation)?;
        }
        self.workspace
            .validate_named_identity()
            .map_err(changed_identity)?;
        selection_checkpoint(deadline, cancellation)
    }

    fn source_root_identity(&self, relative: &Path) -> Option<FileIdentity> {
        if relative.as_os_str().is_empty() || relative == Path::new(".") {
            return Some(self.workspace.identity());
        }
        self.directories
            .get(relative)
            .map(|directory| directory.identity())
    }

    pub fn validate_dry_result(
        &self,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), SourceSelectionEvidenceError> {
        self.validate(deadline, cancellation)
    }
}

fn validate_membership(
    directory: &RetainedDirectoryCapability,
    expected: &[SelectionMember],
    extra: Option<&PublishedRootMembers>,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<(), SourceSelectionEvidenceError> {
    directory
        .validate_named_identity()
        .map_err(changed_identity)?;
    let mut checkpoint_error = None;
    let expected_count = expected
        .len()
        .saturating_add(extra.map_or(0, |members| members.len()));
    let names = directory.read_immediate_names_bounded(expected_count.saturating_add(1), || {
        match selection_checkpoint(deadline, cancellation) {
            Ok(()) => Ok(()),
            Err(error) => {
                checkpoint_error = Some(error);
                Err(std::io::Error::new(
                    ErrorKind::Interrupted,
                    "project source-map membership validation stopped",
                ))
            }
        }
    });
    if let Some(error) = checkpoint_error {
        return Err(error);
    }
    let names = names.map_err(|error| {
        SourceSelectionEvidenceError::changed(format!(
            "project source-map retained directory membership changed: {error}"
        ))
    })?;
    let mut observed = Vec::with_capacity(names.len());
    let mut verified_extra = 0;
    for name in names {
        selection_checkpoint(deadline, cancellation)?;
        let (kind, identity) = match directory.retain_immediate_child_nofollow(&name) {
            Ok(RetainedChildCapability::Directory(child)) => {
                (SelectionMemberKind::Directory, Some(child.identity()))
            }
            Ok(RetainedChildCapability::RegularFile(child)) => {
                (SelectionMemberKind::RegularFile, Some(child.identity()))
            }
            Ok(RetainedChildCapability::ReparsePoint | RetainedChildCapability::Unsupported) => {
                (SelectionMemberKind::ReparseOrUnsupported, None)
            }
            Err(error) if open_error_is_wrong_kind(&error) => {
                (SelectionMemberKind::ReparseOrUnsupported, None)
            }
            Err(error) => {
                return Err(SourceSelectionEvidenceError::changed(format!(
                    "project source-map retained directory member changed: {error}"
                )));
            }
        };
        if let Some(&(expected_kind, expected_identity)) =
            extra.and_then(|members| members.get(&name))
        {
            if kind != expected_kind || identity != Some(expected_identity) {
                return Err(SourceSelectionEvidenceError::changed(
                    "project source-map publication entry changed",
                ));
            }
            verified_extra += 1;
            continue;
        }
        observed.push(SelectionMember { name, kind });
    }
    if observed == expected && verified_extra == extra.map_or(0, |members| members.len()) {
        directory
            .validate_named_identity()
            .map_err(changed_identity)
    } else {
        Err(SourceSelectionEvidenceError::changed(
            "project source-map retained directory membership changed",
        ))
    }
}

fn validate_unresolved_route(
    ancestor: &RetainedDirectoryCapability,
    route: &[OsString],
    expected: SelectionPathClassification,
) -> Result<(), SourceSelectionEvidenceError> {
    ancestor
        .validate_named_identity()
        .map_err(changed_identity)?;
    let Some(name) = route.first() else {
        return Err(SourceSelectionEvidenceError::provider(
            "project source-map unresolved route is empty",
        ));
    };
    let observed = match ancestor.retain_immediate_child_nofollow(name) {
        Ok(child) => classification_of_child(&child),
        Err(error) if error.kind() == ErrorKind::NotFound => SelectionPathClassification::Absent,
        Err(error) if open_error_is_wrong_kind(&error) => {
            SelectionPathClassification::ReparseOrUnsupported
        }
        Err(error) => {
            return Err(SourceSelectionEvidenceError::provider(format!(
                "project source-map unresolved route cannot be inspected: {error}"
            )));
        }
    };
    ancestor
        .validate_named_identity()
        .map_err(changed_identity)?;
    if observed == expected {
        Ok(())
    } else {
        Err(SourceSelectionEvidenceError::changed(
            "project source-map unresolved route changed",
        ))
    }
}

fn normal_components(relative: &Path) -> Result<Vec<OsString>, String> {
    let mut components = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(name) => components.push(name.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "project source-map route is not a closed workspace-relative path: {}",
                    relative.portable()
                ));
            }
        }
    }
    Ok(components)
}

fn relative_prefix(components: &[OsString], count: usize) -> PathBuf {
    components.iter().take(count).collect()
}

fn classification_of_child(child: &RetainedChildCapability) -> SelectionPathClassification {
    match child {
        RetainedChildCapability::Directory(_) => SelectionPathClassification::Directory,
        RetainedChildCapability::RegularFile(_) => SelectionPathClassification::RegularFile,
        RetainedChildCapability::ReparsePoint | RetainedChildCapability::Unsupported => {
            SelectionPathClassification::ReparseOrUnsupported
        }
    }
}

fn open_error_is_wrong_kind(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::InvalidInput | ErrorKind::InvalidData | ErrorKind::NotADirectory
    ) || is_link_loop_error(error)
}

fn stream_regular_exact_matches(
    file: &RetainedRegularFileCapability,
    expected: &[u8],
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<bool, String> {
    let mut file = file
        .try_clone_file()
        .map_err(|error| format!("project source-map input cannot be cloned: {error}"))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|error| format!("project source-map input cannot be rewound: {error}"))?;
    let mut chunk = [0_u8; SELECTION_READ_CHUNK_BYTES];
    let mut offset = 0_usize;
    loop {
        checkpoint()?;
        let read = file
            .read(&mut chunk)
            .map_err(|error| format!("project source-map input cannot be read: {error}"))?;
        if read == 0 {
            return Ok(offset == expected.len());
        }
        let Some(end) = offset.checked_add(read) else {
            return Ok(false);
        };
        if end > expected.len() || chunk[..read] != expected[offset..end] {
            return Ok(false);
        }
        offset = end;
        checkpoint()?;
    }
}

fn read_regular_exact(
    file: &RetainedRegularFileCapability,
    max_bytes: Option<usize>,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    #[cfg(any(test, feature = "test-support"))]
    record_regular_exact_read_attempt();
    let mut file = file
        .try_clone_file()
        .map_err(|error| format!("project source-map input cannot be cloned: {error}"))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|error| format!("project source-map input cannot be rewound: {error}"))?;
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; SELECTION_READ_CHUNK_BYTES];
    loop {
        checkpoint()?;
        let read = file
            .read(&mut chunk)
            .map_err(|error| format!("project source-map input cannot be read: {error}"))?;
        if read == 0 {
            break;
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            record_regular_exact_read_bytes(read);
            run_regular_exact_after_read_hook();
        }
        let next_len = bytes
            .len()
            .checked_add(read)
            .ok_or_else(|| "project source-map input length overflow".to_string())?;
        if let Some(maximum) = max_bytes.filter(|maximum| next_len > *maximum) {
            return Err(format!("project source-map input exceeds {maximum} bytes"));
        }
        bytes.extend_from_slice(&chunk[..read]);
        #[cfg(any(test, feature = "test-support"))]
        record_regular_exact_buffer_bytes(bytes.len());
        checkpoint()?;
    }
    Ok(bytes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceSelectionEvidenceErrorKind {
    Cancelled,
    Deadline,
    Changed,
    Provider,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSelectionEvidenceError {
    kind: SourceSelectionEvidenceErrorKind,
    message: String,
}

impl SourceSelectionEvidenceError {
    pub const fn kind(&self) -> SourceSelectionEvidenceErrorKind {
        self.kind
    }

    fn changed(message: impl Into<String>) -> Self {
        Self {
            kind: SourceSelectionEvidenceErrorKind::Changed,
            message: message.into(),
        }
    }

    fn provider(message: impl Into<String>) -> Self {
        Self {
            kind: SourceSelectionEvidenceErrorKind::Provider,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SourceSelectionEvidenceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message.fmt(formatter)
    }
}

impl std::error::Error for SourceSelectionEvidenceError {}

fn selection_checkpoint(
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<(), SourceSelectionEvidenceError> {
    if cancellation.is_cancelled() {
        Err(SourceSelectionEvidenceError {
            kind: SourceSelectionEvidenceErrorKind::Cancelled,
            message: "project source-map validation cancelled".to_string(),
        })
    } else if deadline.is_elapsed() {
        Err(SourceSelectionEvidenceError {
            kind: SourceSelectionEvidenceErrorKind::Deadline,
            message: "project source-map validation deadline exceeded".to_string(),
        })
    } else {
        Ok(())
    }
}

fn changed_identity(error: std::io::Error) -> SourceSelectionEvidenceError {
    SourceSelectionEvidenceError::changed(format!(
        "project source-map retained identity changed: {error}"
    ))
}

fn validate_regular_bytes(
    file: &RetainedRegularFileCapability,
    expected: &[u8],
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<(), SourceSelectionEvidenceError> {
    selection_checkpoint(deadline, cancellation)?;
    let mut file = file.try_clone_file().map_err(changed_identity)?;
    file.seek(SeekFrom::Start(0)).map_err(changed_identity)?;
    let mut chunk = [0_u8; SELECTION_READ_CHUNK_BYTES];
    let mut offset = 0_usize;
    loop {
        selection_checkpoint(deadline, cancellation)?;
        let read = file.read(&mut chunk).map_err(changed_identity)?;
        if read == 0 {
            break;
        }
        let end = offset.saturating_add(read);
        if end > expected.len() || chunk[..read] != expected[offset..end] {
            return Err(SourceSelectionEvidenceError::changed(
                "project source-map retained file bytes changed",
            ));
        }
        offset = end;
        selection_checkpoint(deadline, cancellation)?;
    }
    if offset == expected.len() {
        Ok(())
    } else {
        Err(SourceSelectionEvidenceError::changed(
            "project source-map retained file length changed",
        ))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn write(path: &Path, bytes: impl AsRef<[u8]>) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
    }

    /// rule: INV.APP.SOURCE-SELECTION-LIMITS
    #[test]
    pub(crate) fn unlimited_exact_work_still_rejects_counter_overflow() {
        let mut usage = SelectionEvidenceUsage::actor_admission();
        usage.exact_work_bytes = usize::MAX;
        assert_eq!(
            usage.charge_exact_work(1).unwrap_err(),
            "project source-map actor exact-work byte count overflowed"
        );
    }

    /// rule: INV.APP.SOURCE-SELECTION-LIMITS
    #[test]
    fn unbounded_selection_counters_refuse_overflow_without_mutation() {
        let mut usage = SelectionEvidenceUsage::actor_admission();
        usage.exact_retained_bytes = usize::MAX;
        usage.evidence_records = usize::MAX;
        usage.enumerated_members = usize::MAX;
        usage.unique_directories = usize::MAX;
        usage.route_and_name_bytes = usize::MAX;
        for result in [
            usage.ensure_exact_bytes(1),
            usage.ensure_records(1),
            usage.ensure_members(1),
            usage.ensure_directory(0),
            usage.ensure_route_bytes(1),
        ] {
            assert!(result.unwrap_err().ends_with("count overflowed"));
        }
        assert_eq!(
            [
                usage.exact_retained_bytes,
                usage.evidence_records,
                usage.enumerated_members,
                usage.unique_directories,
                usage.route_and_name_bytes
            ],
            [usize::MAX; 5]
        );
        assert_eq!(
            checked_route_byte_count([usize::MAX, 1]).unwrap_err(),
            "project source-map actor route/name byte count overflowed"
        );
    }

    /// rule: INV.APP.SOURCE-SELECTION-LIMITS
    #[test]
    #[ignore = "capacity proof rechecks 8 MiB content five times"]
    pub(crate) fn repeated_exact_observations_do_not_exhaust_a_pass_work_ceiling() {
        let root = tempfile::tempdir().unwrap();
        let relative = Path::new("shared/ConfigDumpInfo.xml");
        let bytes = vec![b' '; 8 * 1024 * 1024];
        write(&root.path().join(relative), &bytes);
        let workspace =
            RetainedDirectoryCapability::open(&root.path().canonicalize().unwrap()).unwrap();
        let mut pass = RetainedSelectionPass::new(workspace).unwrap();
        let mut checkpoint = || Ok(());

        for attempt in 0..5 {
            assert!(
                matches!(
                    pass.observe_regular(relative, bytes.len(), &mut checkpoint),
                    Ok(SelectionRegularObservation::Exact(_))
                ),
                "observation {attempt} hit a pass-wide work ceiling"
            );
        }
        assert_eq!(pass.usage.exact_retained_bytes, bytes.len());
    }

    /// rule: INV.APP.RETAINED-SOURCE-SELECTION-FINALITY
    #[test]
    fn published_root_membership_accepts_only_the_exact_journal_entries() {
        use std::ffi::OsStr;

        let root = tempfile::tempdir().unwrap();
        let selected = root.path().join("selected");
        std::fs::create_dir_all(selected.join("Payload")).unwrap();
        write(&selected.join("Owner.xml"), b"postimage");
        write(&selected.join(".unica-apply-known"), b"preimage");
        let directory =
            RetainedDirectoryCapability::open(&selected.canonicalize().unwrap()).unwrap();
        let expected = [SelectionMember {
            name: OsString::from("Owner.xml"),
            kind: SelectionMemberKind::RegularFile,
        }];
        let RetainedChildCapability::Directory(payload) = directory
            .retain_immediate_child_nofollow(OsStr::new("Payload"))
            .unwrap()
        else {
            panic!("expected published payload")
        };
        let RetainedChildCapability::RegularFile(recovery) = directory
            .retain_immediate_child_nofollow(OsStr::new(".unica-apply-known"))
            .unwrap()
        else {
            panic!("expected journal-owned preimage")
        };
        let additions = PublishedRootMembers::from([
            (
                OsString::from("Payload"),
                (SelectionMemberKind::Directory, payload.identity()),
            ),
            (
                OsString::from(".unica-apply-known"),
                (SelectionMemberKind::RegularFile, recovery.identity()),
            ),
        ]);
        drop(recovery);
        let verify = || {
            validate_membership(
                &directory,
                &expected,
                Some(&additions),
                ProviderDeadline::no_deadline(),
                &CancellationToken::default(),
            )
        };
        assert!(verify().is_ok());
        let foreign = selected.join(".unica-apply-foreign");
        write(&foreign, b"a file outside the journal");
        assert_eq!(
            verify().unwrap_err().kind(),
            SourceSelectionEvidenceErrorKind::Changed
        );
        std::fs::remove_file(foreign).unwrap();
        let recovery = selected.join(".unica-apply-known");
        std::fs::rename(&recovery, root.path().join("displaced-recovery")).unwrap();
        write(&recovery, b"preimage");
        assert_eq!(
            verify().unwrap_err().kind(),
            SourceSelectionEvidenceErrorKind::Changed
        );
    }

    #[test]
    pub(crate) fn retained_selection_pass_checks_membership_budget_before_enumeration() {
        let root = tempfile::tempdir().unwrap();
        write(&root.path().join("member.xml"), b"member");
        let workspace =
            RetainedDirectoryCapability::open(&std::fs::canonicalize(root.path()).unwrap())
                .unwrap();
        let _budgets = install_actor_selection_test_budgets(ActorSelectionTestBudgets {
            evidence_records: Some(1),
            ..ActorSelectionTestBudgets::generous()
        });
        let mut pass = RetainedSelectionPass::new(workspace.clone()).unwrap();
        let mut checkpoints = 0_usize;
        let mut checkpoint = || {
            checkpoints += 1;
            Ok(())
        };

        let error = pass
            .observe_membership(Path::new(""), &workspace, 8, &mut checkpoint)
            .err()
            .expect("membership enumeration happened despite an exhausted record budget");

        assert_eq!(
            error,
            "project source-map actor evidence-record budget exceeds 1 entries"
        );
        assert_eq!(checkpoints, 0, "membership was enumerated before rejection");
    }

    #[test]
    pub(crate) fn retained_selection_pass_checks_remaining_record_capacity_before_enumeration() {
        let root = tempfile::tempdir().unwrap();
        write(&root.path().join("a"), b"a");
        write(&root.path().join("b"), b"b");
        let workspace =
            RetainedDirectoryCapability::open(&std::fs::canonicalize(root.path()).unwrap())
                .unwrap();
        let _budgets = install_actor_selection_test_budgets(ActorSelectionTestBudgets {
            evidence_records: Some(2),
            ..ActorSelectionTestBudgets::generous()
        });
        let mut pass = RetainedSelectionPass::new(workspace.clone()).unwrap();
        reset_membership_test_metrics();
        let mut checkpoint = || Ok(());

        let error = pass
            .observe_membership(Path::new(""), &workspace, 2, &mut checkpoint)
            .err()
            .expect("membership enumerated with only its record header slot remaining");

        assert_eq!(
            error,
            "project source-map actor evidence-record budget exceeds 2 entries"
        );
        assert_eq!(
            membership_test_metrics().0,
            0,
            "membership was enumerated before its full requested record cost was admitted"
        );
    }

    #[test]
    pub(crate) fn retained_selection_pass_checks_remaining_name_capacity_before_enumeration() {
        let root = tempfile::tempdir().unwrap();
        write(&root.path().join("a"), b"a");
        write(&root.path().join("b"), b"b");
        let workspace =
            RetainedDirectoryCapability::open(&std::fs::canonicalize(root.path()).unwrap())
                .unwrap();
        let _budgets = install_actor_selection_test_budgets(ActorSelectionTestBudgets {
            route_and_name_bytes: Some(1),
            ..ActorSelectionTestBudgets::generous()
        });
        let mut pass = RetainedSelectionPass::new(workspace.clone()).unwrap();
        reset_membership_test_metrics();
        let mut checkpoint = || Ok(());

        let error = pass
            .observe_membership(Path::new(""), &workspace, 2, &mut checkpoint)
            .err()
            .expect("membership enumerated beyond its requested route/name capacity");

        assert_eq!(
            error,
            "project source-map actor route/name budget exceeds 1 bytes"
        );
        assert_eq!(
            membership_test_metrics().0,
            0,
            "membership was enumerated before its requested name capacity was admitted"
        );
    }

    #[test]
    pub(crate) fn retained_selection_pass_rejects_before_unseen_member_child_open() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("child")).unwrap();
        let workspace =
            RetainedDirectoryCapability::open(&std::fs::canonicalize(root.path()).unwrap())
                .unwrap();
        let _budgets = install_actor_selection_test_budgets(ActorSelectionTestBudgets {
            unique_directories: Some(1),
            ..ActorSelectionTestBudgets::generous()
        });
        let mut pass = RetainedSelectionPass::new(workspace.clone()).unwrap();
        reset_membership_test_metrics();
        let mut checkpoint = || Ok(());

        let error = pass
            .observe_membership(Path::new(""), &workspace, 1, &mut checkpoint)
            .err()
            .expect("membership opened a child after unique-directory capacity was exhausted");

        assert_eq!(
            error,
            "project source-map actor unique-directory budget exceeds 1 entries"
        );
        assert_eq!(
            membership_test_metrics().1,
            0,
            "an unseen member child capability was opened before directory admission"
        );
    }

    #[test]
    pub(crate) fn membership_overflow_probe_never_retains_more_names_than_charged() {
        let root = tempfile::tempdir().unwrap();
        write(&root.path().join("a"), b"a");
        write(&root.path().join("b"), b"b");
        let workspace =
            RetainedDirectoryCapability::open(&std::fs::canonicalize(root.path()).unwrap())
                .unwrap();
        let _budgets = install_actor_selection_test_budgets(ActorSelectionTestBudgets {
            enumerated_members: Some(1),
            ..ActorSelectionTestBudgets::generous()
        });
        let mut pass = RetainedSelectionPass::new(workspace.clone()).unwrap();
        reset_membership_test_metrics();
        let mut checkpoint = || Ok(());

        let error = pass
            .observe_membership(Path::new(""), &workspace, 1, &mut checkpoint)
            .err()
            .expect("membership overflow probe escaped its charged helper-vector bound");

        assert_eq!(
            error,
            "project source-map actor enumerated-member budget exceeds 1 entries"
        );
        assert!(
            membership_test_metrics().2 <= 1,
            "bounded helper returned more names than the one charged member slot"
        );
    }

    #[test]
    pub(crate) fn membership_zero_work_rejects_before_enumeration() {
        let root = tempfile::tempdir().unwrap();
        write(&root.path().join("member"), b"member");
        let workspace =
            RetainedDirectoryCapability::open(&std::fs::canonicalize(root.path()).unwrap())
                .unwrap();
        let _budgets = install_actor_selection_test_budgets(ActorSelectionTestBudgets {
            enumerated_members: Some(0),
            ..ActorSelectionTestBudgets::generous()
        });
        let mut pass = RetainedSelectionPass::new(workspace.clone()).unwrap();
        reset_membership_test_metrics();
        let mut checkpoint = || Ok(());

        let error = pass
            .observe_membership(Path::new(""), &workspace, 0, &mut checkpoint)
            .err()
            .expect("zero member work invoked enumeration");

        assert_eq!(
            error,
            "project source-map actor enumerated-member budget exceeds 0 entries"
        );
        assert_eq!(
            membership_test_metrics().0,
            0,
            "zero member work attempted directory enumeration"
        );
    }

    #[test]
    pub(crate) fn membership_child_record_cost_is_preflighted_before_open() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("child")).unwrap();
        let workspace =
            RetainedDirectoryCapability::open(&std::fs::canonicalize(root.path()).unwrap())
                .unwrap();
        let _budgets = install_actor_selection_test_budgets(ActorSelectionTestBudgets {
            evidence_records: Some(3),
            enumerated_members: Some(1),
            unique_directories: Some(2),
            ..ActorSelectionTestBudgets::generous()
        });
        let mut pass = RetainedSelectionPass::new(workspace.clone()).unwrap();
        reset_membership_test_metrics();
        let mut checkpoint = || Ok(());

        let error = pass
            .observe_membership(Path::new(""), &workspace, 1, &mut checkpoint)
            .err()
            .expect("unseen member opened before its possible directory record was admitted");

        assert_eq!(
            error,
            "project source-map actor evidence-record budget exceeds 3 entries"
        );
        assert_eq!(
            membership_test_metrics().1,
            0,
            "unseen membership child opened before directory record preflight"
        );
    }

    #[test]
    pub(crate) fn membership_child_route_cost_is_preflighted_before_open() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("child")).unwrap();
        let workspace =
            RetainedDirectoryCapability::open(&std::fs::canonicalize(root.path()).unwrap())
                .unwrap();
        let _budgets = install_actor_selection_test_budgets(ActorSelectionTestBudgets {
            evidence_records: Some(4),
            enumerated_members: Some(1),
            unique_directories: Some(2),
            route_and_name_bytes: Some(5),
            ..ActorSelectionTestBudgets::generous()
        });
        let mut pass = RetainedSelectionPass::new(workspace.clone()).unwrap();
        reset_membership_test_metrics();
        let mut checkpoint = || Ok(());

        let error = pass
            .observe_membership(Path::new(""), &workspace, 1, &mut checkpoint)
            .err()
            .expect("unseen member opened before its possible directory route was admitted");

        assert_eq!(
            error,
            "project source-map actor route/name budget exceeds 5 bytes"
        );
        assert_eq!(
            membership_test_metrics().1,
            0,
            "unseen membership child opened before directory route preflight"
        );
    }

    /// rule: INV.APP.SOURCE-SELECTION-LIMITS
    #[test]
    pub(crate) fn retained_exact_read_never_appends_a_growth_chunk_past_the_limit() {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("marker.xml");
        write(&marker, b"1234");
        let workspace =
            RetainedDirectoryCapability::open(&std::fs::canonicalize(root.path()).unwrap())
                .unwrap();
        let mut pass = RetainedSelectionPass::new(workspace).unwrap();
        reset_regular_exact_read_metrics();
        let grow_marker = marker.clone();
        let _hook = install_regular_exact_after_read_hook(move || {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(grow_marker)
                .unwrap();
            std::io::Write::write_all(&mut file, b"5678").unwrap();
        });
        let mut checkpoint = || Ok(());

        let error = pass
            .observe_regular(Path::new("marker.xml"), 4, &mut checkpoint)
            .err()
            .expect("concurrent file growth escaped the exact-read maximum");

        assert_eq!(error, "project source-map input exceeds 4 bytes");
        assert_eq!(
            regular_exact_read_metrics().2,
            4,
            "a concurrent growth chunk was appended before the exact-read limit check"
        );
    }

    #[test]
    pub(crate) fn retained_selection_pass_checks_record_budget_before_regular_open() {
        let root = tempfile::tempdir().unwrap();
        write(&root.path().join("marker.xml"), b"marker");
        let workspace =
            RetainedDirectoryCapability::open(&std::fs::canonicalize(root.path()).unwrap())
                .unwrap();
        let _budgets = install_actor_selection_test_budgets(ActorSelectionTestBudgets {
            evidence_records: Some(1),
            ..ActorSelectionTestBudgets::generous()
        });
        let mut pass = RetainedSelectionPass::new(workspace).unwrap();
        reset_regular_path_child_open_attempts();
        let mut checkpoint = || Ok(());

        let error = pass
            .observe_regular_presence(Path::new("marker.xml"), &mut checkpoint)
            .err()
            .expect("regular input was opened despite an exhausted record budget");

        assert_eq!(
            error,
            "project source-map actor evidence-record budget exceeds 1 entries"
        );
        assert_eq!(
            regular_path_child_open_attempts(),
            0,
            "regular input was opened before rejection"
        );
    }

    /// rule: INV.APP.SOURCE-SELECTION-LIMITS
    #[test]
    pub(crate) fn retained_selection_pass_deduplicates_repeated_observations() {
        let root = tempfile::tempdir().unwrap();
        write(&root.path().join("source/marker.xml"), b"marker");
        let workspace =
            RetainedDirectoryCapability::open(&std::fs::canonicalize(root.path()).unwrap())
                .unwrap();
        let mut pass = RetainedSelectionPass::new(workspace).unwrap();
        let mut checkpoint = || Ok(());

        let directory = match pass
            .observe_directory(Path::new("source"), &mut checkpoint)
            .unwrap()
        {
            RetainedDirectoryObservation::Present(directory) => directory,
            RetainedDirectoryObservation::AbsentOrWrongKind => panic!("source directory absent"),
            RetainedDirectoryObservation::PermissionDenied(reason) => panic!("{reason}"),
        };
        pass.observe_regular(Path::new("source/marker.xml"), 32, &mut checkpoint)
            .unwrap();
        pass.observe_membership(Path::new("source"), &directory, 8, &mut checkpoint)
            .unwrap();
        let once = pass.observation_counts_for_test();

        let repeated_directory = match pass
            .observe_directory(Path::new("source"), &mut checkpoint)
            .unwrap()
        {
            RetainedDirectoryObservation::Present(directory) => directory,
            RetainedDirectoryObservation::AbsentOrWrongKind => panic!("source directory absent"),
            RetainedDirectoryObservation::PermissionDenied(reason) => panic!("{reason}"),
        };
        pass.observe_regular(Path::new("source/marker.xml"), 32, &mut checkpoint)
            .unwrap();
        pass.observe_membership(Path::new("source"), &repeated_directory, 8, &mut checkpoint)
            .unwrap();

        assert_eq!(
            pass.observation_counts_for_test(),
            once,
            "repeated identical observations consumed new evidence/handle records"
        );
    }

    /// rule: INV.APP.RETAINED-SOURCE-SELECTION-FINALITY
    #[test]
    pub(crate) fn retained_selection_pass_rejects_inconsistent_directory_repeat() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("source");
        std::fs::create_dir(&directory).unwrap();
        let workspace =
            RetainedDirectoryCapability::open(&std::fs::canonicalize(root.path()).unwrap())
                .unwrap();
        let mut pass = RetainedSelectionPass::new(workspace).unwrap();
        let mut checkpoint = || Ok(());
        pass.observe_directory(Path::new("source"), &mut checkpoint)
            .unwrap();
        std::fs::rename(&directory, root.path().join("displaced")).unwrap();
        std::fs::create_dir(&directory).unwrap();

        let error = pass
            .observe_directory(Path::new("source"), &mut checkpoint)
            .err()
            .expect("inconsistent repeated directory identity was accepted");

        assert_eq!(
            error,
            "project source-map actor observation changed within one pass: source"
        );
    }

    /// rule: INV.APP.RETAINED-SOURCE-SELECTION-FINALITY
    #[test]
    pub(crate) fn retained_selection_pass_rejects_inconsistent_membership_repeat() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("source");
        std::fs::create_dir(&directory).unwrap();
        let workspace =
            RetainedDirectoryCapability::open(&std::fs::canonicalize(root.path()).unwrap())
                .unwrap();
        let mut pass = RetainedSelectionPass::new(workspace).unwrap();
        let mut checkpoint = || Ok(());
        let retained = match pass
            .observe_directory(Path::new("source"), &mut checkpoint)
            .unwrap()
        {
            RetainedDirectoryObservation::Present(directory) => directory,
            RetainedDirectoryObservation::AbsentOrWrongKind => panic!("source directory absent"),
            RetainedDirectoryObservation::PermissionDenied(reason) => panic!("{reason}"),
        };
        pass.observe_membership(Path::new("source"), &retained, 8, &mut checkpoint)
            .unwrap();
        write(&directory.join("appeared.xml"), b"new");

        let error = pass
            .observe_membership(Path::new("source"), &retained, 8, &mut checkpoint)
            .err()
            .expect("inconsistent repeated membership was accepted");

        assert_eq!(
            error,
            "project source-map actor observation changed within one pass: source"
        );
    }
}

/// Assertion bodies registered once by the trusted composition's tests with
/// the real source discovery backend. Retained evidence and fault state stay
/// private to this owner.
#[cfg(feature = "test-support")]
#[path = "../tests/support/selection_contract_tests.rs"]
pub mod contract_tests;
