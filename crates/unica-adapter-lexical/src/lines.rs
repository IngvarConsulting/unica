//! Candidate BSL lines of one source root through `git grep`.
//!
//! The engine only selects lines; it decides no match, column or address.
//! The caller re-matches every line it receives with its own matcher, so a
//! pattern here must select a superset of the lines that matcher accepts.
//! Records arrive in Git's path order: the full relative path compared
//! byte-wise, which a directory walk reproduces by sorting a directory's
//! entries as `name` for a file and `name/` for a directory.

use crate::provider::{generated_corpus_exclusion, git_glob_literal_prefix, process_exit_code_is};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use unica_code_intelligence::candidate_lines::CandidateLines;
use unica_process::runner::{ProcessCommand, ProcessRunner, ProcessStreamFailure};
use unica_process::StreamControl;
use unica_work_control::cancellation::CancellationToken;

pub use unica_code_intelligence::candidate_lines::{
    CandidateCorpus, CandidateEnd, CandidateLine, CandidatePattern, CandidateStream,
};

/// Whether `root` lies inside a Git work tree that a candidate stream can
/// read. A missing Git or any failure answers `false`.
pub fn inside_work_tree(
    runner: &(dyn ProcessRunner + Send + Sync),
    root: &Path,
    cancellation: &CancellationToken,
) -> bool {
    let command = ProcessCommand {
        program: PathBuf::from("git"),
        args: vec!["rev-parse".to_string(), "--is-inside-work-tree".to_string()],
        cwd: root.to_path_buf(),
        env: Vec::new(),
        env_remove: Vec::new(),
        capture_limits: Some((64, 4096)),
        timeout: None,
        cancellation: cancellation.clone(),
    };
    runner
        .run(&command)
        .is_ok_and(|output| output.status_success && output.stdout.trim() == "true")
}

/// Whether the corpus holds a Git work tree of its own: a submodule
/// (gitlink) or an embedded repository, tracked or not. `git grep` reads
/// neither, so a candidate stream would miss their files; only the walk can
/// read such a corpus. Any failure to tell answers `true`.
pub fn holds_foreign_work_tree(
    runner: &(dyn ProcessRunner + Send + Sync),
    root: &Path,
    corpus: &CandidateCorpus,
    max_line_bytes: usize,
    cancellation: &CancellationToken,
) -> bool {
    // Index entries print as `<mode> <object> <stage>\t<path>`, untracked
    // entries as the bare path; an embedded repository is listed as its
    // directory with a trailing slash, never entered.
    let mut args = [
        "-c",
        "core.quotepath=false",
        "ls-files",
        "--stage",
        "--others",
        "--",
    ]
    .map(str::to_string)
    .to_vec();
    args.push(match &corpus.subtree {
        None => ".".to_string(),
        Some(prefix) => format!(":(literal){prefix}"),
    });
    args.push(generated_corpus_exclusion());
    for excluded in &corpus.excluded {
        args.push(format!(":(exclude,literal){excluded}"));
    }
    let command = ProcessCommand {
        program: PathBuf::from("git"),
        args,
        cwd: root.to_path_buf(),
        env: Vec::new(),
        env_remove: Vec::new(),
        capture_limits: None,
        timeout: None,
        cancellation: cancellation.clone(),
    };
    let mut found = false;
    let mut consume = |_: usize, record: &[u8]| {
        let record = record.strip_suffix(b"\r").unwrap_or(record);
        let gitlink = record.starts_with(b"160000 ") && record.contains(&b'\t');
        let path = record.strip_suffix(b"\"").unwrap_or(record);
        if gitlink || path.ends_with(b"/") {
            found = true;
            return StreamControl::Stop;
        }
        StreamControl::Continue
    };
    match runner.run_streaming_staged(&command, max_line_bytes, &mut consume) {
        Ok(output) => {
            found
                || output.line_error.is_some()
                || output.cancelled
                || !(output.status_success && output.stderr.trim().is_empty())
        }
        Err(_) => true,
    }
}

fn fixed_with_long_lines(text: &str, max_line_bytes: usize) -> String {
    let mut expression = String::from("(*LF)");
    for byte in text.bytes() {
        write!(expression, "\\x{byte:02x}").expect("writing to a String succeeds");
    }

    // Git uses a byte locale. Select the limit itself too: its output drops
    // the LF included in the walk's byte count. Split the exact repetition
    // into chunks since one PCRE quantifier cannot represent the whole limit.
    let chunks = max_line_bytes / 32768;
    let tail = max_line_bytes % 32768;
    write!(expression, "|^(?:.{{32768}}+){{{chunks}}}+.{{{tail}}}+")
        .expect("writing to a String succeeds");
    expression
}

/// Streams candidate BSL lines of `root` to `on_line`.
///
/// Tracked, untracked and ignored files are read alike, binary-looking
/// files as text, the generated `.build` cache never. The process runs
/// without its own deadline; only `cancellation` stops it early.
pub fn stream_candidate_lines(
    runner: &(dyn ProcessRunner + Send + Sync),
    root: &Path,
    pattern: &CandidatePattern,
    corpus: &CandidateCorpus,
    max_line_bytes: usize,
    cancellation: &CancellationToken,
    on_line: &mut dyn FnMut(CandidateLine<'_>) -> StreamControl,
) -> (CandidateEnd, CandidateStream) {
    let mut args = [
        "-c",
        "core.quotepath=false",
        // A user's grep defaults must not change the record shape or the
        // paths: one column-free record per line, relative to the root.
        "-c",
        "grep.column=false",
        "-c",
        "grep.fullName=false",
        "grep",
        "--no-color",
        "--untracked",
        "--no-exclude-standard",
        "--null",
        "--text",
        "-n",
    ]
    .map(str::to_string)
    .to_vec();
    match pattern {
        CandidatePattern::Fixed(text) => args.extend(["-F".into(), "-e".into(), text.clone()]),
        CandidatePattern::Extended(text) => args.extend(["-E".into(), "-e".into(), text.clone()]),
        CandidatePattern::FixedWithLongLines(text) => {
            args.extend([
                "-P".into(),
                "-e".into(),
                fixed_with_long_lines(text, max_line_bytes),
            ]);
        }
    }
    args.push("--".into());
    const BSL_GLOB: &str = "**/*.[bB][sS][lL]";
    args.push(match &corpus.subtree {
        None => format!(":(glob){BSL_GLOB}"),
        Some(prefix) => format!(":(glob){}/{BSL_GLOB}", git_glob_literal_prefix(prefix)),
    });
    args.push(generated_corpus_exclusion());
    for excluded in &corpus.excluded {
        args.push(format!(":(exclude,literal){excluded}"));
    }
    for prefix in &corpus.excluded_name_prefixes {
        let prefix = git_glob_literal_prefix(prefix);
        args.push(format!(":(exclude,glob)**/{prefix}*"));
        args.push(format!(":(exclude,glob)**/{prefix}*/**"));
    }
    let command = ProcessCommand {
        program: PathBuf::from("git"),
        args,
        cwd: root.to_path_buf(),
        // Byte-wise matching and bracket ranges, whatever the host locale.
        env: vec![(OsString::from("LC_ALL"), OsString::from("C"))],
        env_remove: Vec::new(),
        capture_limits: None,
        timeout: None,
        cancellation: cancellation.clone(),
    };
    let mut stream = CandidateStream::default();
    let mut consume = |_: usize, record: &[u8]| {
        let mut parts = record.splitn(3, |byte| *byte == 0);
        let (Some(path), Some(line), Some(text)) = (parts.next(), parts.next(), parts.next())
        else {
            stream.malformed_records += 1;
            return StreamControl::Continue;
        };
        let Some(line) = std::str::from_utf8(line)
            .ok()
            .and_then(|line| line.parse::<usize>().ok())
            .filter(|line| *line > 0 && !path.is_empty())
        else {
            stream.malformed_records += 1;
            return StreamControl::Continue;
        };
        on_line(CandidateLine { path, line, text })
    };
    let output = match runner.run_streaming_staged(&command, max_line_bytes, &mut consume) {
        Ok(output) => output,
        Err(ProcessStreamFailure::Spawn(message)) => {
            return (
                CandidateEnd::Unavailable(format!("git could not be started: {message}")),
                stream,
            )
        }
        Err(ProcessStreamFailure::Run(message)) => {
            return (
                CandidateEnd::Failed(format!("git grep failed: {message}")),
                stream,
            )
        }
    };
    if output.line_error.is_some() {
        stream.overlong_lines += 1;
    }
    let end = if output.cancelled {
        CandidateEnd::Cancelled
    } else if output.stopped_by_consumer {
        CandidateEnd::Stopped
    } else if output.stderr.trim().is_empty()
        && (output.status_success || process_exit_code_is(&output.status, 1))
    {
        CandidateEnd::Completed
    } else if output.stderr.contains("not a git repository")
        && process_exit_code_is(&output.status, 128)
    {
        CandidateEnd::Unavailable("the source root is not inside a Git work tree".to_string())
    } else if output.stderr.trim().is_empty() {
        CandidateEnd::Failed(format!("git grep exited with status {}", output.status))
    } else {
        // Git reports a directory it could not read on stderr and still
        // exits successfully: that corpus was not read, which is no answer.
        CandidateEnd::Failed(format!("git grep: {}", output.stderr.trim()))
    };
    (end, stream)
}

/// Candidate lines through `git grep` of the given process runner.
pub struct GitCandidateLines {
    runner: &'static (dyn ProcessRunner + Send + Sync),
}

impl GitCandidateLines {
    pub fn new(runner: &'static (dyn ProcessRunner + Send + Sync)) -> Self {
        Self { runner }
    }
}

impl CandidateLines for GitCandidateLines {
    fn reads(
        &self,
        root: &Path,
        corpus: &CandidateCorpus,
        max_line_bytes: usize,
        cancellation: &CancellationToken,
    ) -> bool {
        inside_work_tree(self.runner, root, cancellation)
            && !holds_foreign_work_tree(self.runner, root, corpus, max_line_bytes, cancellation)
    }

    fn stream(
        &self,
        root: &Path,
        pattern: &CandidatePattern,
        corpus: &CandidateCorpus,
        max_line_bytes: usize,
        cancellation: &CancellationToken,
        on_line: &mut dyn FnMut(CandidateLine<'_>) -> ControlFlow<()>,
    ) -> (CandidateEnd, CandidateStream) {
        stream_candidate_lines(
            self.runner,
            root,
            pattern,
            corpus,
            max_line_bytes,
            cancellation,
            &mut |line| match on_line(line) {
                ControlFlow::Continue(()) => StreamControl::Continue,
                ControlFlow::Break(()) => StreamControl::Stop,
            },
        )
    }
}
