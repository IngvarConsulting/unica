use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use unica_source_contract::ProjectSourceSet;

// resource-limit: project-health.diagnostic-paths
// class: step
// unit: count
// scope: record
// value: 20
// resource: Число образцов путей в одной диагностике проверки здоровья проекта.
// status: unproven
// origin: коммит 8fc39c953 (typed health report model)
// problem: неизвестно
// on-reach: образцы усекаются, полное число сохраняется в count; команды исправления не предлагаются
pub const MAX_PROJECT_DIAGNOSTIC_PATHS: usize = 20;
// resource-limit: project-health.diagnostic-evidence
// class: step
// unit: count
// scope: record
// value: 20
// resource: Число записей свидетельств в одной диагностике проверки здоровья проекта.
// status: unproven
// origin: коммит 8fc39c953 (typed health report model)
// problem: неизвестно
// on-reach: тихо: свидетельства сверх 20 отбрасываются
pub const MAX_PROJECT_DIAGNOSTIC_EVIDENCE: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticScope {
    Workspace,
    Repository,
    SourceSet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ProjectCheckStatus {
    Passed,
    Failed,
    NotRun,
    NotApplicable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProjectCheckId {
    SourceDiscovery,
    SourceLayout,
    SourceFormat,
    SourceGeneratedPaths,
    RepositoryDiscovery,
    RepositoryIndex,
    RepositoryIgnore,
    RepositoryGeneratedPaths,
    RepositoryConfigDumpInfo,
    RepositoryAttributes,
    RepositoryIndexEol,
    RepositoryWorkingEol,
    RepositoryLfs,
}

impl ProjectCheckId {
    pub const ALL: [Self; 13] = [
        Self::SourceDiscovery,
        Self::SourceLayout,
        Self::SourceFormat,
        Self::SourceGeneratedPaths,
        Self::RepositoryDiscovery,
        Self::RepositoryIndex,
        Self::RepositoryIgnore,
        Self::RepositoryGeneratedPaths,
        Self::RepositoryConfigDumpInfo,
        Self::RepositoryAttributes,
        Self::RepositoryIndexEol,
        Self::RepositoryWorkingEol,
        Self::RepositoryLfs,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SourceDiscovery => "source.discovery",
            Self::SourceLayout => "source.layout",
            Self::SourceFormat => "source.format",
            Self::SourceGeneratedPaths => "source.generated_paths",
            Self::RepositoryDiscovery => "repository.discovery",
            Self::RepositoryIndex => "repository.index",
            Self::RepositoryIgnore => "repository.ignore",
            Self::RepositoryGeneratedPaths => "repository.generated_paths",
            Self::RepositoryConfigDumpInfo => "repository.config_dump_info",
            Self::RepositoryAttributes => "repository.attributes",
            Self::RepositoryIndexEol => "repository.index_eol",
            Self::RepositoryWorkingEol => "repository.working_eol",
            Self::RepositoryLfs => "repository.lfs",
        }
    }

    pub const fn scope(self) -> DiagnosticScope {
        match self {
            Self::SourceDiscovery => DiagnosticScope::Workspace,
            Self::SourceLayout | Self::SourceFormat | Self::SourceGeneratedPaths => {
                DiagnosticScope::SourceSet
            }
            Self::RepositoryDiscovery
            | Self::RepositoryIndex
            | Self::RepositoryIgnore
            | Self::RepositoryGeneratedPaths
            | Self::RepositoryConfigDumpInfo
            | Self::RepositoryAttributes
            | Self::RepositoryIndexEol
            | Self::RepositoryWorkingEol
            | Self::RepositoryLfs => DiagnosticScope::Repository,
        }
    }

    const fn is_source_scoped(self) -> bool {
        matches!(
            self,
            Self::SourceLayout | Self::SourceFormat | Self::SourceGeneratedPaths
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectCheckOutcome {
    Completed,
    NotRun { reason: String },
    NotApplicable { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCheckObservation {
    pub id: ProjectCheckId,
    pub scope: DiagnosticScope,
    pub source_set: Option<String>,
    pub outcome: ProjectCheckOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemediationCommand {
    pub program: String,
    pub argv: Vec<String>,
    pub cwd: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Remediation {
    pub summary: String,
    pub steps: Vec<String>,
    pub commands: Vec<RemediationCommand>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectCheck {
    pub id: String,
    pub scope: DiagnosticScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_set: Option<String>,
    pub status: ProjectCheckStatus,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDiagnostic {
    pub code: String,
    pub severity: DiagnosticSeverity,
    pub scope: DiagnosticScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_set: Option<String>,
    pub paths: Vec<String>,
    pub count: usize,
    pub message: String,
    pub evidence: Vec<String>,
    pub remediation: Remediation,
}

pub struct ProjectHealthSnapshot {
    pub workspace_root: String,
    pub cache_root: String,
    pub repository_root: Option<String>,
    pub source_sets: Option<Vec<ProjectSourceSet>>,
    pub source_targets_complete: bool,
    pub observations: Vec<ProjectCheckObservation>,
    pub facts: Vec<ProjectHealthFact>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectHealthInspectionError {
    Cancelled,
    Fatal(String),
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectHealthReport {
    pub workspace_root: String,
    pub cache_root: String,
    pub ready: bool,
    pub repository_ready: bool,
    pub checks: Vec<ProjectCheck>,
    pub source_sets: Option<Vec<ProjectSourceSet>>,
    pub diagnostics: Vec<ProjectDiagnostic>,
    #[serde(skip)]
    pub inspection_complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectHealthFact {
    SourceInspectionIncomplete {
        reason: String,
    },
    NoSourceSets,
    SourceRootIsWorkspace {
        source_set: String,
        path: String,
        evidence: Vec<String>,
    },
    SourcePathMissing {
        source_set: String,
        path: String,
    },
    SourcePathUnsafe {
        source_set: String,
        path: String,
        reason: String,
    },
    SourceNameAmbiguous {
        name: String,
        count: usize,
    },
    SourceFormatInvalid {
        source_set: String,
        evidence: Vec<String>,
    },
    SourceFormatUnknown {
        source_set: String,
        evidence: Vec<String>,
    },
    CacheInsideSourceSet {
        source_set: String,
        source_root: String,
        cache_root: String,
    },
    GeneratedBuildPresent {
        source_set: String,
        path: String,
    },
    GitRepositoryAbsent,
    GitExecutableUnavailable {
        reason: String,
    },
    GitInspectionTimeout {
        check: ProjectCheckId,
        source_set: Option<String>,
    },
    GitInspectionIncomplete {
        check: ProjectCheckId,
        source_set: Option<String>,
        reason: String,
    },
    GitInspectionIncompleteCounted {
        check: ProjectCheckId,
        source_set: Option<String>,
        reason: String,
        count: usize,
    },
    GitPathIdentityCollision {
        check: ProjectCheckId,
        source_set: Option<String>,
        reason: String,
        first_path: String,
        first_role: String,
        second_path: String,
        second_role: String,
    },
    IgnoreRuleMissing {
        source_set: Option<String>,
        path: String,
    },
    IgnoreRuleLocalOnly {
        source_set: Option<String>,
        path: String,
        origin: String,
    },
    GeneratedPathTracked {
        source_set: Option<String>,
        path: String,
    },
    RuntimeSidecarTracked {
        source_set: String,
        path: String,
    },
    ConfigDumpInfoUnclassified {
        source_set: Option<String>,
        path: String,
        reason: String,
    },
    AttributesLocalOnly {
        source_set: String,
        path: String,
        evidence: Vec<String>,
    },
    TextPolicyMissing {
        source_set: String,
        path: String,
    },
    BinaryPolicyMissing {
        source_set: String,
        path: String,
    },
    TextResourceMarkedBinary {
        source_set: String,
        path: String,
    },
    IndexEolNotLf {
        source_set: String,
        path: String,
        observed: String,
    },
    MixedEol {
        source_set: String,
        path: String,
    },
    WorkingEolUnsupported {
        source_set: String,
        path: String,
        observed: String,
    },
    LfsConsider {
        source_set: String,
        count: usize,
        total_bytes: u64,
        largest_path: String,
        largest_bytes: u64,
        single_threshold_bytes: u64,
        aggregate_threshold_bytes: u64,
        paths: Vec<String>,
    },
    /// `count` more facts of the same diagnostic as `like`, beyond the facts
    /// with the smallest paths that [`ProjectHealthFacts`] keeps. `evidence`
    /// holds the smallest evidence of the whole group.
    Additional {
        like: Box<ProjectHealthFact>,
        count: usize,
        evidence: Vec<String>,
    },
}

/// Facts grouped by their diagnostic and held in bounded memory: per group a
/// checked count, the facts with the [`MAX_PROJECT_DIAGNOSTIC_PATHS`] smallest
/// distinct paths and the [`MAX_PROJECT_DIAGNOSTIC_EVIDENCE`] smallest
/// evidence. The report built from [`ProjectHealthFacts::into_facts`] equals
/// the report built from every pushed fact.
#[derive(Debug, Default)]
pub struct ProjectHealthFacts {
    groups: BTreeMap<DiagnosticGroupKey, FactGroup>,
}

#[derive(Debug)]
struct FactGroup {
    kept: BTreeMap<Vec<String>, ProjectHealthFact>,
    additional: usize,
    /// A fact of this diagnostic, kept even when every pushed fact was an
    /// `Additional`, so the count is never published without its kind.
    like: ProjectHealthFact,
    evidence: BTreeSet<String>,
}

impl ProjectHealthFacts {
    /// Add one fact. A count that no longer fits `usize` is an error.
    pub fn push(&mut self, fact: ProjectHealthFact) -> Result<(), String> {
        let seed = diagnostic_seed(&fact);
        let group = self
            .groups
            .entry(DiagnosticGroupKey::of(&seed))
            .or_insert_with(|| FactGroup {
                kept: BTreeMap::new(),
                additional: 0,
                like: match &fact {
                    ProjectHealthFact::Additional { like, .. } => like.as_ref().clone(),
                    fact => fact.clone(),
                },
                evidence: BTreeSet::new(),
            });
        for evidence in seed.evidence {
            group.evidence.insert(evidence);
            if group.evidence.len() > MAX_PROJECT_DIAGNOSTIC_EVIDENCE {
                group.evidence.pop_last();
            }
        }
        let mut paths = seed.paths;
        paths.sort();
        paths.dedup();
        let dropped = if matches!(fact, ProjectHealthFact::Additional { .. })
            || group.kept.contains_key(&paths)
        {
            Some(seed.count)
        } else {
            group.kept.insert(paths, fact);
            if group.kept.len() > MAX_PROJECT_DIAGNOSTIC_PATHS {
                group
                    .kept
                    .pop_last()
                    .map(|(_, fact)| diagnostic_seed(&fact).count)
            } else {
                None
            }
        };
        if let Some(count) = dropped {
            group.additional = group
                .additional
                .checked_add(count)
                .ok_or("project health fact count overflow")?;
        }
        Ok(())
    }

    pub fn extend(
        &mut self,
        facts: impl IntoIterator<Item = ProjectHealthFact>,
    ) -> Result<(), String> {
        facts.into_iter().try_for_each(|fact| self.push(fact))
    }

    /// Keep only the groups whose source set `keep` accepts.
    pub fn retain_source_sets(&mut self, keep: impl Fn(Option<&str>) -> bool) {
        self.groups.retain(|key, _| keep(key.source_set.as_deref()));
    }

    pub fn into_facts(self) -> Vec<ProjectHealthFact> {
        let mut facts = Vec::new();
        for group in self.groups.into_values() {
            facts.extend(group.kept.into_values());
            if group.additional > 0 {
                facts.push(ProjectHealthFact::Additional {
                    like: Box::new(group.like),
                    count: group.additional,
                    evidence: group.evidence.into_iter().collect(),
                });
            }
        }
        facts
    }
}

pub fn evaluate_project_health(
    snapshot: ProjectHealthSnapshot,
) -> Result<ProjectHealthReport, String> {
    validate_snapshot(&snapshot)?;
    let inspection_complete = !snapshot
        .facts
        .iter()
        .any(|fact| incomplete_fact_reason(fact).is_some());
    let mut groups = BTreeMap::<DiagnosticGroupKey, DiagnosticGroup>::new();
    let mut failed_checks = BTreeMap::<CheckKey, String>::new();
    for fact in &snapshot.facts {
        let seed = diagnostic_seed(fact);
        let group = groups
            .entry(DiagnosticGroupKey::of(&seed))
            .or_insert_with(|| DiagnosticGroup {
                paths: BTreeSet::new(),
                count: 0,
                evidence: BTreeSet::new(),
                remediation_kind: seed.remediation_kind,
            });
        group.count = group
            .count
            .checked_add(seed.count)
            .ok_or("project_health_snapshot_invalid: diagnostic count overflow")?;
        for path in seed.paths {
            group.paths.insert(path);
            if group.paths.len() > MAX_PROJECT_DIAGNOSTIC_PATHS {
                group.paths.pop_last();
            }
        }
        for evidence in seed.evidence {
            group.evidence.insert(evidence);
            if group.evidence.len() > MAX_PROJECT_DIAGNOSTIC_EVIDENCE {
                group.evidence.pop_last();
            }
        }
        if seed.severity == DiagnosticSeverity::Error {
            failed_checks
                .entry(seed.check)
                .or_insert_with(|| seed.message);
        }
    }
    let mut diagnostics = groups
        .into_iter()
        .map(|(key, group)| {
            let paths = group.paths.into_iter().collect::<Vec<_>>();
            let remediation = remediation_for(
                group.remediation_kind,
                group.count,
                &paths,
                snapshot.repository_root.as_deref(),
            );
            ProjectDiagnostic {
                code: key.code.into(),
                severity: key.severity,
                scope: key.scope,
                source_set: key.source_set,
                paths,
                count: group.count,
                message: key.message,
                evidence: group.evidence.into_iter().collect(),
                remediation,
            }
        })
        .collect::<Vec<_>>();
    diagnostics.sort_by(|left, right| {
        (
            severity_rank(left.severity),
            left.scope,
            left.source_set.as_deref(),
            left.code.as_str(),
            left.paths.first().map(String::as_str),
        )
            .cmp(&(
                severity_rank(right.severity),
                right.scope,
                right.source_set.as_deref(),
                right.code.as_str(),
                right.paths.first().map(String::as_str),
            ))
    });
    let mut checks = snapshot
        .observations
        .iter()
        .map(|observation| {
            let key = CheckKey::from_observation(observation);
            let aggregate_failure = observation
                .source_set
                .is_none()
                .then_some(())
                .and_then(|()| {
                    failed_checks.iter().find_map(|(failed, reason)| {
                        (failed.id == observation.id && failed.scope == observation.scope)
                            .then(|| reason.clone())
                    })
                });
            let (status, reason) = match &observation.outcome {
                ProjectCheckOutcome::Completed if failed_checks.contains_key(&key) => {
                    (ProjectCheckStatus::Failed, failed_checks.get(&key).cloned())
                }
                ProjectCheckOutcome::Completed if aggregate_failure.is_some() => {
                    (ProjectCheckStatus::Failed, aggregate_failure)
                }
                ProjectCheckOutcome::Completed => (ProjectCheckStatus::Passed, None),
                ProjectCheckOutcome::NotRun { reason } => {
                    (ProjectCheckStatus::NotRun, Some(reason.clone()))
                }
                ProjectCheckOutcome::NotApplicable { reason } => {
                    (ProjectCheckStatus::NotApplicable, Some(reason.clone()))
                }
            };
            ProjectCheck {
                id: observation.id.as_str().into(),
                scope: observation.scope,
                source_set: observation.source_set.clone(),
                status,
                reason,
            }
        })
        .collect::<Vec<_>>();
    checks.sort_by(|left, right| {
        (left.scope, left.id.as_str(), left.source_set.as_deref()).cmp(&(
            right.scope,
            right.id.as_str(),
            right.source_set.as_deref(),
        ))
    });
    let ready = !checks.iter().any(|check| {
        matches!(
            check.scope,
            DiagnosticScope::Workspace | DiagnosticScope::SourceSet
        ) && matches!(
            check.status,
            ProjectCheckStatus::Failed | ProjectCheckStatus::NotRun
        )
    });
    let repository_ready = !checks.iter().any(|check| {
        check.scope == DiagnosticScope::Repository
            && check.id != ProjectCheckId::RepositoryLfs.as_str()
            && matches!(
                check.status,
                ProjectCheckStatus::Failed | ProjectCheckStatus::NotRun
            )
    });
    Ok(ProjectHealthReport {
        workspace_root: snapshot.workspace_root,
        cache_root: snapshot.cache_root,
        ready,
        repository_ready,
        checks,
        source_sets: snapshot.source_sets,
        diagnostics,
        inspection_complete,
    })
}

fn incomplete_fact_reason(fact: &ProjectHealthFact) -> Option<&str> {
    match fact {
        ProjectHealthFact::Additional { like, .. } => incomplete_fact_reason(like),
        ProjectHealthFact::GitInspectionTimeout { .. } => Some("Git inspection timed out"),
        ProjectHealthFact::GitInspectionIncomplete { reason, .. }
        | ProjectHealthFact::GitInspectionIncompleteCounted { reason, .. }
        | ProjectHealthFact::GitPathIdentityCollision { reason, .. } => Some(reason),
        ProjectHealthFact::SourceInspectionIncomplete { reason } => Some(reason),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CheckKey {
    id: ProjectCheckId,
    scope: DiagnosticScope,
    source_set: Option<String>,
}

impl CheckKey {
    fn from_observation(observation: &ProjectCheckObservation) -> Self {
        Self {
            id: observation.id,
            scope: observation.scope,
            source_set: observation.source_set.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DiagnosticGroupKey {
    code: &'static str,
    severity: DiagnosticSeverity,
    scope: DiagnosticScope,
    source_set: Option<String>,
    message: String,
}

impl DiagnosticGroupKey {
    fn of(seed: &DiagnosticSeed) -> Self {
        Self {
            code: seed.code,
            severity: seed.severity,
            scope: seed.check.scope,
            source_set: seed.check.source_set.clone(),
            message: seed.message.clone(),
        }
    }
}

struct DiagnosticGroup {
    paths: BTreeSet<String>,
    count: usize,
    evidence: BTreeSet<String>,
    remediation_kind: RemediationKind,
}

struct DiagnosticSeed {
    code: &'static str,
    severity: DiagnosticSeverity,
    check: CheckKey,
    paths: Vec<String>,
    count: usize,
    message: String,
    evidence: Vec<String>,
    remediation_kind: RemediationKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemediationKind {
    InspectSourceConfig,
    ConfigureSourceSet,
    SeparateSourceRoot,
    CorrectSourcePath,
    UniqueSourceSetNames,
    ResolveSourceFormat,
    MoveCacheOutsideSource,
    RemoveGeneratedBuild,
    InitializeRepository,
    InstallGit,
    RetryInspection,
    UpgradeGitForPartialClone,
    ResolveGitPathIdentityConflict,
    TrackIgnorePolicy,
    ReviewTrackedGeneratedPath,
    TrackPortableAttributes,
    TrackTextAttributes,
    TrackBinaryAttributes,
    CorrectTextRole,
    InspectStagedTextBytes,
    NormalizeIndexEol,
    NormalizeWorkingEol,
    RepairBareCrEol,
    RuntimeSidecar,
    ManualReview,
    Advisory,
}

fn validate_snapshot(snapshot: &ProjectHealthSnapshot) -> Result<(), String> {
    let mut observation_keys = BTreeSet::new();
    for observation in &snapshot.observations {
        if observation.scope != observation.id.scope() {
            return snapshot_error(format!(
                "{} has scope {:?}, expected {:?}",
                observation.id.as_str(),
                observation.scope,
                observation.id.scope()
            ));
        }
        if observation.id.is_source_scoped() && observation.source_set.is_none() {
            return snapshot_error(format!("{} requires sourceSet", observation.id.as_str()));
        }
        let key = CheckKey::from_observation(observation);
        if !observation_keys.insert(key) {
            return snapshot_error(format!(
                "duplicate observation for {}",
                observation.id.as_str()
            ));
        }
    }
    for required in [
        ProjectCheckId::SourceDiscovery,
        ProjectCheckId::RepositoryDiscovery,
        ProjectCheckId::RepositoryIndex,
        ProjectCheckId::RepositoryIgnore,
        ProjectCheckId::RepositoryGeneratedPaths,
        ProjectCheckId::RepositoryConfigDumpInfo,
        ProjectCheckId::RepositoryAttributes,
        ProjectCheckId::RepositoryIndexEol,
        ProjectCheckId::RepositoryWorkingEol,
        ProjectCheckId::RepositoryLfs,
    ] {
        if !snapshot
            .observations
            .iter()
            .any(|observation| observation.id == required)
        {
            return snapshot_error(format!("missing observation for {}", required.as_str()));
        }
    }
    if snapshot.source_targets_complete && snapshot.source_sets.is_none() {
        return snapshot_error("source targets are complete but sourceSets are unavailable".into());
    }
    if let Some(source_sets) = snapshot.source_sets.as_ref() {
        let mut source_set_name_counts = BTreeMap::<&str, usize>::new();
        for source_set in source_sets {
            *source_set_name_counts
                .entry(source_set.name.as_str())
                .or_default() += 1;
        }
        for source_set in source_sets {
            if source_set_name_counts.get(source_set.name.as_str()) != Some(&1) {
                continue;
            }
            for required in [
                ProjectCheckId::SourceLayout,
                ProjectCheckId::SourceFormat,
                ProjectCheckId::SourceGeneratedPaths,
            ] {
                if !snapshot.observations.iter().any(|observation| {
                    observation.id == required
                        && observation.source_set.as_deref() == Some(source_set.name.as_str())
                }) {
                    return snapshot_error(format!(
                        "missing {} observation for source set {}",
                        required.as_str(),
                        source_set.name
                    ));
                }
            }
            for required in [
                ProjectCheckId::RepositoryIgnore,
                ProjectCheckId::RepositoryGeneratedPaths,
                ProjectCheckId::RepositoryConfigDumpInfo,
                ProjectCheckId::RepositoryAttributes,
                ProjectCheckId::RepositoryIndexEol,
                ProjectCheckId::RepositoryWorkingEol,
                ProjectCheckId::RepositoryLfs,
            ] {
                if !snapshot.observations.iter().any(|observation| {
                    observation.id == required
                        && observation.source_set.as_deref() == Some(source_set.name.as_str())
                }) {
                    return snapshot_error(format!(
                        "missing {} observation for source set {}",
                        required.as_str(),
                        source_set.name
                    ));
                }
            }
        }
    }
    for fact in &snapshot.facts {
        let fact = match fact {
            ProjectHealthFact::Additional { like, .. } => like.as_ref(),
            fact => fact,
        };
        if let ProjectHealthFact::GitInspectionTimeout { check, .. }
        | ProjectHealthFact::GitInspectionIncomplete { check, .. }
        | ProjectHealthFact::GitInspectionIncompleteCounted { check, .. }
        | ProjectHealthFact::GitPathIdentityCollision { check, .. } = fact
        {
            if check.scope() != DiagnosticScope::Repository {
                return snapshot_error(format!(
                    "git.inspection_timeout cannot target non-repository check {}",
                    check.as_str()
                ));
            }
        }
        let seed = diagnostic_seed(fact);
        let Some(observation) = snapshot
            .observations
            .iter()
            .find(|observation| CheckKey::from_observation(observation) == seed.check)
        else {
            return snapshot_error(format!(
                "fact {} has no matching {} observation",
                seed.code,
                seed.check.id.as_str()
            ));
        };
        let outcome_matches_fact = if incomplete_fact_reason(fact).is_some() {
            matches!(observation.outcome, ProjectCheckOutcome::NotRun { .. })
        } else {
            matches!(observation.outcome, ProjectCheckOutcome::Completed)
        };
        if !outcome_matches_fact {
            return snapshot_error(format!(
                "fact {} has an incompatible outcome for check {}",
                seed.code,
                seed.check.id.as_str()
            ));
        }
        if seed.remediation_kind == RemediationKind::RuntimeSidecar
            && snapshot.repository_root.is_none()
        {
            return snapshot_error(
                "git.runtime_sidecar_tracked requires a proven repository root".into(),
            );
        }
    }
    Ok(())
}

fn snapshot_error<T>(reason: String) -> Result<T, String> {
    Err(format!("project_health_snapshot_invalid: {reason}"))
}

fn diagnostic_seed(fact: &ProjectHealthFact) -> DiagnosticSeed {
    use ProjectHealthFact::*;
    match fact {
        Additional {
            like,
            count,
            evidence,
        } => DiagnosticSeed {
            paths: Vec::new(),
            count: *count,
            evidence: evidence.clone(),
            ..diagnostic_seed(like)
        },
        SourceInspectionIncomplete { reason } => seed(
            "source_set.inspection_incomplete",
            DiagnosticSeverity::Error,
            ProjectCheckId::SourceDiscovery,
            None,
            Vec::new(),
            1,
            "Source-set configuration could not be inspected completely",
            vec![reason.clone()],
            RemediationKind::InspectSourceConfig,
        ),
        NoSourceSets => seed(
            "source_set.none_found",
            DiagnosticSeverity::Error,
            ProjectCheckId::SourceDiscovery,
            None,
            Vec::new(),
            1,
            "No source sets were discovered",
            Vec::new(),
            RemediationKind::ConfigureSourceSet,
        ),
        SourceRootIsWorkspace {
            source_set,
            path,
            evidence,
        } => seed(
            "source_set.root_is_workspace",
            DiagnosticSeverity::Error,
            ProjectCheckId::SourceLayout,
            Some(source_set.clone()),
            vec![path.clone()],
            1,
            "Source root resolves to the workspace root",
            evidence.clone(),
            RemediationKind::SeparateSourceRoot,
        ),
        SourcePathMissing { source_set, path } => seed(
            "source_set.path_missing",
            DiagnosticSeverity::Error,
            ProjectCheckId::SourceLayout,
            Some(source_set.clone()),
            vec![path.clone()],
            1,
            "Declared source root does not exist",
            Vec::new(),
            RemediationKind::CorrectSourcePath,
        ),
        SourcePathUnsafe {
            source_set,
            path,
            reason,
        } => seed(
            "source_set.path_unsafe",
            DiagnosticSeverity::Error,
            ProjectCheckId::SourceLayout,
            Some(source_set.clone()),
            vec![path.clone()],
            1,
            "Declared source root is not safely contained in the workspace",
            vec![reason.clone()],
            RemediationKind::CorrectSourcePath,
        ),
        SourceNameAmbiguous { name, count } => seed(
            "source_set.name_ambiguous",
            DiagnosticSeverity::Error,
            ProjectCheckId::SourceDiscovery,
            None,
            Vec::new(),
            *count,
            "Source-set name is not unique",
            vec![format!("name: {name}")],
            RemediationKind::UniqueSourceSetNames,
        ),
        SourceFormatInvalid {
            source_set,
            evidence,
        } => seed(
            "source_set.format_invalid",
            DiagnosticSeverity::Error,
            ProjectCheckId::SourceFormat,
            Some(source_set.clone()),
            Vec::new(),
            1,
            "Source format evidence is contradictory",
            evidence.clone(),
            RemediationKind::ResolveSourceFormat,
        ),
        SourceFormatUnknown {
            source_set,
            evidence,
        } => seed(
            "source_set.format_unknown",
            DiagnosticSeverity::Error,
            ProjectCheckId::SourceFormat,
            Some(source_set.clone()),
            Vec::new(),
            1,
            "Source format could not be proven",
            evidence.clone(),
            RemediationKind::ResolveSourceFormat,
        ),
        CacheInsideSourceSet {
            source_set,
            source_root,
            cache_root,
        } => seed(
            "cache.inside_source_set",
            DiagnosticSeverity::Error,
            ProjectCheckId::SourceLayout,
            Some(source_set.clone()),
            vec![cache_root.clone()],
            1,
            "Cache root is inside the source root",
            vec![format!("source root: {source_root}")],
            RemediationKind::MoveCacheOutsideSource,
        ),
        GeneratedBuildPresent { source_set, path } => seed(
            "source_set.generated_build_present",
            DiagnosticSeverity::Error,
            ProjectCheckId::SourceGeneratedPaths,
            Some(source_set.clone()),
            vec![path.clone()],
            1,
            "Generated .build content is present inside the source root",
            Vec::new(),
            RemediationKind::RemoveGeneratedBuild,
        ),
        GitRepositoryAbsent => seed(
            "git.repository_absent",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryDiscovery,
            None,
            Vec::new(),
            1,
            "Workspace is not inside a Git work tree",
            Vec::new(),
            RemediationKind::InitializeRepository,
        ),
        GitExecutableUnavailable { reason } => seed(
            "git.executable_unavailable",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryDiscovery,
            None,
            Vec::new(),
            1,
            "Git executable is unavailable",
            vec![reason.clone()],
            RemediationKind::InstallGit,
        ),
        GitInspectionTimeout { check, source_set } => seed(
            "git.inspection_timeout",
            incomplete_severity(*check),
            *check,
            source_set.clone(),
            Vec::new(),
            1,
            "Git inspection exceeded its deadline",
            vec![format!("check: {}", check.as_str())],
            RemediationKind::RetryInspection,
        ),
        GitInspectionIncomplete {
            check,
            source_set,
            reason,
        } => seed(
            "git.inspection_incomplete",
            incomplete_severity(*check),
            *check,
            source_set.clone(),
            Vec::new(),
            1,
            "Git inspection did not produce a complete trustworthy result",
            vec![reason.clone()],
            incomplete_git_remediation_kind(reason),
        ),
        GitInspectionIncompleteCounted {
            check,
            source_set,
            reason,
            count,
        } => seed(
            "git.inspection_incomplete",
            incomplete_severity(*check),
            *check,
            source_set.clone(),
            Vec::new(),
            *count,
            "Git inspection did not produce a complete trustworthy result",
            vec![reason.clone()],
            incomplete_git_remediation_kind(reason),
        ),
        GitPathIdentityCollision {
            check,
            source_set,
            reason,
            first_path,
            first_role,
            second_path,
            second_role,
        } => seed(
            "git.path_identity_collision",
            incomplete_severity(*check),
            *check,
            source_set.clone(),
            vec![first_path.clone(), second_path.clone()],
            1,
            "Distinct Git paths resolve to the same host filesystem identity",
            vec![
                reason.clone(),
                format!("{first_role}: {first_path}; {second_role}: {second_path}"),
            ],
            RemediationKind::ResolveGitPathIdentityConflict,
        ),
        IgnoreRuleMissing { source_set, path } => seed(
            "git.ignore_rule_missing",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryIgnore,
            source_set.clone(),
            vec![path.clone()],
            1,
            "Required generated path is not covered by a tracked .gitignore",
            Vec::new(),
            RemediationKind::TrackIgnorePolicy,
        ),
        IgnoreRuleLocalOnly {
            source_set,
            path,
            origin,
        } => seed(
            "git.ignore_rule_local_only",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryIgnore,
            source_set.clone(),
            vec![path.clone()],
            1,
            "Required generated path is ignored only by a local rule",
            vec![format!("origin: {origin}")],
            RemediationKind::TrackIgnorePolicy,
        ),
        GeneratedPathTracked { source_set, path } => seed(
            "git.generated_path_tracked",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryGeneratedPaths,
            source_set.clone(),
            vec![path.clone()],
            1,
            "Generated path is tracked in the Git index",
            Vec::new(),
            RemediationKind::ReviewTrackedGeneratedPath,
        ),
        RuntimeSidecarTracked { source_set, path } => seed(
            "git.runtime_sidecar_tracked",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryConfigDumpInfo,
            Some(source_set.clone()),
            vec![path.clone()],
            1,
            "Platform-generated ConfigDumpInfo.xml is tracked",
            vec!["staged root element: ConfigDumpInfo".into()],
            RemediationKind::RuntimeSidecar,
        ),
        ConfigDumpInfoUnclassified {
            source_set,
            path,
            reason,
        } => seed(
            "git.config_dump_info_unclassified",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryConfigDumpInfo,
            source_set.clone(),
            vec![path.clone()],
            1,
            "Tracked ConfigDumpInfo.xml could not be classified safely",
            vec![reason.clone()],
            RemediationKind::ManualReview,
        ),
        AttributesLocalOnly {
            source_set,
            path,
            evidence,
        } => seed(
            "git.attributes_local_only",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryAttributes,
            Some(source_set.clone()),
            vec![path.clone()],
            1,
            "Required attributes are supplied only by local Git policy",
            evidence.clone(),
            RemediationKind::TrackPortableAttributes,
        ),
        TextPolicyMissing { source_set, path } => seed(
            "git.text_policy_missing",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryAttributes,
            Some(source_set.clone()),
            vec![path.clone()],
            1,
            "Text resource has no portable text attributes",
            Vec::new(),
            RemediationKind::TrackTextAttributes,
        ),
        BinaryPolicyMissing { source_set, path } => seed(
            "git.binary_policy_missing",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryAttributes,
            Some(source_set.clone()),
            vec![path.clone()],
            1,
            "Binary resource has no portable -text attribute",
            Vec::new(),
            RemediationKind::TrackBinaryAttributes,
        ),
        TextResourceMarkedBinary { source_set, path } => seed(
            "git.text_resource_marked_binary",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryAttributes,
            Some(source_set.clone()),
            vec![path.clone()],
            1,
            "Text resource is marked as binary",
            Vec::new(),
            RemediationKind::CorrectTextRole,
        ),
        IndexEolNotLf {
            source_set,
            path,
            observed,
        } => seed(
            "git.index_eol_not_lf",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryIndexEol,
            Some(source_set.clone()),
            vec![path.clone()],
            1,
            if observed == "-text" {
                "Git classified the staged blob of a text resource as binary"
            } else {
                "Text blob in the Git index is not normalized to LF"
            },
            vec![format!("observed: {observed}")],
            if observed == "-text" {
                RemediationKind::InspectStagedTextBytes
            } else {
                RemediationKind::NormalizeIndexEol
            },
        ),
        MixedEol { source_set, path } => seed(
            "git.mixed_eol",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryWorkingEol,
            Some(source_set.clone()),
            vec![path.clone()],
            1,
            "Working text file contains mixed line endings",
            Vec::new(),
            RemediationKind::NormalizeWorkingEol,
        ),
        WorkingEolUnsupported {
            source_set,
            path,
            observed,
        } => seed(
            "git.working_eol_unsupported",
            DiagnosticSeverity::Error,
            ProjectCheckId::RepositoryWorkingEol,
            Some(source_set.clone()),
            vec![path.clone()],
            1,
            "Working text file uses unsupported line endings",
            vec![format!("observed: {observed}")],
            RemediationKind::RepairBareCrEol,
        ),
        LfsConsider {
            source_set,
            count,
            total_bytes,
            largest_path,
            largest_bytes,
            single_threshold_bytes,
            aggregate_threshold_bytes,
            paths,
        } => seed(
            "git.lfs_consider",
            DiagnosticSeverity::Info,
            ProjectCheckId::RepositoryLfs,
            Some(source_set.clone()),
            paths.clone(),
            *count,
            "Large binary resources may benefit from Git LFS",
            vec![
                format!("total bytes: {total_bytes}"),
                format!("largest: {largest_path} ({largest_bytes} bytes)"),
                format!("single-file threshold: {single_threshold_bytes}"),
                format!("aggregate threshold: {aggregate_threshold_bytes}"),
            ],
            RemediationKind::Advisory,
        ),
    }
}

fn incomplete_git_remediation_kind(reason: &str) -> RemediationKind {
    if reason.contains("partial clone") && reason.contains("Git 2.46") {
        RemediationKind::UpgradeGitForPartialClone
    } else {
        RemediationKind::RetryInspection
    }
}

const fn incomplete_severity(check: ProjectCheckId) -> DiagnosticSeverity {
    if matches!(check, ProjectCheckId::RepositoryLfs) {
        DiagnosticSeverity::Info
    } else {
        DiagnosticSeverity::Error
    }
}

#[allow(clippy::too_many_arguments)]
fn seed(
    code: &'static str,
    severity: DiagnosticSeverity,
    id: ProjectCheckId,
    source_set: Option<String>,
    paths: Vec<String>,
    count: usize,
    message: &str,
    evidence: Vec<String>,
    remediation_kind: RemediationKind,
) -> DiagnosticSeed {
    DiagnosticSeed {
        code,
        severity,
        check: CheckKey {
            id,
            scope: id.scope(),
            source_set,
        },
        paths,
        count,
        message: message.into(),
        evidence,
        remediation_kind,
    }
}

fn remediation_for(
    kind: RemediationKind,
    count: usize,
    paths: &[String],
    repository_root: Option<&str>,
) -> Remediation {
    match kind {
        RemediationKind::RuntimeSidecar => {
            let commands = if count <= MAX_PROJECT_DIAGNOSTIC_PATHS && count == paths.len() {
                let mut argv = vec![
                    "--literal-pathspecs".into(),
                    "rm".into(),
                    "--cached".into(),
                    "--".into(),
                ];
                argv.extend(paths.iter().cloned());
                vec![RemediationCommand {
                    program: "git".into(),
                    argv,
                    cwd: repository_root
                        .expect("runtime sidecar snapshot validation proves repository root")
                        .into(),
                }]
            } else {
                Vec::new()
            };
            Remediation {
                summary: "Stop tracking the proven runtime sidecar and add a portable ignore rule"
                    .into(),
                steps: vec![
                    format!("Review all {count} proven runtime sidecar path(s)"),
                    "Remove only the proven paths from the index and add tracked ignore rules"
                        .into(),
                    "Run unica.view with an empty object again".into(),
                ],
                commands,
            }
        }
        RemediationKind::ManualReview => Remediation {
            summary: "Review the staged path manually before changing the Git index".into(),
            steps: vec![
                "Inspect the exact staged content and repository policy".into(),
                "Run unica.view with an empty object again after an approved correction".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::Advisory => Remediation {
            summary: "Consider Git LFS for the exact proven binary resources".into(),
            steps: vec![
                "Review the listed exact binary paths and repository hosting policy".into(),
                "Do not add a broad *.bin LFS rule because XDTO Package.bin is text".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::InspectSourceConfig => Remediation {
            summary: "Repair the exact source-discovery input named in the evidence".into(),
            steps: vec![
                "Inspect the exact reported input path and reason in the diagnostic evidence; it may be v8project.yaml or a source-format marker".into(),
                "Correct the read, regular-file, link/reparse, size, UTF-8, YAML, or source-set-count problem without changing unrelated source data".into(),
                "Run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::ConfigureSourceSet => Remediation {
            summary: "Declare at least one source set explicitly".into(),
            steps: vec![
                "Add a source-set entry to v8project.yaml with a unique name, correct 1C type, and a dedicated path".into(),
                "Keep the path as a strict child subdirectory of the workspace rather than .".into(),
                "Run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::SeparateSourceRoot => Remediation {
            summary: "Separate the 1C source root from the workspace root".into(),
            steps: vec![
                "Create a dedicated source subdirectory that is a strict child of the workspace, for example src".into(),
                "Move or re-export the 1C source files into that subdirectory without moving workspace service files".into(),
                "Set the source-set path in v8project.yaml to the new subdirectory instead of .".into(),
                "Run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::CorrectSourcePath => Remediation {
            summary: "Correct the declared source-set path".into(),
            steps: vec![
                "Set the source-set path in v8project.yaml to an existing regular directory contained directly inside the workspace".into(),
                "Do not route the source root through symbolic links, reparse points, .., or an external directory".into(),
                "Run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::UniqueSourceSetNames => Remediation {
            summary: "Give every source set a unique stable name".into(),
            steps: vec![
                "Rename duplicate source-set entries in v8project.yaml without changing their type or path unintentionally".into(),
                "Update callers that select a source set by name".into(),
                "Run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::ResolveSourceFormat => Remediation {
            summary: "Make the source-set format evidence unambiguous".into(),
            steps: vec![
                "Remove contradictory Platform XML and EDT markers from the same source root, or point the source set at the correct export directory".into(),
                "Set the intended project format in v8project.yaml when file markers alone cannot prove it".into(),
                "Run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::MoveCacheOutsideSource => Remediation {
            summary: "Move the Unica cache outside the source-set root".into(),
            steps: vec![
                "Choose a cache location under workspace service storage such as workspace/.build, not inside the 1C export directory".into(),
                "Update the workspace/cache configuration without moving source files into the cache".into(),
                "Run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::RemoveGeneratedBuild => Remediation {
            summary: "Remove generated .build content from the source root".into(),
            steps: vec![
                "Verify that the listed .build directory contains generated artifacts rather than source files".into(),
                "Move the producer output outside the source root, then delete the stale generated directory".into(),
                "Add a tracked .gitignore rule if the producer can recreate it, and run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::InitializeRepository => Remediation {
            summary: "Place the workspace in the intended Git repository".into(),
            steps: vec![
                "Confirm the correct repository boundary for this workspace".into(),
                "Initialize or clone that repository, then add tracked .gitignore and .gitattributes policy files".into(),
                "Run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::InstallGit => Remediation {
            summary: "Make a standard Git executable available to Unica".into(),
            steps: vec![
                "Install Git or correct the process PATH used to launch Unica".into(),
                "Verify git --version from the same execution environment".into(),
                "Run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::RetryInspection => Remediation {
            summary: "Restore a complete trustworthy Git inspection".into(),
            steps: vec![
                "Resolve the reported timeout, truncated output, malformed protocol, or repository access error".into(),
                "Do not infer a pass from the partial result".into(),
                "Run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::UpgradeGitForPartialClone => Remediation {
            summary: "Restore local-only staged inspection for this partial clone".into(),
            steps: vec![
                "Confirm that this repository is intentionally configured as a partial/promisor clone".into(),
                "Use Git 2.46 or newer from the same environment that launches Unica, or inspect a complete local non-promisor clone according to the repository owner's policy".into(),
                "Run unica.view with an empty object again; do not infer a pass from the blocked inspection".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::ResolveGitPathIdentityConflict => Remediation {
            summary: "Make staged Git paths unambiguous on this filesystem".into(),
            steps: vec![
                "Review the reported collision and choose one canonical spelling for each logical directory component".into(),
                "Rename or remove the conflicting tracked entries so distinct Git paths no longer resolve to the same host path identity".into(),
                "Stage the corrected paths and portable policy files, then run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::TrackIgnorePolicy => Remediation {
            summary: "Add the required generated path to portable repository ignore policy".into(),
            steps: vec![
                "Add a narrow matching rule to a repository .gitignore; do not rely on global excludes or .git/info/exclude".into(),
                "Stage the policy file with git add -- .gitignore (or the exact nested .gitignore path)".into(),
                "If the generated path is already tracked, review it and remove only the generated path from the index".into(),
                "Run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::ReviewTrackedGeneratedPath => Remediation {
            summary: "Review and stop tracking only the proven generated path".into(),
            steps: vec![
                "Confirm that every listed path is generated and contains no source data".into(),
                "Add a narrow tracked .gitignore rule and remove only the approved generated paths from the index".into(),
                "Review the staged deletion before committing, then run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::TrackPortableAttributes => Remediation {
            summary: "Move the required attributes into tracked repository policy".into(),
            steps: vec![
                "Copy the required narrow rules from local, global, or .git/info/attributes policy into a tracked .gitattributes file".into(),
                "Track text eol=lf or text eol=crlf when normalization is intended. Use -text when line endings must stay as written and for binary resources".into(),
                "Stage .gitattributes, review the effective attributes, and run unica.check with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::TrackTextAttributes => Remediation {
            summary: "Declare portable text attributes for the proven text resources".into(),
            steps: vec![
                "Add a narrow tracked .gitattributes rule. Use -text for platform text whose line endings must stay as written, or text eol=lf or text eol=crlf when normalization is intended".into(),
                "Keep XDTOPackages/**/Ext/Package.bin classified as text even when other *.bin files are binary".into(),
                "Stage .gitattributes and review the staged diff before changing source bytes".into(),
                "Run unica.check with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::TrackBinaryAttributes => Remediation {
            summary: "Declare portable binary attributes for the proven binary resources".into(),
            steps: vec![
                "Add a tracked .gitattributes rule with -text for the exact binary role or narrow path".into(),
                "Do not use a broad *.bin rule without a later text override for XDTO Package.bin".into(),
                "Stage .gitattributes and review the affected paths".into(),
                "Run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::CorrectTextRole => Remediation {
            summary: "Remove the binary classification from the proven text resource".into(),
            steps: vec![
                "Find the tracked .gitattributes rule that applies binary or disables both diff and merge on the listed text path".into(),
                "Narrow the binary rule or restore text diff or merge. Leave -text when line endings must stay as written".into(),
                "Stage .gitattributes and review the staged diff before changing source bytes".into(),
                "Run unica.check with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::InspectStagedTextBytes => Remediation {
            summary: "Inspect the staged text resource for unsupported bytes".into(),
            steps: vec![
                "Check the staged blob for lone carriage returns, an unexpected encoding, or other non-text bytes".into(),
                "Repair the proven issue while preserving valid LF and CRLF bytes, then stage and review the affected path".into(),
                "Run unica.check with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::NormalizeIndexEol => Remediation {
            summary: "Renormalize the affected text blobs to LF in the Git index".into(),
            steps: vec![
                "First ensure a tracked .gitattributes rule classifies the listed paths as text and normalizes their index blobs; either a valid eol=lf or eol=crlf worktree policy may remain".into(),
                "Run git add --renormalize -- <affected paths> and review the staged diff before committing".into(),
                "Run unica.view with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::NormalizeWorkingEol => Remediation {
            summary: "Match working-tree line endings to the intended Git policy".into(),
            steps: vec![
                "If the platform wrote mixed line endings that must be preserved, stage a narrow -text rule before changing the file. Otherwise make the file match the intended LF or CRLF policy".into(),
                "Use text eol=lf or text eol=crlf when normalization is intended".into(),
                "Stage and review the affected file, then run unica.check with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
        RemediationKind::RepairBareCrEol => Remediation {
            summary: "Repair unsupported lone carriage returns".into(),
            steps: vec![
                "Check each lone carriage return against the source format. Preserve the existing valid LF and CRLF bytes when correcting it".into(),
                "Stage and review the affected file, then run unica.check with an empty object again".into(),
            ],
            commands: Vec::new(),
        },
    }
}

const fn severity_rank(severity: DiagnosticSeverity) -> u8 {
    match severity {
        DiagnosticSeverity::Error => 0,
        DiagnosticSeverity::Warning => 1,
        DiagnosticSeverity::Info => 2,
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use unica_source_contract::{ProjectSourceSet, SourceFormat, SourceSetKind};

    /// rule: INV.SOURCE.GENERATED-BUILD-READINESS
    /// rule: INV.SOURCE.PORTABLE-GIT
    #[test]
    fn project_health_serializes_independent_source_and_repository_readiness() {
        let report = evaluate_project_health(snapshot_with(
            vec![ProjectHealthFact::GitRepositoryAbsent],
            vec![],
        ))
        .unwrap();
        let value = serde_json::to_value(report).unwrap();

        assert_eq!(value["ready"], true);
        assert_eq!(value["repositoryReady"], false);
        assert_eq!(value["diagnostics"][0]["code"], "git.repository_absent");
        assert_eq!(value["diagnostics"][0]["count"], 1);
        assert!(value["diagnostics"][0]["remediation"]["commands"].is_array());

        let clean = evaluate_project_health(snapshot_with(vec![], vec![])).unwrap();
        assert!(clean.ready);
        assert!(clean.repository_ready);

        let report = evaluate_project_health(snapshot_with(
            vec![ProjectHealthFact::GeneratedBuildPresent {
                source_set: "main".into(),
                path: "src/.build".into(),
            }],
            vec![],
        ))
        .unwrap();
        let value = serde_json::to_value(report).unwrap();
        assert_eq!(value["ready"], false);
        assert_eq!(value["repositoryReady"], true);
        assert_eq!(value["diagnostics"].as_array().unwrap().len(), 1);
        assert_eq!(
            value["diagnostics"][0]["code"],
            "source_set.generated_build_present"
        );
        assert_eq!(
            value["diagnostics"][0]["paths"],
            serde_json::json!(["src/.build"])
        );
        assert_eq!(
            value["diagnostics"][0]["remediation"]["commands"],
            serde_json::json!([])
        );
    }

    #[test]
    fn not_run_closes_only_its_scope_and_not_applicable_closes_neither() {
        let report = evaluate_project_health(snapshot_with(
            Vec::new(),
            vec![
                observation(
                    ProjectCheckId::SourceGeneratedPaths,
                    Some("main"),
                    ProjectCheckOutcome::NotApplicable {
                        reason: "the profile has no generated paths".into(),
                    },
                ),
                observation(
                    ProjectCheckId::RepositoryIgnore,
                    None,
                    ProjectCheckOutcome::NotRun {
                        reason: "Git is absent".into(),
                    },
                ),
            ],
        ))
        .unwrap();

        assert!(report.ready);
        assert!(!report.repository_ready);
    }

    /// rule: INV.SOURCE.PORTABLE-GIT
    #[test]
    fn incomplete_repository_fact_serializes_its_check_as_not_run() {
        let report = evaluate_project_health(snapshot_with(
            vec![ProjectHealthFact::GitInspectionIncomplete {
                check: ProjectCheckId::RepositoryIndex,
                source_set: None,
                reason: "Git index output was truncated".into(),
            }],
            vec![observation(
                ProjectCheckId::RepositoryIndex,
                None,
                ProjectCheckOutcome::NotRun {
                    reason: "Git index output was truncated".into(),
                },
            )],
        ))
        .unwrap();

        let check = report
            .checks
            .iter()
            .find(|check| check.id == "repository.index" && check.source_set.is_none())
            .unwrap();
        assert_eq!(check.status, ProjectCheckStatus::NotRun);
        assert_eq!(
            check.reason.as_deref(),
            Some("Git index output was truncated")
        );
        assert!(!report.repository_ready);
        assert!(
            !report.inspection_complete,
            "an explicit incomplete fact must survive evaluation"
        );
        assert_eq!(report.diagnostics[0].code, "git.inspection_incomplete");
    }

    #[test]
    fn partial_clone_blocker_explains_the_actual_safe_corrections() {
        let snapshot = snapshot_with(
            vec![ProjectHealthFact::GitInspectionIncomplete {
                check: ProjectCheckId::RepositoryAttributes,
                source_set: None,
                reason: "Git 2.45 in a partial clone cannot guarantee local-only staged blob reads; Git 2.46 or newer is required".into(),
            }],
            vec![observation(
                ProjectCheckId::RepositoryAttributes,
                None,
                ProjectCheckOutcome::NotRun {
                    reason: "partial clone is unsafe with this Git version".into(),
                },
            )],
        );

        let report = evaluate_project_health(snapshot).unwrap();
        let diagnostic = report
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "git.inspection_incomplete")
            .unwrap();

        assert!(diagnostic
            .remediation
            .steps
            .iter()
            .any(|step| step.contains("Git 2.46")));
        assert!(diagnostic
            .remediation
            .steps
            .iter()
            .any(|step| step.contains("non-promisor clone")));
        assert!(diagnostic.remediation.commands.is_empty());
    }

    #[test]
    fn host_path_identity_collision_explains_the_canonical_path_correction() {
        let reason = "staged Git ignore paths collide through host path identity";
        let snapshot = snapshot_with(
            vec![ProjectHealthFact::GitPathIdentityCollision {
                check: ProjectCheckId::RepositoryIgnore,
                source_set: None,
                reason: reason.into(),
                first_path: "A/.gitignore".into(),
                first_role: "staged ignore policy".into(),
                second_path: "a/src/ConfigDumpInfo.xml".into(),
                second_role: "required ignore candidate".into(),
            }],
            vec![observation(
                ProjectCheckId::RepositoryIgnore,
                None,
                ProjectCheckOutcome::NotRun {
                    reason: reason.into(),
                },
            )],
        );

        let report = evaluate_project_health(snapshot).unwrap();
        let diagnostic = report
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "git.path_identity_collision")
            .unwrap();

        assert_eq!(
            diagnostic.paths,
            vec!["A/.gitignore", "a/src/ConfigDumpInfo.xml"]
        );
        assert!(diagnostic.evidence.iter().any(|evidence| {
            evidence.contains("staged ignore policy")
                && evidence.contains("required ignore candidate")
        }));
        assert!(diagnostic
            .remediation
            .steps
            .iter()
            .any(|step| step.contains("canonical spelling")));
        assert!(diagnostic
            .remediation
            .steps
            .iter()
            .any(|step| step.contains("distinct Git paths")));
        assert!(diagnostic.remediation.commands.is_empty());
    }

    #[test]
    fn lfs_inspection_incomplete_is_advisory_and_does_not_close_readiness() {
        let report = evaluate_project_health(snapshot_with(
            vec![ProjectHealthFact::GitInspectionIncomplete {
                check: ProjectCheckId::RepositoryLfs,
                source_set: None,
                reason: "binary size could not be inspected".into(),
            }],
            vec![observation(
                ProjectCheckId::RepositoryLfs,
                None,
                ProjectCheckOutcome::NotRun {
                    reason: "binary size could not be inspected".into(),
                },
            )],
        ))
        .unwrap();

        let check = report
            .checks
            .iter()
            .find(|check| check.id == "repository.lfs" && check.source_set.is_none())
            .unwrap();
        assert_eq!(check.status, ProjectCheckStatus::NotRun);
        assert!(report.repository_ready);
        assert_eq!(report.diagnostics[0].severity, DiagnosticSeverity::Info);
    }

    #[test]
    fn incomplete_source_discovery_closes_source_readiness_with_a_typed_cause() {
        let report = evaluate_project_health(snapshot_with(
            vec![ProjectHealthFact::SourceInspectionIncomplete {
                reason: "v8project.yaml is malformed".into(),
            }],
            vec![observation(
                ProjectCheckId::SourceDiscovery,
                None,
                ProjectCheckOutcome::NotRun {
                    reason: "v8project.yaml is malformed".into(),
                },
            )],
        ))
        .unwrap();

        assert!(!report.ready);
        assert!(report.repository_ready);
        assert_eq!(
            report.diagnostics[0].code,
            "source_set.inspection_incomplete"
        );
        assert_eq!(report.diagnostics[0].scope, DiagnosticScope::Workspace);
    }

    /// rule: INV.SOURCE.PORTABLE-LFS-ADVISORY
    #[test]
    pub fn lfs_advice_is_informational_and_does_not_close_readiness() {
        let report = evaluate_project_health(snapshot_with(
            vec![ProjectHealthFact::LfsConsider {
                source_set: "main".into(),
                count: 2,
                total_bytes: 30 * 1024 * 1024,
                largest_path: "src/Templates/large.bin".into(),
                largest_bytes: 20 * 1024 * 1024,
                single_threshold_bytes: 10 * 1024 * 1024,
                aggregate_threshold_bytes: 100 * 1024 * 1024,
                paths: vec![
                    "src/Templates/large.bin".into(),
                    "src/Templates/other.bin".into(),
                ],
            }],
            Vec::new(),
        ))
        .unwrap();

        assert!(report.ready);
        assert!(report.repository_ready);
        assert_eq!(report.diagnostics[0].severity, DiagnosticSeverity::Info);
        assert_eq!(report.diagnostics[0].count, 2);
    }

    /// rule: INV.SOURCE.SIDECAR-REMOVAL-ADVICE
    #[test]
    fn runtime_sidecar_remediation_keeps_unusual_path_in_one_argv_item() {
        let mut snapshot = snapshot_with(
            vec![ProjectHealthFact::RuntimeSidecarTracked {
                source_set: "main".into(),
                path: "src/line\nbreak/ConfigDumpInfo.xml".into(),
            }],
            Vec::new(),
        );
        snapshot.repository_root = Some("/repo".into());

        let report = evaluate_project_health(snapshot).unwrap();
        let command = &report.diagnostics[0].remediation.commands[0];

        assert_eq!(command.program, "git");
        assert_eq!(command.cwd, "/repo");
        assert_eq!(
            command.argv,
            [
                "--literal-pathspecs",
                "rm",
                "--cached",
                "--",
                "src/line\nbreak/ConfigDumpInfo.xml"
            ]
        );

        let serialized = serde_json::to_value(&report).unwrap();
        let serialized_command = &serialized["diagnostics"][0]["remediation"]["commands"][0];
        assert_eq!(
            serialized_command["argv"][4],
            "src/line\nbreak/ConfigDumpInfo.xml"
        );
        assert!(serialized_command.get("args").is_none());
    }

    #[test]
    fn source_root_remediation_tells_ai_how_to_separate_the_export() {
        let report = evaluate_project_health(snapshot_with(
            vec![ProjectHealthFact::SourceRootIsWorkspace {
                source_set: "main".into(),
                path: ".".into(),
                evidence: vec!["normalized identity: /repo".into()],
            }],
            Vec::new(),
        ))
        .unwrap();
        let remediation = &report.diagnostics[0].remediation;

        assert!(remediation.summary.contains("source root"));
        assert!(remediation
            .steps
            .iter()
            .any(|step| step.contains("v8project.yaml") && step.contains("path")));
        assert!(remediation
            .steps
            .iter()
            .any(|step| step.contains("strict child") || step.contains("subdirectory")));
    }

    #[test]
    fn ignore_and_attribute_remediations_name_the_tracked_policy_files() {
        let report = evaluate_project_health(snapshot_with(
            vec![
                ProjectHealthFact::IgnoreRuleMissing {
                    source_set: Some("main".into()),
                    path: "src/.build/.unica-health-probe".into(),
                },
                ProjectHealthFact::TextPolicyMissing {
                    source_set: "main".into(),
                    path: "src/A.xml".into(),
                },
                ProjectHealthFact::BinaryPolicyMissing {
                    source_set: "main".into(),
                    path: "src/Picture.bin".into(),
                },
            ],
            Vec::new(),
        ))
        .unwrap();

        let ignore = report
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "git.ignore_rule_missing")
            .unwrap();
        assert!(ignore
            .remediation
            .steps
            .iter()
            .any(|step| step.contains(".gitignore") && step.contains("git add")));

        let text = report
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "git.text_policy_missing")
            .unwrap();
        assert!(text
            .remediation
            .steps
            .iter()
            .any(|step| step.contains(".gitattributes") && step.contains("text eol=lf")));

        let binary = report
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "git.binary_policy_missing")
            .unwrap();
        assert!(binary
            .remediation
            .steps
            .iter()
            .any(|step| step.contains(".gitattributes") && step.contains("-text")));
    }

    #[test]
    fn eol_remediations_explain_index_and_worktree_corrections() {
        let report = evaluate_project_health(snapshot_with(
            vec![
                ProjectHealthFact::IndexEolNotLf {
                    source_set: "main".into(),
                    path: "src/A.xml".into(),
                    observed: "crlf".into(),
                },
                ProjectHealthFact::MixedEol {
                    source_set: "main".into(),
                    path: "src/B.xml".into(),
                },
                ProjectHealthFact::WorkingEolUnsupported {
                    source_set: "main".into(),
                    path: "src/C.xml".into(),
                    observed: "cr".into(),
                },
            ],
            Vec::new(),
        ))
        .unwrap();

        let index = report
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "git.index_eol_not_lf")
            .unwrap();
        assert!(index
            .remediation
            .steps
            .iter()
            .any(|step| step.contains("git add --renormalize")));
        assert!(
            !index
                .remediation
                .steps
                .iter()
                .any(|step| { step.contains("assigns text eol=lf") }),
            "{:?}",
            index.remediation.steps
        );
        let working = report
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "git.mixed_eol")
            .unwrap();
        assert!(working
            .remediation
            .steps
            .iter()
            .any(|step| step.contains("LF or CRLF")));
        assert!(working
            .remediation
            .steps
            .iter()
            .any(|step| step.contains("-text")));
        assert!(
            working
                .remediation
                .steps
                .iter()
                .any(|step| { step.contains("eol=lf") && step.contains("eol=crlf") }),
            "{:?}",
            working.remediation.steps
        );
        let bare_cr = report
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "git.working_eol_unsupported")
            .unwrap();
        assert!(bare_cr.remediation.steps.iter().any(|step| {
            step.contains("lone carriage return")
                && step.contains("Preserve the existing valid LF and CRLF bytes")
        }));
    }

    #[test]
    fn local_attributes_remediation_preserves_normalizing_and_byte_preserving_policies() {
        let report = evaluate_project_health(snapshot_with(
            vec![ProjectHealthFact::AttributesLocalOnly {
                source_set: "main".into(),
                path: "src/A.xml".into(),
                evidence: vec!["text=set, eol=crlf".into()],
            }],
            Vec::new(),
        ))
        .unwrap();

        let diagnostic = report
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "git.attributes_local_only")
            .unwrap();
        assert!(diagnostic.remediation.steps.iter().any(|step| {
            step.contains("eol=lf") && step.contains("eol=crlf") && step.contains("-text")
        }));
    }

    #[test]
    fn incomplete_source_remediation_points_to_reported_input_not_only_v8project() {
        let report = evaluate_project_health(snapshot_with(
            vec![ProjectHealthFact::SourceInspectionIncomplete {
                reason: "project source-map input must not be a symbolic link: /repo/src/.project"
                    .into(),
            }],
            vec![ProjectCheckObservation {
                id: ProjectCheckId::SourceDiscovery,
                scope: ProjectCheckId::SourceDiscovery.scope(),
                source_set: None,
                outcome: ProjectCheckOutcome::NotRun {
                    reason: "linked marker".into(),
                },
            }],
        ))
        .unwrap();

        let remediation = &report.diagnostics[0].remediation;
        assert!(
            remediation
                .steps
                .iter()
                .any(|step| { step.contains("evidence") || step.contains("reported input") }),
            "{:?}",
            remediation.steps
        );
        assert!(!remediation
            .steps
            .iter()
            .all(|step| step.contains("v8project.yaml")));
    }

    /// rule: INV.SOURCE.SIDECAR-REMOVAL-ADVICE
    #[test]
    fn runtime_sidecar_aggregation_never_publishes_a_partial_command() {
        let facts = (0..21)
            .map(|index| ProjectHealthFact::RuntimeSidecarTracked {
                source_set: "main".into(),
                path: format!("src/runtime-{index:02}/ConfigDumpInfo.xml"),
            })
            .collect();
        let mut snapshot = snapshot_with(facts, Vec::new());
        snapshot.repository_root = Some("/repo".into());

        let report = evaluate_project_health(snapshot).unwrap();
        let diagnostic = &report.diagnostics[0];

        assert_eq!(diagnostic.count, 21);
        assert_eq!(diagnostic.paths.len(), MAX_PROJECT_DIAGNOSTIC_PATHS);
        assert!(diagnostic.remediation.commands.is_empty());
    }

    #[test]
    fn aggregated_facts_publish_the_same_report_as_every_fact() {
        // The largest path carries the only `mixed` evidence: a sample of the
        // smallest paths alone would lose it.
        let mut facts = (0..45)
            .map(|index| ProjectHealthFact::IndexEolNotLf {
                source_set: "main".into(),
                path: format!("src/Module{index:02}.bsl"),
                observed: if index == 44 { "mixed" } else { "crlf" }.into(),
            })
            .collect::<Vec<_>>();
        facts.extend((0..3).map(|index| ProjectHealthFact::IgnoreRuleMissing {
            source_set: Some("main".into()),
            path: format!("src/.build/probe-{index}"),
        }));
        let mut aggregated = ProjectHealthFacts::default();
        aggregated.extend(facts.iter().rev().cloned()).unwrap();
        let aggregated = aggregated.into_facts();
        assert!(aggregated.len() < facts.len());

        let every = evaluate_project_health(snapshot_with(facts, Vec::new())).unwrap();
        let bounded = evaluate_project_health(snapshot_with(aggregated, Vec::new())).unwrap();
        assert_eq!(bounded.diagnostics, every.diagnostics);
        let eol = every
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "git.index_eol_not_lf")
            .unwrap();
        assert_eq!(eol.count, 45);
        assert_eq!(eol.evidence, ["observed: crlf", "observed: mixed"]);
    }

    #[test]
    fn aggregate_of_only_additional_facts_keeps_its_count() {
        let like = ProjectHealthFact::IgnoreRuleMissing {
            source_set: None,
            path: "probe".into(),
        };
        let mut facts = ProjectHealthFacts::default();
        facts
            .push(ProjectHealthFact::Additional {
                like: Box::new(like.clone()),
                count: 7,
                evidence: Vec::new(),
            })
            .unwrap();
        assert_eq!(
            facts.into_facts(),
            [ProjectHealthFact::Additional {
                like: Box::new(like),
                count: 7,
                evidence: Vec::new(),
            }]
        );
    }

    #[test]
    fn aggregated_fact_count_overflow_is_an_error() {
        let like = ProjectHealthFact::IgnoreRuleMissing {
            source_set: None,
            path: "probe".into(),
        };
        let mut facts = ProjectHealthFacts::default();
        facts.push(like.clone()).unwrap();
        facts
            .push(ProjectHealthFact::Additional {
                like: Box::new(like.clone()),
                count: usize::MAX,
                evidence: Vec::new(),
            })
            .unwrap();
        assert!(facts.push(like).is_err());
    }

    /// rule: INV.SOURCE.SIDECAR-REMOVAL-ADVICE
    #[test]
    fn ambiguous_config_dump_info_never_has_a_removal_command() {
        let report = evaluate_project_health(snapshot_with(
            vec![ProjectHealthFact::ConfigDumpInfoUnclassified {
                source_set: Some("main".into()),
                path: "src/ConfigDumpInfo.xml".into(),
                reason: "staged blob is malformed".into(),
            }],
            Vec::new(),
        ))
        .unwrap();

        assert_eq!(
            report.diagnostics[0].code,
            "git.config_dump_info_unclassified"
        );
        assert!(report.diagnostics[0].remediation.commands.is_empty());
    }

    #[test]
    fn ordinary_fact_without_a_completed_check_is_a_fatal_snapshot_error() {
        let snapshot = snapshot_with(
            vec![ProjectHealthFact::IgnoreRuleMissing {
                source_set: None,
                path: ".build/probe".into(),
            }],
            vec![observation(
                ProjectCheckId::RepositoryIgnore,
                None,
                ProjectCheckOutcome::NotRun {
                    reason: "ignore inspection did not run".into(),
                },
            )],
        );

        let error = evaluate_project_health(snapshot).unwrap_err();

        assert!(
            error.starts_with("project_health_snapshot_invalid:"),
            "{error}"
        );
        assert!(error.contains("repository.ignore"), "{error}");
    }

    #[test]
    fn incomplete_fact_requires_a_not_run_observation() {
        let snapshot = snapshot_with(
            vec![ProjectHealthFact::GitInspectionIncomplete {
                check: ProjectCheckId::RepositoryIndex,
                source_set: None,
                reason: "Git index output was truncated".into(),
            }],
            Vec::new(),
        );

        let error = evaluate_project_health(snapshot).unwrap_err();

        assert!(error.contains("incompatible outcome"), "{error}");
        assert!(error.contains("repository.index"), "{error}");
    }

    #[test]
    fn complete_source_targets_require_every_source_check() {
        let mut snapshot = snapshot_with(Vec::new(), Vec::new());
        snapshot.observations.retain(|observation| {
            !(observation.id == ProjectCheckId::SourceFormat
                && observation.source_set.as_deref() == Some("main"))
        });

        let error = evaluate_project_health(snapshot).unwrap_err();

        assert!(
            error.starts_with("project_health_snapshot_invalid:"),
            "{error}"
        );
        assert!(error.contains("source.format"), "{error}");
        assert!(error.contains("main"), "{error}");
    }

    #[test]
    fn complete_source_targets_require_every_per_set_repository_check() {
        let mut snapshot = snapshot_with(Vec::new(), Vec::new());
        snapshot.observations.retain(|observation| {
            !(observation.id == ProjectCheckId::RepositoryAttributes
                && observation.source_set.as_deref() == Some("main"))
        });

        let error = evaluate_project_health(snapshot).unwrap_err();

        assert!(error.contains("repository.attributes"), "{error}");
        assert!(error.contains("main"), "{error}");
    }

    #[test]
    fn git_inspection_fact_rejects_a_source_scoped_check_id() {
        let snapshot = snapshot_with(
            vec![ProjectHealthFact::GitInspectionTimeout {
                check: ProjectCheckId::SourceLayout,
                source_set: Some("main".into()),
            }],
            Vec::new(),
        );

        let error = evaluate_project_health(snapshot).unwrap_err();

        assert!(
            error.starts_with("project_health_snapshot_invalid:"),
            "{error}"
        );
        assert!(error.contains("git.inspection_timeout"), "{error}");
        assert!(error.contains("source.layout"), "{error}");
    }

    #[test]
    fn diagnostics_are_sorted_and_aggregated_without_losing_count() {
        let report = evaluate_project_health(snapshot_with(
            vec![
                ProjectHealthFact::IgnoreRuleMissing {
                    source_set: Some("main".into()),
                    path: "src/.build/probe-b".into(),
                },
                ProjectHealthFact::SourceRootIsWorkspace {
                    source_set: "main".into(),
                    path: ".".into(),
                    evidence: vec!["normalized identity: /workspace".into()],
                },
                ProjectHealthFact::IgnoreRuleMissing {
                    source_set: Some("main".into()),
                    path: "src/.build/probe-a".into(),
                },
            ],
            Vec::new(),
        ))
        .unwrap();

        assert_eq!(report.diagnostics.len(), 2);
        assert_eq!(report.diagnostics[0].scope, DiagnosticScope::Repository);
        assert_eq!(report.diagnostics[0].code, "git.ignore_rule_missing");
        assert_eq!(report.diagnostics[0].count, 2);
        assert_eq!(
            report.diagnostics[0].paths,
            ["src/.build/probe-a", "src/.build/probe-b"]
        );
        assert_eq!(report.diagnostics[1].scope, DiagnosticScope::SourceSet);
    }

    #[test]
    fn repository_aggregate_check_fails_when_any_source_set_check_fails() {
        let report = evaluate_project_health(snapshot_with(
            vec![ProjectHealthFact::IgnoreRuleMissing {
                source_set: Some("main".into()),
                path: "src/.build/probe".into(),
            }],
            Vec::new(),
        ))
        .unwrap();

        let aggregate = report
            .checks
            .iter()
            .find(|check| {
                check.id == ProjectCheckId::RepositoryIgnore.as_str() && check.source_set.is_none()
            })
            .unwrap();
        assert_eq!(aggregate.status, ProjectCheckStatus::Failed);
        assert!(aggregate.reason.is_some());
    }

    fn snapshot_with(
        facts: Vec<ProjectHealthFact>,
        replacements: Vec<ProjectCheckObservation>,
    ) -> ProjectHealthSnapshot {
        let repository_absent = facts
            .iter()
            .any(|fact| matches!(fact, ProjectHealthFact::GitRepositoryAbsent));
        let mut observations = ProjectCheckId::ALL
            .into_iter()
            .map(|id| {
                let source_set = (id.scope() == DiagnosticScope::SourceSet).then_some("main");
                let outcome = if repository_absent
                    && id.scope() == DiagnosticScope::Repository
                    && id != ProjectCheckId::RepositoryDiscovery
                {
                    ProjectCheckOutcome::NotRun {
                        reason: "Git is absent".into(),
                    }
                } else {
                    ProjectCheckOutcome::Completed
                };
                observation(id, source_set, outcome)
            })
            .collect::<Vec<_>>();
        observations.extend(
            [
                ProjectCheckId::RepositoryIgnore,
                ProjectCheckId::RepositoryGeneratedPaths,
                ProjectCheckId::RepositoryConfigDumpInfo,
                ProjectCheckId::RepositoryAttributes,
                ProjectCheckId::RepositoryIndexEol,
                ProjectCheckId::RepositoryWorkingEol,
                ProjectCheckId::RepositoryLfs,
            ]
            .into_iter()
            .map(|id| observation(id, Some("main"), ProjectCheckOutcome::Completed)),
        );
        for replacement in replacements {
            observations.retain(|existing| {
                (existing.id, existing.source_set.as_deref())
                    != (replacement.id, replacement.source_set.as_deref())
            });
            observations.push(replacement);
        }
        ProjectHealthSnapshot {
            workspace_root: "/workspace".into(),
            cache_root: "/workspace/.build/unica".into(),
            repository_root: (!repository_absent).then(|| "/workspace".into()),
            source_sets: Some(vec![ProjectSourceSet {
                name: "main".into(),
                kind: SourceSetKind::Configuration,
                path: "src".into(),
                source_format: SourceFormat::PlatformXml,
                source_state: unica_source_contract::SourceSetState::Supported,
                format_evidence: vec!["Configuration.xml".into()],
                format_probe_error: None,
            }]),
            source_targets_complete: true,
            observations,
            facts,
        }
    }

    fn observation(
        id: ProjectCheckId,
        source_set: Option<&str>,
        outcome: ProjectCheckOutcome,
    ) -> ProjectCheckObservation {
        ProjectCheckObservation {
            id,
            scope: id.scope(),
            source_set: source_set.map(str::to_owned),
            outcome,
        }
    }
}
