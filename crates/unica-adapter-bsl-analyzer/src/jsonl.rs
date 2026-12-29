use crate::baseline::{
    baseline_verdict, BaselineFacts, BaselineIssue, BaselineState, BaselineVerdict,
};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use unica_diagnostics::model::DiagnosticError;
use unica_diagnostics::model::DiagnosticObservation;
use unica_diagnostics::model::DiagnosticObservationFocus;
use unica_diagnostics::model::DiagnosticObservationLocation;
use unica_diagnostics::model::DiagnosticProviderOutcome;
use unica_diagnostics::model::DiagnosticProviderStatus;
use unica_diagnostics::model::DiagnosticRange;
use unica_diagnostics::model::DiagnosticSeverity;
use unica_diagnostics::model::DiagnosticTag;
use unica_diagnostics::model::BSL_ANALYZER_PROVIDER;
use unica_diagnostics::stream_error::StreamErrorKind;
use unica_diagnostics::stream_error::MISSING_START_MESSAGE;
use unica_redaction::redactor;
use unica_workspace::paths::normalize_path_identity;

// resource-limit: bsl-analyzer.jsonl-line-bytes
// class: format
// unit: bytes
// scope: line
// value: 8388608
// resource: Длина одной строки JSONL-потока диагностик анализатора BSL.
// status: unproven
// origin: #425
// problem: неизвестно
// on-reach: строка отклоняется с ошибкой потока LineTooLong, результат анализа не выдаётся как полный
// decision: закреплено правилом
// decision-source: arch/rules/analysis/analyzer-jsonl-stream.md
pub const MAX_DIAGNOSTICS_JSONL_LINE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzerDiagnosticsFileTotals {
    pub discovered: Option<usize>,
    pub processed: Option<usize>,
    pub failed: Option<usize>,
}

/// Typed result of the analyzer JSONL protocol. This type is private to the
/// provider boundary: physical resource handles remain in observations until
/// the common diagnostics mapper proves their logical addresses.
#[derive(Debug, Clone, PartialEq)]
pub struct AnalyzerDiagnosticsBatch {
    pub outcome: DiagnosticProviderOutcome,
    pub files: AnalyzerDiagnosticsFileTotals,
    pub diagnostics_reported: Option<usize>,
    pub elapsed_seconds: Option<f64>,
}

#[derive(Debug)]
pub struct DiagnosticsJsonlParser {
    source_root: PathBuf,
    expected_module: Option<String>,
    expected_files: Option<BTreeSet<String>>,
    first_error: Option<(usize, StreamErrorKind)>,
    started: bool,
    done: bool,
    version: Option<String>,
    discovered: Option<usize>,
    files_seen: BTreeSet<String>,
    diagnostics_seen: usize,
    failures_seen: usize,
    incomplete_seen: usize,
    observations: Vec<DiagnosticObservation>,
    elapsed_seconds: Option<f64>,
    reported: Option<usize>,
    done_files: Option<usize>,
    done_failures: Option<usize>,
    baseline: BaselineVerdict,
}

impl DiagnosticsJsonlParser {
    pub fn new(source_root: &Path) -> Result<Self, String> {
        Ok(Self {
            source_root: normalize_absolute_root(source_root)?,
            expected_module: None,
            expected_files: None,
            first_error: None,
            started: false,
            done: false,
            version: None,
            discovered: None,
            files_seen: BTreeSet::new(),
            diagnostics_seen: 0,
            failures_seen: 0,
            incomplete_seen: 0,
            observations: Vec::new(),
            elapsed_seconds: None,
            reported: None,
            done_files: None,
            done_failures: None,
            baseline: BaselineVerdict::disabled(),
        })
    }

    pub fn for_module(source_root: &Path, module: &Path) -> Result<Self, String> {
        let mut parser = Self::new(source_root)?;
        let module = module
            .to_str()
            .ok_or_else(|| "diagnostics module path must be UTF-8".to_string())?;
        parser.expected_module = Some(
            normalize_reported_path(&parser.source_root, module)
                .map_err(|_| "diagnostics module is outside the source root".to_string())?,
        );
        Ok(parser)
    }

    pub(crate) fn for_files(source_root: &Path, files: &[PathBuf]) -> Result<Self, String> {
        let mut parser = Self::new(source_root)?;
        let mut expected = BTreeSet::new();
        for path in files {
            let path = path
                .to_str()
                .ok_or_else(|| "diagnostics scope path must be UTF-8".to_string())?;
            let relative = normalize_reported_path(&parser.source_root, path)
                .map_err(|_| "a diagnostics scope path is outside the source root".to_string())?;
            expected.insert(relative);
        }
        parser.expected_files = Some(expected);
        Ok(parser)
    }

    pub fn push_line(&mut self, line_number: usize, bytes: &[u8]) {
        if self.first_error.is_some() {
            return;
        }
        if bytes.len() > MAX_DIAGNOSTICS_JSONL_LINE_BYTES {
            self.reject_line(line_number, StreamErrorKind::LineTooLong);
            return;
        }
        let line = match std::str::from_utf8(bytes) {
            Ok(line) => line.trim_end_matches(['\r', '\n']),
            Err(_) => {
                self.reject_line(line_number, StreamErrorKind::InvalidUtf8);
                return;
            }
        };
        if line.trim().is_empty() {
            self.reject_line(line_number, StreamErrorKind::EmptyLine);
            return;
        }
        let event = match serde_json::from_str::<JsonlEvent>(line) {
            Ok(event) => event,
            Err(_) => {
                self.reject_line(line_number, StreamErrorKind::InvalidEvent);
                return;
            }
        };
        if let Err(error) = self.accept_event(event) {
            self.reject_line(line_number, error);
        }
    }

    pub fn reject_line(&mut self, line_number: usize, reason: StreamErrorKind) {
        if self
            .first_error
            .is_none_or(|(first_line, _)| line_number < first_line)
        {
            self.first_error = Some((line_number, reason));
        }
    }

    /// 0.4.8 exits nonzero after reporting a valid partial result. Only a
    /// checked terminal event can distinguish this case from a broken stream.
    pub(crate) fn reported_incomplete_files(&self) -> bool {
        self.first_error.is_none() && self.done && self.incomplete_seen > 0
    }

    pub fn finish(mut self) -> AnalyzerDiagnosticsBatch {
        if let Some((line, reason)) = self.first_error.take() {
            return self.failure(
                DiagnosticProviderStatus::Failed,
                "diagnostics_invalid",
                false,
                reason.message(line),
            );
        }
        if !self.started {
            return self.failure(
                DiagnosticProviderStatus::Failed,
                "diagnostics_invalid",
                false,
                MISSING_START_MESSAGE.to_string(),
            );
        }
        if !self.done {
            if self.files_seen.is_empty() {
                return self.failure(
                    DiagnosticProviderStatus::Unavailable,
                    "diagnostics_pending",
                    true,
                    "bsl-analyzer emitted start but did not report files or a terminal event"
                        .to_string(),
                );
            }
            return self.failure(
                DiagnosticProviderStatus::Failed,
                "diagnostics_incomplete",
                false,
                "bsl-analyzer stream ended after file events without a terminal event".to_string(),
            );
        }

        let failed = self.done_failures.expect("validated done event");
        let discovered = self.discovered.expect("validated start event");
        if self
            .expected_module
            .as_ref()
            .is_some_and(|module| self.files_seen.len() != 1 || !self.files_seen.contains(module))
        {
            return self.failure(
                DiagnosticProviderStatus::Failed,
                "diagnostics_incomplete",
                false,
                "bsl-analyzer did not report exactly the requested module".to_string(),
            );
        }
        if self
            .expected_files
            .as_ref()
            .is_some_and(|expected| expected != &self.files_seen)
        {
            return self.failure(
                DiagnosticProviderStatus::Failed,
                "diagnostics_incomplete",
                false,
                "bsl-analyzer did not report exactly the requested files".to_string(),
            );
        }
        // A configured baseline is named with the result, so a list it emptied
        // is reported as filtered, never as a payload-free "no findings".
        let status = if self.observations.is_empty() && self.baseline.suppression.is_none() {
            DiagnosticProviderStatus::Empty
        } else {
            DiagnosticProviderStatus::Completed
        };
        AnalyzerDiagnosticsBatch {
            outcome: DiagnosticProviderOutcome {
                status,
                // A baseline is the user's filter: it costs completeness only
                // when it is broken or did not classify the findings.
                complete: failed == 0 && self.incomplete_seen == 0 && self.baseline.intact,
                version: self.version,
                observations: self.observations,
                rules: Vec::new(),
                readiness: None,
                error: None,
                suppressions: self.baseline.suppression.into_iter().collect(),
            },
            files: AnalyzerDiagnosticsFileTotals {
                discovered: Some(discovered),
                processed: Some(discovered - failed),
                failed: Some(failed),
            },
            diagnostics_reported: self.reported,
            elapsed_seconds: self.elapsed_seconds,
        }
    }

    fn accept_event(&mut self, event: JsonlEvent) -> Result<(), StreamErrorKind> {
        if self.done {
            return Err(StreamErrorKind::AfterDone);
        }
        match event {
            JsonlEvent::Start(event) => {
                if self.started {
                    return Err(StreamErrorKind::DuplicateStart);
                }
                if event.version.trim().is_empty() {
                    return Err(StreamErrorKind::EmptyVersion);
                }
                if event.line_base.unwrap_or(0) != 0 || event.column_base.unwrap_or(0) != 0 {
                    return Err(StreamErrorKind::CoordinateBase);
                }
                self.started = true;
                self.discovered = Some(event.total_files);
                self.version = Some(event.version);
            }
            JsonlEvent::File(event) => {
                if !self.started {
                    return Err(StreamErrorKind::FileBeforeStart);
                }
                let path = normalize_reported_path(&self.source_root, &event.path)?;
                if self
                    .expected_files
                    .as_ref()
                    .is_some_and(|expected| !expected.contains(&path))
                {
                    return Err(StreamErrorKind::OutsidePath);
                }
                if !self.files_seen.insert(path.clone()) {
                    return Err(StreamErrorKind::DuplicateFile);
                }
                match event.completeness {
                    Some(FileCompleteness::Incomplete {
                        reason: IncompleteReason::NotifyProjection,
                    }) => {
                        self.incomplete_seen += 1;
                        if event.error.is_none() {
                            self.observations
                                .push(DiagnosticObservation::ResourceFailure {
                                    provider: BSL_ANALYZER_PROVIDER,
                                    location: DiagnosticObservationLocation::Resource {
                                        handle: path.clone(),
                                    },
                                    error: DiagnosticError {
                                        code: "diagnostics_incomplete".to_owned(),
                                        message:
                                            "bsl-analyzer did not finish the notification analysis"
                                                .to_owned(),
                                        retryable: false,
                                    },
                                });
                        }
                    }
                    None if event.error.is_none() && self.version.as_deref() == Some("0.4.8") => {
                        return Err(StreamErrorKind::InvalidEvent);
                    }
                    _ => {}
                }
                if let Some(error) = event.error {
                    if error.trim().is_empty() {
                        return Err(StreamErrorKind::EmptyFileError);
                    }
                    // 0.4.8 can collect metrics before failing to map a file.
                    let measured =
                        self.version.as_deref() == Some("0.4.8") && event.completeness.is_some();
                    if !event.diagnostics.is_empty() || (event.metrics.is_some() && !measured) {
                        return Err(StreamErrorKind::ConflictingFileError);
                    }
                    self.failures_seen += 1;
                    self.observations
                        .push(DiagnosticObservation::ResourceFailure {
                            provider: BSL_ANALYZER_PROVIDER,
                            location: DiagnosticObservationLocation::Resource { handle: path },
                            error: DiagnosticError {
                                code: "source_analysis_failed".to_string(),
                                message: redactor(&error),
                                retryable: false,
                            },
                        });
                    return Ok(());
                }
                for diagnostic in event.diagnostics {
                    self.diagnostics_seen += 1;
                    let (severity, tags) = diagnostic.validate()?;
                    self.observations.push(DiagnosticObservation::Diagnostic {
                        provider: BSL_ANALYZER_PROVIDER,
                        location: DiagnosticObservationLocation::Resource {
                            handle: path.clone(),
                        },
                        focus: DiagnosticObservationFocus::SourceRange(DiagnosticRange {
                            start_line: diagnostic.start_line,
                            start_column: diagnostic.start_column,
                            end_line: diagnostic.end_line,
                            end_column: diagnostic.end_column,
                        }),
                        code: diagnostic.code,
                        severity,
                        message: diagnostic.message,
                        tags,
                    });
                }
            }
            JsonlEvent::Done(event) => {
                if !self.started {
                    return Err(StreamErrorKind::DoneBeforeStart);
                }
                if !event.elapsed_secs.is_finite() || event.elapsed_secs < 0.0 {
                    return Err(StreamErrorKind::InvalidElapsed);
                }
                if event.incomplete_files != self.incomplete_seen {
                    return Err(StreamErrorKind::InvalidEvent);
                }
                self.done = true;
                self.elapsed_seconds = Some(event.elapsed_secs);
                self.reported = Some(event.total_diagnostics);
                self.done_files = Some(event.total_files);
                self.done_failures = Some(event.failed_files);
                self.baseline = event
                    .baseline
                    .as_deref()
                    .map_or_else(BaselineVerdict::disabled, DoneBaseline::verdict);
                self.validate_totals()?;
            }
        }
        Ok(())
    }

    fn validate_totals(&self) -> Result<(), StreamErrorKind> {
        let discovered = self.discovered.expect("start required before done");
        let done_files = self.done_files.expect("done total_files recorded");
        let reported = self.reported.expect("done total_diagnostics recorded");
        let failed = self.done_failures.expect("done failed_files recorded");
        if done_files != discovered || self.files_seen.len() != discovered {
            return Err(StreamErrorKind::FileTotals);
        }
        if reported != self.diagnostics_seen {
            return Err(StreamErrorKind::DiagnosticTotals);
        }
        if failed != self.failures_seen || failed > discovered {
            return Err(StreamErrorKind::FailedFileTotals);
        }
        Ok(())
    }

    fn failure(
        self,
        status: DiagnosticProviderStatus,
        code: &'static str,
        retryable: bool,
        message: String,
    ) -> AnalyzerDiagnosticsBatch {
        AnalyzerDiagnosticsBatch {
            outcome: DiagnosticProviderOutcome {
                status,
                complete: false,
                version: self.version,
                observations: Vec::new(),
                rules: Vec::new(),
                readiness: None,
                error: Some(DiagnosticError {
                    code: code.to_string(),
                    message,
                    retryable,
                }),
                suppressions: Vec::new(),
            },
            files: AnalyzerDiagnosticsFileTotals {
                discovered: self.discovered,
                processed: None,
                failed: None,
            },
            diagnostics_reported: None,
            elapsed_seconds: None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum JsonlEvent {
    #[serde(rename = "start")]
    Start(StartEvent),
    #[serde(rename = "file")]
    File(FileEvent),
    #[serde(rename = "done")]
    Done(DoneEvent),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartEvent {
    total_files: usize,
    version: String,
    /// bsl-analyzer 0.4.5 states the coordinate base of every finding; the
    /// adapter reads 0-based lines and columns only.
    line_base: Option<u32>,
    column_base: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileEvent {
    path: String,
    completeness: Option<FileCompleteness>,
    diagnostics: Vec<UpstreamDiagnostic>,
    #[allow(dead_code)]
    metrics: Option<FileMetrics>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum FileCompleteness {
    Complete {},
    Incomplete { reason: IncompleteReason },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum IncompleteReason {
    NotifyProjection,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileMetrics {
    #[allow(dead_code)]
    functions: usize,
    #[allow(dead_code)]
    complexity: u32,
    #[allow(dead_code)]
    cognitive_complexity: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DoneEvent {
    elapsed_secs: f64,
    total_files: usize,
    total_diagnostics: usize,
    failed_files: usize,
    #[serde(default)]
    incomplete_files: usize,
    /// bsl-analyzer 0.2.71+ always reports the `[diagnostics.baseline]` of
    /// the analysed project here (`disabled` when none is configured).
    baseline: Option<Box<DoneBaseline>>,
}

/// Upstream `DiagnosticsBaselineSummary`, field for field: an unknown field
/// is a protocol change and is rejected like any other.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DoneBaseline {
    state: BaselineState,
    // Upstream's own completeness is project-wide coverage, which a scoped
    // run never has; the verdict reads the fields below instead.
    #[allow(dead_code)]
    complete: bool,
    #[allow(dead_code)]
    selection: Option<serde_json::Value>,
    #[allow(dead_code)]
    partitions_enabled: Option<usize>,
    #[allow(dead_code)]
    partitions_unsuppressed: Option<usize>,
    #[allow(dead_code)]
    unsuppressed: Option<usize>,
    new: Option<usize>,
    known: Option<usize>,
    // Proven only for the files a run covered; never published as a count.
    #[allow(dead_code)]
    resolved: Option<usize>,
    #[allow(dead_code)]
    path: Option<String>,
    #[allow(dead_code)]
    schema_version: Option<u32>,
    #[allow(dead_code)]
    manifest_schema_version: Option<u32>,
    error_code: Option<String>,
    detail: Option<String>,
    #[allow(dead_code)]
    #[serde(default)]
    partitions: Vec<serde_json::Value>,
    #[serde(default)]
    errors: Vec<DoneBaselineError>,
}

/// Upstream `DiagnosticsBaselineErrorSummary`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DoneBaselineError {
    #[allow(dead_code)]
    partition_id: Option<String>,
    code: String,
    detail: String,
    #[allow(dead_code)]
    epoch: String,
}

impl DoneBaseline {
    fn verdict(&self) -> BaselineVerdict {
        baseline_verdict(BaselineFacts {
            state: self.state,
            known: self.known,
            new: self.new,
            error_code: self.error_code.as_deref(),
            detail: self.detail.as_deref(),
            first_error: self.errors.first().map(|error| BaselineIssue {
                code: &error.code,
                detail: &error.detail,
            }),
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpstreamDiagnostic {
    code: String,
    message: String,
    severity: String,
    start_line: usize,
    start_column: usize,
    end_line: usize,
    end_column: usize,
    #[serde(default)]
    tags: Vec<UpstreamTag>,
}

impl UpstreamDiagnostic {
    fn validate(&self) -> Result<(DiagnosticSeverity, Vec<DiagnosticTag>), StreamErrorKind> {
        if self.code.trim().is_empty() {
            return Err(StreamErrorKind::EmptyCode);
        }
        if self.message.trim().is_empty() {
            return Err(StreamErrorKind::EmptyMessage);
        }
        let severity = map_severity(&self.severity)?;
        if (self.end_line, self.end_column) < (self.start_line, self.start_column) {
            return Err(StreamErrorKind::InvalidRange);
        }
        let mut unique_tags = BTreeSet::new();
        let mut tags = Vec::with_capacity(self.tags.len());
        for tag in &self.tags {
            if !unique_tags.insert(*tag) {
                return Err(StreamErrorKind::DuplicateTags);
            }
            tags.push((*tag).into());
        }
        Ok((severity, tags))
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
enum UpstreamTag {
    Unnecessary,
    Deprecated,
}

impl UpstreamTag {
    const fn into(self) -> DiagnosticTag {
        match self {
            Self::Unnecessary => DiagnosticTag::Unnecessary,
            Self::Deprecated => DiagnosticTag::Deprecated,
        }
    }
}

fn map_severity(value: &str) -> Result<DiagnosticSeverity, StreamErrorKind> {
    match value {
        "Blocker" | "Critical" | "Major" | "Error" => Ok(DiagnosticSeverity::Error),
        "Warning" => Ok(DiagnosticSeverity::Warning),
        "Information" => Ok(DiagnosticSeverity::Info),
        "Hint" => Ok(DiagnosticSeverity::Hint),
        _ => Err(StreamErrorKind::UnknownSeverity),
    }
}

fn normalize_absolute_root(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!(
            "diagnostics source root must be absolute: {}",
            path.display()
        ));
    }
    normalize_path_identity(&normalize_lexical(path)?)
}

fn normalize_reported_path(source_root: &Path, raw: &str) -> Result<String, StreamErrorKind> {
    if raw.trim().is_empty() {
        return Err(StreamErrorKind::EmptyPath);
    }
    let path = Path::new(raw);
    let candidate = if path.is_absolute() {
        normalize_lexical(path).map_err(|_| StreamErrorKind::PathTraversal)?
    } else {
        normalize_lexical(&source_root.join(path)).map_err(|_| StreamErrorKind::PathTraversal)?
    };
    let identity =
        normalize_path_identity(&candidate).map_err(|_| StreamErrorKind::UnresolvedPath)?;
    let relative = identity
        .strip_prefix(source_root)
        .map_err(|_| StreamErrorKind::OutsidePath)?;
    if relative.as_os_str().is_empty() {
        return Err(StreamErrorKind::RootPath);
    }
    Ok(relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/"))
}

fn normalize_lexical(path: &Path) -> Result<PathBuf, String> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(format!(
                    "path contains parent traversal: {}",
                    path.display()
                ));
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                normalized.push(component.as_os_str());
            }
        }
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;
    use unica_diagnostics::model::DiagnosticObservation;
    use unica_diagnostics::model::DiagnosticObservationFocus;
    use unica_diagnostics::model::DiagnosticObservationLocation;
    use unica_diagnostics::model::DiagnosticProviderStatus;
    use unica_diagnostics::model::DiagnosticRange;
    use unica_diagnostics::model::DiagnosticSeverity;
    use unica_diagnostics::model::DiagnosticTag;
    use unica_diagnostics::model::BSL_ANALYZER_PROVIDER;
    use unica_workspace::test_support::{
        create_directory_link_fixture_for_test, FileLinkFixtureOutcome,
    };

    fn parser() -> DiagnosticsJsonlParser {
        let source_root = std::env::temp_dir().join("unica-diagnostics-jsonl-tests");
        DiagnosticsJsonlParser::new(&source_root).unwrap()
    }

    fn feed(parser: &mut DiagnosticsJsonlParser, lines: &[&str]) {
        for (index, line) in lines.iter().enumerate() {
            parser.push_line(index + 1, line.as_bytes());
        }
    }

    fn diagnostic(code: &str, severity: &str, line: usize) -> String {
        json!({
            "type": "file",
            "path": "CommonModules/Sales/Ext/Module.bsl",
            "diagnostics": [{
                "code": code,
                "message": "Line too long",
                "severity": severity,
                "start_line": line,
                "start_column": 0,
                "end_line": line,
                "end_column": 150,
                "tags": ["Unnecessary"]
            }]
        })
        .to_string()
    }

    /// rule: INV.ANALYSIS.ANALYZER-JSONL-COMPLETION
    #[test]
    fn completeness_and_failure_totals_are_independent() {
        let run = |state: serde_json::Value, count: usize| {
            let mut parser = parser();
            let mut file: serde_json::Value =
                serde_json::from_str(&diagnostic("LineLength", "Warning", 1)).unwrap();
            if !state.is_null() {
                file["completeness"] = state;
            }
            feed(&mut parser, &[
                r#"{"type":"start","total_files":1,"version":"0.4.8","line_base":0,"column_base":0}"#,
                &file.to_string(),
                &json!({"type":"done","elapsed_secs":0.1,"total_files":1,"total_diagnostics":1,"failed_files":0,"incomplete_files":count}).to_string(),
            ]);
            let partial = parser.reported_incomplete_files();
            (partial, parser.finish().outcome)
        };
        let complete = json!({"status":"complete"});
        let incomplete = json!({"status":"incomplete","reason":"notify_projection"});
        let (partial, ok) = run(complete.clone(), 0);
        assert!(!partial && ok.complete);
        let (partial, actual) = run(incomplete.clone(), 1);
        assert!(partial && !actual.complete);
        assert_eq!(actual.status, DiagnosticProviderStatus::Completed);
        assert_eq!(actual.observations.len(), 2);
        for (state, count) in [
            (complete, 1),
            (incomplete, 0),
            (json!(null), 0),
            (json!({"status":"complete","extra":1}), 0),
            (json!({"status":"incomplete","reason":"other"}), 1),
            (json!({"status":"incomplete"}), 1),
        ] {
            let (partial, result) = run(state, count);
            assert!(!partial);
            assert_eq!(result.status, DiagnosticProviderStatus::Failed);
        }
    }

    /// rule: INV.ANALYSIS.ANALYZER-JSONL-COMPLETION
    #[test]
    fn measured_file_failure_keeps_other_files_findings() {
        let mut parser = parser();
        let mut file: serde_json::Value =
            serde_json::from_str(&diagnostic("LineLength", "Warning", 1)).unwrap();
        file["completeness"] = json!({"status":"complete"});
        feed(
            &mut parser,
            &[
                r#"{"type":"start","total_files":2,"version":"0.4.8"}"#,
                &file.to_string(),
                r#"{"type":"file","path":"Other.bsl","diagnostics":[],"metrics":{"functions":1,"complexity":1,"cognitive_complexity":1},"error":"unavailable","completeness":{"status":"complete"}}"#,
                r#"{"type":"done","elapsed_secs":0.1,"total_files":2,"total_diagnostics":1,"failed_files":1}"#,
            ],
        );
        let batch = parser.finish();
        assert_eq!(batch.files.failed, Some(1));
        assert!(!batch.outcome.complete);
        assert_eq!(batch.outcome.observations.len(), 2);
    }

    #[test]
    fn scoped_stream_requires_exact_module_completion_even_without_findings() {
        let root = TempDir::new().unwrap();
        let module = root.path().join("CommonModules/Заказ, тест/Ext/Module.bsl");
        for (paths, complete, expected_error) in [
            (vec![module.clone()], true, None),
            (
                vec![PathBuf::from("CommonModules/Заказ, тест/Ext/Module.bsl")],
                true,
                None,
            ),
            (Vec::new(), true, Some("diagnostics_incomplete")),
            (
                vec![root.path().join("Other.bsl")],
                true,
                Some("diagnostics_incomplete"),
            ),
            (
                vec![module.clone(), root.path().join("Other.bsl")],
                true,
                Some("diagnostics_incomplete"),
            ),
            (vec![module.clone()], false, Some("diagnostics_incomplete")),
            (
                vec![root.path().join("../outside.bsl")],
                true,
                Some("diagnostics_invalid"),
            ),
        ] {
            let mut parser = DiagnosticsJsonlParser::for_module(root.path(), &module).unwrap();
            parser.push_line(
                1,
                json!({"type":"start", "total_files": paths.len(), "version":"test"})
                    .to_string()
                    .as_bytes(),
            );
            for (index, path) in paths.iter().enumerate() {
                parser.push_line(
                    index + 2,
                    json!({"type":"file", "path":path, "diagnostics":[]})
                        .to_string()
                        .as_bytes(),
                );
            }
            if complete {
                parser.push_line(paths.len() + 2, json!({"type":"done", "elapsed_secs":0.1, "total_files":paths.len(), "total_diagnostics":0, "failed_files":0}).to_string().as_bytes());
            }
            let batch = parser.finish();
            assert_eq!(
                batch.outcome.complete,
                expected_error.is_none(),
                "{paths:?}"
            );
            assert_eq!(
                batch
                    .outcome
                    .error
                    .as_ref()
                    .map(|error| error.code.as_str()),
                expected_error,
                "{paths:?}"
            );
            if expected_error.is_none() {
                assert_eq!(batch.outcome.status, DiagnosticProviderStatus::Empty);
                assert_eq!(batch.files.processed, Some(1));
            }
        }
    }

    #[test]
    fn scoped_failed_module_never_proves_clean_analysis() {
        let root = TempDir::new().unwrap();
        let module = root.path().join("Module.bsl");
        let mut parser = DiagnosticsJsonlParser::for_module(root.path(), &module).unwrap();
        feed(
            &mut parser,
            &[
                r#"{"type":"start","total_files":1,"version":"test"}"#,
                r#"{"type":"file","path":"Module.bsl","diagnostics":[],"error":"cannot analyze module"}"#,
                r#"{"type":"done","elapsed_secs":0.1,"total_files":1,"total_diagnostics":0,"failed_files":1}"#,
            ],
        );
        let batch = parser.finish();
        assert!(!batch.outcome.complete);
        assert_eq!(batch.files.failed, Some(1));
        assert!(matches!(
            batch.outcome.observations.as_slice(),
            [DiagnosticObservation::ResourceFailure { .. }]
        ));
    }

    /// rule: INV.ANALYSIS.ANALYZER-JSONL-COMPLETION
    #[test]
    fn complete_stream_projects_typed_data_without_upstream_shape() {
        let file = diagnostic("LineLength", "Warning", 10);
        let mut parser = parser();
        feed(
            &mut parser,
            &[
                r#"{"type":"start","total_files":1,"version":"0.2.62"}"#,
                &file,
                r#"{"type":"done","elapsed_secs":0.4,"total_files":1,"total_diagnostics":1,"failed_files":0}"#,
            ],
        );

        let batch = parser.finish();
        assert_eq!(batch.outcome.status, DiagnosticProviderStatus::Completed);
        assert!(batch.outcome.complete);
        assert_eq!(batch.outcome.version.as_deref(), Some("0.2.62"));
        assert_eq!(batch.files.discovered, Some(1));
        assert_eq!(batch.files.processed, Some(1));
        assert_eq!(batch.files.failed, Some(0));
        assert_eq!(batch.diagnostics_reported, Some(1));
        assert_eq!(batch.elapsed_seconds, Some(0.4));
        assert_eq!(
            batch.outcome.observations,
            vec![DiagnosticObservation::Diagnostic {
                provider: BSL_ANALYZER_PROVIDER,
                location: DiagnosticObservationLocation::Resource {
                    handle: "CommonModules/Sales/Ext/Module.bsl".to_string(),
                },
                focus: DiagnosticObservationFocus::SourceRange(DiagnosticRange {
                    start_line: 10,
                    start_column: 0,
                    end_line: 10,
                    end_column: 150,
                }),
                code: "LineLength".to_string(),
                severity: DiagnosticSeverity::Warning,
                message: "Line too long".to_string(),
                tags: vec![DiagnosticTag::Unnecessary],
            }]
        );
    }

    /// Each branch of the baseline verdict on a real `done` shape: a proven
    /// filter keeps the batch complete and names what it hid; only a broken
    /// or unclassified baseline costs completeness, and then names the cause.
    /// rule: INV.APP.DIAGNOSTIC-SUPPRESSION-EVIDENCE
    #[test]
    fn done_baseline_is_a_named_filter_and_only_a_broken_one_is_incomplete() {
        struct Case {
            baseline: &'static str,
            findings: usize,
            status: DiagnosticProviderStatus,
            complete: bool,
            known: Option<usize>,
            reason: Option<&'static str>,
        }
        let cases = [
            // No baseline configured: nothing to name, an empty list is Empty.
            Case {
                baseline: r#"{"state":"disabled","complete":true}"#,
                findings: 0,
                status: DiagnosticProviderStatus::Empty,
                complete: true,
                known: None,
                reason: None,
            },
            // A whole-project run: the filter hid three known findings.
            Case {
                baseline: r#"{"state":"full","selection":{"mode":"all"},"unsuppressed":0,"new":1,"known":3,"resolved":0,"path":"baseline.json","complete":true}"#,
                findings: 1,
                status: DiagnosticProviderStatus::Completed,
                complete: true,
                known: Some(3),
                reason: None,
            },
            // The filter hid every finding: filtered, not "clean", and not a
            // payload-free Empty that the coordinator would reject.
            Case {
                baseline: r#"{"state":"full","new":0,"known":2,"resolved":0,"path":"baseline.json","complete":true}"#,
                findings: 0,
                status: DiagnosticProviderStatus::Completed,
                complete: true,
                known: Some(2),
                reason: None,
            },
            // A scoped run (the `--diff-filter` of a module check) is always
            // `partial` upstream, yet `known`/`new` are exact for its files.
            Case {
                baseline: r#"{"state":"partial","new":0,"known":2,"resolved":0,"path":"baseline.json","complete":false}"#,
                findings: 0,
                status: DiagnosticProviderStatus::Completed,
                complete: true,
                known: Some(2),
                reason: None,
            },
            // `partial` without `known`: the classification was interrupted.
            Case {
                baseline: r#"{"state":"partial","path":"baseline.json","complete":false}"#,
                findings: 0,
                status: DiagnosticProviderStatus::Completed,
                complete: false,
                known: None,
                reason: Some("baseline_interrupted"),
            },
            // A broken baseline names the analyzer's own code.
            Case {
                baseline: r#"{"state":"error","path":"baseline.json","complete":false,"error_code":"invalid_path","detail":"baseline path escapes the project","errors":[{"code":"invalid_path","detail":"baseline path escapes the project","epoch":"e"}]}"#,
                findings: 0,
                status: DiagnosticProviderStatus::Completed,
                complete: false,
                known: None,
                reason: Some("invalid_path"),
            },
            // A partition error breaks a summary that is otherwise full.
            Case {
                baseline: r#"{"state":"full","known":1,"new":0,"complete":true,"errors":[{"partition_id":"extension:Ext","code":"missing_partition","detail":"no object","epoch":"e"}]}"#,
                findings: 1,
                status: DiagnosticProviderStatus::Completed,
                complete: false,
                known: Some(1),
                reason: Some("missing_partition"),
            },
        ];
        for case in cases {
            let baseline = case.baseline;
            let file = if case.findings == 0 {
                r#"{"type":"file","path":"Module.bsl","diagnostics":[]}"#.to_string()
            } else {
                diagnostic("LineLength", "Warning", 10)
            };
            let done = format!(
                r#"{{"type":"done","elapsed_secs":0.4,"total_files":1,"total_diagnostics":{},"failed_files":0,"baseline":{baseline}}}"#,
                case.findings
            );
            let mut parser = parser();
            feed(
                &mut parser,
                &[
                    r#"{"type":"start","total_files":1,"version":"0.2.86"}"#,
                    &file,
                    &done,
                ],
            );

            let batch = parser.finish();
            assert_eq!(batch.outcome.status, case.status, "{baseline}");
            assert!(batch.outcome.error.is_none(), "{baseline}");
            assert_eq!(batch.outcome.complete, case.complete, "{baseline}");
            assert_eq!(
                batch.outcome.observations.len(),
                case.findings,
                "{baseline}"
            );
            let suppression = batch.outcome.suppressions;
            if case.status == DiagnosticProviderStatus::Empty {
                assert!(suppression.is_empty(), "{baseline}");
                continue;
            }
            let suppression = suppression.into_iter().next().expect(baseline);
            assert_eq!(
                match &suppression {
                    unica_diagnostics::model::DiagnosticSuppression::Baseline { known, .. } =>
                        *known,
                    _ => panic!("expected baseline fact"),
                },
                case.known,
                "{baseline}"
            );
            assert_eq!(
                suppression.reason().map(|reason| reason.code.as_str()),
                case.reason,
                "{baseline}"
            );
        }
    }

    #[test]
    fn parser_keeps_all_observations_and_redacts_resource_failures() {
        let mut parser = parser();
        let keep = diagnostic("Keep", "Information", 3);
        let drop =
            diagnostic("Drop", "Blocker", 1).replace("CommonModules/Sales", "CommonModules/Drop");
        feed(
            &mut parser,
            &[
                r#"{"type":"start","total_files":3,"version":"0.2.62"}"#,
                &keep,
                r#"{"type":"file","path":"ZCatalogs/Broken/Ext/Module.bsl","diagnostics":[],"error":"Pwd=secret parse failed"}"#,
                &drop,
                r#"{"type":"done","elapsed_secs":1.0,"total_files":3,"total_diagnostics":2,"failed_files":1}"#,
            ],
        );

        let batch = parser.finish();
        assert_eq!(batch.outcome.status, DiagnosticProviderStatus::Completed);
        assert_eq!(batch.diagnostics_reported, Some(2));
        assert_eq!(batch.outcome.observations.len(), 3);
        assert!(batch
            .outcome
            .observations
            .iter()
            .any(|observation| matches!(
                observation,
                DiagnosticObservation::Diagnostic { code, severity: DiagnosticSeverity::Info, .. }
                    if code == "Keep"
            )));
        assert!(batch
            .outcome
            .observations
            .iter()
            .any(|observation| matches!(
                observation,
                DiagnosticObservation::Diagnostic { code, severity: DiagnosticSeverity::Error, .. }
                    if code == "Drop"
            )));
        let failure = batch
            .outcome
            .observations
            .iter()
            .find_map(|observation| match observation {
                DiagnosticObservation::ResourceFailure { error, .. } => Some(error),
                _ => None,
            })
            .expect("resource failure");
        assert_eq!(failure.code, "source_analysis_failed");
        assert!(!failure.message.contains("secret"));
    }

    /// rule: INV.ANALYSIS.ANALYZER-JSONL-COMPLETION
    #[test]
    fn only_start_is_pending_and_file_without_done_is_incomplete() {
        let mut pending = parser();
        feed(
            &mut pending,
            &[r#"{"type":"start","total_files":1,"version":"0.2.62"}"#],
        );
        let pending = pending.finish();
        assert_eq!(
            pending.outcome.status,
            DiagnosticProviderStatus::Unavailable
        );
        assert_eq!(
            pending.outcome.error.as_ref().unwrap().code,
            "diagnostics_pending"
        );
        assert!(pending.outcome.error.as_ref().unwrap().retryable);
        assert!(pending.outcome.observations.is_empty());

        let mut incomplete = parser();
        feed(
            &mut incomplete,
            &[
                r#"{"type":"start","total_files":1,"version":"0.2.62"}"#,
                r#"{"type":"file","path":"Module.bsl","diagnostics":[]}"#,
            ],
        );
        let incomplete = incomplete.finish();
        assert_eq!(
            incomplete.outcome.error.as_ref().unwrap().code,
            "diagnostics_incomplete"
        );
        assert_eq!(incomplete.outcome.status, DiagnosticProviderStatus::Failed);
        assert!(!incomplete.outcome.error.as_ref().unwrap().retryable);
        assert!(incomplete.outcome.observations.is_empty());
    }

    /// rule: INV.ANALYSIS.ANALYZER-JSONL-COMPLETION
    #[test]
    fn invalid_grammar_and_totals_fail_closed_without_partial_items() {
        let cases: Vec<Vec<&str>> = vec![
            vec![r#"{"type":"wat"}"#],
            vec![r#"{"type":"start","total_files":0,"version":"0.2.62","extra":true}"#],
            vec![r#"{"type":"start","total_files":0,"version":""}"#],
            vec![
                r#"{"type":"start","total_files":1,"version":"0.2.62"}"#,
                r#"{"type":"file","path":"../escape.bsl","diagnostics":[]}"#,
            ],
            vec![
                r#"{"type":"start","total_files":0,"version":"0.2.62"}"#,
                r#"{"type":"done","elapsed_secs":-1.0,"total_files":0,"total_diagnostics":0,"failed_files":0}"#,
            ],
            vec![
                r#"{"type":"start","total_files":0,"version":"0.2.62"}"#,
                r#"{"type":"done","elapsed_secs":0.0,"total_files":1,"total_diagnostics":0,"failed_files":0}"#,
            ],
            vec![
                r#"{"type":"start","total_files":0,"version":"0.2.86"}"#,
                r#"{"type":"done","elapsed_secs":0.0,"total_files":0,"total_diagnostics":0,"failed_files":0,"baseline":{"state":"suppressed","complete":true}}"#,
            ],
            vec![
                r#"{"type":"start","total_files":0,"version":"0.2.86"}"#,
                r#"{"type":"done","elapsed_secs":0.0,"total_files":0,"total_diagnostics":0,"failed_files":0,"baseline":{"state":"disabled","complete":true,"extra":1}}"#,
            ],
        ];
        for lines in cases {
            let mut parser = parser();
            feed(&mut parser, &lines);
            let result = parser.finish();
            assert_eq!(
                result.outcome.error.as_ref().unwrap().code,
                "diagnostics_invalid",
                "{lines:?}"
            );
            assert_eq!(result.outcome.status, DiagnosticProviderStatus::Failed);
            assert!(result.outcome.observations.is_empty());
        }
    }

    /// rule: INV.ANALYSIS.ANALYZER-JSONL-COMPLETION
    #[test]
    fn diagnostic_validation_rejects_unknown_severity_tags_and_range() {
        for diagnostic in [
            json!({"code":"X","message":"m","severity":"Notice","start_line":0,"start_column":0,"end_line":0,"end_column":0,"tags":[]}),
            json!({"code":"X","message":"m","severity":"Warning","start_line":2,"start_column":0,"end_line":1,"end_column":0,"tags":[]}),
            json!({"code":"X","message":"m","severity":"Warning","start_line":0,"start_column":0,"end_line":0,"end_column":0,"tags":["Unknown"]}),
            json!({"code":"X","message":"m","severity":"Warning","start_line":0,"start_column":0,"end_line":0,"end_column":0,"tags":["Deprecated","Deprecated"]}),
        ] {
            let file =
                json!({"type":"file","path":"Module.bsl","diagnostics":[diagnostic]}).to_string();
            let mut parser = parser();
            feed(
                &mut parser,
                &[
                    r#"{"type":"start","total_files":1,"version":"0.2.62"}"#,
                    &file,
                ],
            );
            assert_eq!(
                parser.finish().outcome.error.unwrap().code,
                "diagnostics_invalid"
            );
        }
    }

    /// rule: INV.ANALYSIS.ANALYZER-JSONL-COMPLETION
    #[test]
    fn duplicate_start_done_and_normalized_path_are_invalid() {
        for lines in [
            vec![
                r#"{"type":"start","total_files":0,"version":"0.2.62"}"#,
                r#"{"type":"start","total_files":0,"version":"0.2.62"}"#,
            ],
            vec![
                r#"{"type":"start","total_files":1,"version":"0.2.62"}"#,
                r#"{"type":"file","path":"Module.bsl","diagnostics":[]}"#,
                r#"{"type":"file","path":"./Module.bsl","diagnostics":[]}"#,
            ],
            vec![
                r#"{"type":"start","total_files":0,"version":"0.2.62"}"#,
                r#"{"type":"done","elapsed_secs":0.0,"total_files":0,"total_diagnostics":0,"failed_files":0}"#,
                r#"{"type":"done","elapsed_secs":0.0,"total_files":0,"total_diagnostics":0,"failed_files":0}"#,
            ],
        ] {
            let mut parser = parser();
            feed(&mut parser, &lines);
            assert_eq!(
                parser.finish().outcome.error.unwrap().code,
                "diagnostics_invalid"
            );
        }
    }

    /// rule: INV.ANALYSIS.ANALYZER-JSONL-COMPLETION
    /// bsl-analyzer 0.4.5 states the coordinate base in `start`: the adapter
    /// reads 0-based coordinates, so a stream on another base is invalid.
    #[test]
    fn start_states_a_zero_coordinate_base_or_the_stream_is_invalid() {
        let done = r#"{"type":"done","elapsed_secs":0.0,"total_files":0,"total_diagnostics":0,"failed_files":0}"#;
        let mut accepted = parser();
        feed(
            &mut accepted,
            &[
                r#"{"type":"start","total_files":0,"version":"0.4.5","line_base":0,"column_base":0}"#,
                done,
            ],
        );
        let accepted = accepted.finish();
        assert!(
            accepted.outcome.error.is_none(),
            "{:?}",
            accepted.outcome.error
        );
        for start in [
            r#"{"type":"start","total_files":0,"version":"0.4.5","line_base":1,"column_base":0}"#,
            r#"{"type":"start","total_files":0,"version":"0.4.5","line_base":0,"column_base":1}"#,
        ] {
            let mut rejected = parser();
            feed(&mut rejected, &[start, done]);
            let error = rejected.finish().outcome.error.unwrap();
            assert_eq!(error.code, "diagnostics_invalid", "{start}");
            assert!(error.message.contains("line_base"), "{}", error.message);
        }
    }

    #[test]
    fn line_length_failure_names_the_physical_line_without_copying_it() {
        let mut parser = parser();
        parser.reject_line(7, StreamErrorKind::LineTooLong);
        let result = parser.finish();
        let error = result.outcome.error.unwrap();
        assert_eq!(error.code, "diagnostics_invalid");
        assert!(error.message.contains("line 7"));
        assert!(!error.message.contains("sensitive contents"));
    }

    #[test]
    fn reported_path_cannot_escape_the_source_root_through_a_symlink() {
        let fixture = TempDir::new().unwrap();
        let source_root = fixture.path().join("source");
        let outside = fixture.path().join("outside");
        std::fs::create_dir_all(&source_root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            outside.join("Module.bsl"),
            "Procedure Outside()\nEndProcedure",
        )
        .unwrap();
        if create_directory_link_fixture_for_test(&outside, source_root.join("escape")).unwrap()
            != FileLinkFixtureOutcome::Created
        {
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::Symlink,
                "creating a directory link needs the symlink privilege",
            );
            return;
        }

        let mut parser = DiagnosticsJsonlParser::new(&source_root).unwrap();
        feed(
            &mut parser,
            &[
                r#"{"type":"start","total_files":1,"version":"0.2.62"}"#,
                r#"{"type":"file","path":"escape/Module.bsl","diagnostics":[]}"#,
                r#"{"type":"done","elapsed_secs":0.0,"total_files":1,"total_diagnostics":0,"failed_files":0}"#,
            ],
        );

        let result = parser.finish();
        assert_eq!(result.outcome.error.unwrap().code, "diagnostics_invalid");
        assert!(result.outcome.observations.is_empty());
    }

    #[test]
    fn absolute_outside_path_is_rejected_without_copying_physical_handles() {
        let fixture = TempDir::new().unwrap();
        let source_root = fixture.path().join("source");
        let outside = fixture.path().join("outside/Secret.bsl");
        std::fs::create_dir_all(&source_root).unwrap();
        std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
        std::fs::write(&outside, "Procedure Secret()\nEndProcedure").unwrap();
        let event = json!({"type":"file","path":outside,"diagnostics":[]}).to_string();
        let mut parser = DiagnosticsJsonlParser::new(&source_root).unwrap();
        feed(
            &mut parser,
            &[
                r#"{"type":"start","total_files":1,"version":"0.2.62"}"#,
                &event,
            ],
        );

        let error = parser.finish().outcome.error.unwrap();

        assert_eq!(error.code, "diagnostics_invalid");
        assert_eq!(
            error.message,
            "line 2: file.path resolves outside diagnostics source root. Check compatibility between Unica and its bundled analyzer; if the problem persists, report this reason and line number."
        );
        assert!(!error
            .message
            .contains(source_root.to_string_lossy().as_ref()));
        assert!(!error.message.contains(outside.to_string_lossy().as_ref()));
    }

    #[test]
    fn invalid_utf8_fails_closed_without_copying_input() {
        let mut parser = parser();
        parser.push_line(3, &[0xff, b's', b'e', b'c', b'r', b'e', b't']);

        let batch = parser.finish();
        let error = batch.outcome.error.unwrap();
        assert_eq!(error.code, "diagnostics_invalid");
        assert!(error.message.contains("line 3"));
        assert!(!error.message.contains("secret"));
        assert!(batch.outcome.observations.is_empty());
    }

    #[test]
    fn unknown_severity_reports_safe_line_and_reason_without_raw_values() {
        let fixture = TempDir::new().unwrap();
        let private_path = fixture.path().join("Secret.bsl");
        let secret = "private-severity-token-1064";
        let mut parser = DiagnosticsJsonlParser::new(fixture.path()).unwrap();
        let invalid = json!({
            "type": "file",
            "path": private_path,
            "diagnostics": [{
                "code": "X",
                "message": format!("{secret} at {}", private_path.display()),
                "severity": format!("{secret} at {}", private_path.display()),
                "start_line": 0,
                "start_column": 0,
                "end_line": 0,
                "end_column": 1,
                "tags": []
            }]
        });
        feed(
            &mut parser,
            &[
                r#"{"type":"start","total_files":1,"version":"test"}"#,
                &invalid.to_string(),
            ],
        );
        let outcome = parser.finish().outcome;
        assert_eq!(outcome.status, DiagnosticProviderStatus::Failed);
        assert!(!outcome.complete);
        assert!(outcome.observations.is_empty());
        let error = outcome.error.unwrap();
        assert_eq!(error.code, "diagnostics_invalid");
        assert!(!error.retryable);
        assert_eq!(
            error.message,
            "line 2: unknown diagnostic severity. Check compatibility between Unica and its bundled analyzer; if the problem persists, report this reason and line number."
        );
        assert!(!error.message.contains(secret));
        assert!(!error.message.contains("Secret.bsl"));
        assert!(!error
            .message
            .contains(fixture.path().to_string_lossy().as_ref()));
    }

    #[test]
    fn empty_stream_reports_missing_start_without_a_line_number() {
        let outcome = parser().finish().outcome;
        assert_eq!(outcome.status, DiagnosticProviderStatus::Failed);
        assert!(!outcome.complete);
        assert!(outcome.observations.is_empty());
        let error = outcome.error.unwrap();
        assert_eq!(error.code, "diagnostics_invalid");
        assert!(!error.retryable);
        assert_eq!(
            error.message,
            "stream is missing start event. Check compatibility between Unica and its bundled analyzer; if the problem persists, report this reason."
        );
    }

    #[test]
    fn hostile_schema_values_and_duplicate_paths_never_enter_protocol_errors() {
        for invalid in [
            json!({"type": "private-token C:/private/Secret.bsl"}),
            json!({"type": "file", "path": "Module.bsl", "diagnostics": [], "private-token C:/private/Secret.bsl": true}),
            json!({"type": "file", "path": "Module.bsl", "diagnostics": [{
                "code": "X", "message": "m", "severity": "Warning", "start_line": 0,
                "start_column": 0, "end_line": 0, "end_column": 1,
                "tags": ["private-token C:/private/Secret.bsl"]
            }]}),
            json!({"type": "file", "path": "private-token-Secret.bsl", "diagnostics": []}),
        ] {
            let mut parser = parser();
            feed(
                &mut parser,
                &[
                    r#"{"type":"start","total_files":2,"version":"test"}"#,
                    r#"{"type":"file","path":"private-token-Secret.bsl","diagnostics":[]}"#,
                    &invalid.to_string(),
                ],
            );
            let batch = parser.finish();
            assert!(batch.outcome.observations.is_empty());
            let error = batch.outcome.error.unwrap();
            assert_eq!(error.code, "diagnostics_invalid");
            assert!(error.message.starts_with("line 3: "));
            assert!(!error.message.contains("private-token"));
            assert!(!error.message.contains("Secret.bsl"));
            assert_eq!(
                unica_diagnostics::stream_error::canonical_stream_error(&error.message),
                Some(error.message)
            );
        }
    }

    #[test]
    fn totals_failure_reports_the_terminal_event_line() {
        for (totals, expected) in [
            ((2, 1, 0), "file totals disagree"),
            ((1, 0, 0), "diagnostic totals disagree"),
            ((1, 1, 1), "failed file totals disagree"),
        ] {
            let mut parser = parser();
            let file = diagnostic("Keep", "Warning", 1);
            let done = json!({"type": "done", "elapsed_secs": 0.1,
                "total_files": totals.0, "total_diagnostics": totals.1, "failed_files": totals.2});
            feed(
                &mut parser,
                &[
                    r#"{"type":"start","total_files":1,"version":"test"}"#,
                    &file,
                    &done.to_string(),
                    "invalid event after inconsistent totals",
                ],
            );
            let batch = parser.finish();
            assert!(batch.outcome.observations.is_empty());
            let error = batch.outcome.error.unwrap();
            assert_eq!(error.code, "diagnostics_invalid");
            assert!(error.message.starts_with(&format!("line 3: {expected}.")));
        }
    }

    #[test]
    fn delayed_line_error_preserves_the_earliest_physical_failure() {
        for (stream_line, injected_line, expected) in [
            (3, 2, "line 2: line exceeds 8388608 bytes."),
            (2, 3, "line 2: invalid JSON or event schema."),
        ] {
            let mut parser = parser();
            parser.push_line(stream_line, b"invalid private-token");
            parser.reject_line(injected_line, StreamErrorKind::LineTooLong);
            let batch = parser.finish();
            assert!(batch.outcome.observations.is_empty());
            assert!(batch.outcome.error.unwrap().message.starts_with(expected));
        }
    }

    #[test]
    fn cyrillic_path_is_preserved_as_a_private_resource_handle() {
        let mut parser = parser();
        feed(
            &mut parser,
            &[
                r#"{"type":"start","total_files":1,"version":"0.2.62"}"#,
                r#"{"type":"file","path":"ОбщиеМодули/Продажи/Ext/Module.bsl","diagnostics":[]}"#,
                r#"{"type":"done","elapsed_secs":0.1,"total_files":1,"total_diagnostics":0,"failed_files":0}"#,
            ],
        );

        let batch = parser.finish();
        assert_eq!(batch.outcome.status, DiagnosticProviderStatus::Empty);
        assert_eq!(batch.files.processed, Some(1));
    }
}
