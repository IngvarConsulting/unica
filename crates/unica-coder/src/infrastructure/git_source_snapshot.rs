//! Read the selected worktree's staged tree without writing Git objects or applying filters.
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use unica_process::runner::{system_process_runner, ProcessCommand, ProcessStreamOutput};
use unica_process::{StreamControl, STDERR_CAPTURE_LIMIT, STDOUT_CAPTURE_LIMIT};
use unica_source_contract::read::SourceDirectory;
use unica_work_control::{cancellation::CancellationToken, provider_deadline::ProviderDeadline};
use unica_workspace::actor::ProviderRootBinding;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GitSourceEntry {
    mode: String,
    oid: String,
}

impl GitSourceEntry {
    pub(crate) fn oid(&self) -> &str {
        &self.oid
    }

    pub(crate) fn is_regular(&self) -> bool {
        matches!(self.mode.as_str(), "100644" | "100755")
    }
}

pub(crate) struct GitSourceSnapshot {
    root: Arc<SourceDirectory>,
    repository: Repository,
    entries: BTreeMap<PathBuf, GitSourceEntry>,
    id: [u8; 32],
}

impl GitSourceSnapshot {
    pub(crate) fn has_worktree(source: &Path) -> io::Result<bool> {
        find_worktree(source).map(|root| root.is_some())
    }

    pub(crate) fn source_root(&self) -> &Path {
        self.root.path()
    }

    pub(crate) fn capture(
        binding: &ProviderRootBinding,
        cancellation: &CancellationToken,
        deadline: ProviderDeadline,
    ) -> io::Result<Option<Self>> {
        Self::capture_root(binding.retained_root(), cancellation, deadline)
    }

    fn capture_root(
        root: Arc<SourceDirectory>,
        cancellation: &CancellationToken,
        deadline: ProviderDeadline,
    ) -> io::Result<Option<Self>> {
        let git = Git {
            root: &root,
            repository: None,
            cancellation,
            deadline,
        };
        git.check()?;
        let Some(worktree) = find_worktree(root.path())? else {
            git.check()?;
            return Ok(None);
        };
        let discovery = git.text(&[
            "rev-parse",
            "--show-toplevel",
            "--absolute-git-dir",
            "--show-object-format",
        ])?;
        let mut lines = discovery.lines();
        let (Some(top), Some(directory), Some(object_format), None) =
            (lines.next(), lines.next(), lines.next(), lines.next())
        else {
            return Err(invalid("incomplete Git identity response"));
        };
        if std::fs::canonicalize(Path::new(top))? != std::fs::canonicalize(&worktree)? {
            return Err(invalid("Git selected a different working tree"));
        }
        let repository = Repository {
            directory: directory.to_owned(),
            worktree: top.to_owned(),
        };
        if !Path::new(&repository.directory).is_absolute() {
            return Err(invalid("Git returned a relative repository directory"));
        }
        let git = Git {
            repository: Some(&repository),
            ..git
        };
        let prefix = root
            .path()
            .strip_prefix(&worktree)
            .map_err(|_| invalid("source is outside the Git working tree"))?;
        let prefix = prefix
            .iter()
            .map(|part| {
                part.to_str()
                    .ok_or_else(|| invalid("source prefix is not UTF-8"))
            })
            .collect::<io::Result<Vec<_>>>()?
            .join("/");
        let relative = format!("--relative={prefix}");
        // Comparing with the empty tree includes every staged path (even before
        // the first commit) and omits intent-to-add entries. Git recognizes its
        // empty tree (the hash of b"tree 0\0") without writing an object.
        let empty_tree = match object_format {
            "sha1" => "4b825dc642cb6eb9a060e54bf8d69288fbee4904",
            "sha256" => "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321",
            _ => return Err(invalid("unsupported Git object format")),
        };
        let command = git.command(&[
            "diff",
            "--cached",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            "--ita-invisible-in-index",
            &relative,
            empty_tree,
            "--",
            if prefix.is_empty() { "." } else { &prefix },
        ]);
        let mut entries = BTreeMap::new();
        let mut pending = None;
        let mut error = None;
        let output =
            system_process_runner().run_streaming_records(&command, &[], 0, &mut |record| {
                let result = if let Some(entry) = pending.take() {
                    relative_path(record).and_then(|path| {
                        if entries.insert(path, entry).is_some() {
                            return Err(invalid("duplicate staged path"));
                        }
                        Ok(())
                    })
                } else {
                    manifest_entry(record, empty_tree.len()).map(|entry| pending = Some(entry))
                };
                on_result(result, &mut error)
            });
        finish(output, error)?;
        if pending.is_some() {
            return Err(invalid("missing staged path"));
        }
        let mut digest = Sha256::new();
        digest.update(b"unica-staged-source-v1\0");
        for (path, entry) in &entries {
            for part in path.iter() {
                digest.update(part.as_encoded_bytes());
                digest.update(b"/");
            }
            digest.update(b"\0");
            digest.update(entry.mode.as_bytes());
            digest.update(entry.oid.as_bytes());
        }
        git.check()?;
        Ok(Some(Self {
            root,
            repository,
            entries,
            id: digest.finalize().into(),
        }))
    }

    pub(crate) fn id(&self) -> [u8; 32] {
        self.id
    }

    pub(crate) fn entries(&self) -> &BTreeMap<PathBuf, GitSourceEntry> {
        &self.entries
    }

    pub(crate) fn read_blob(
        &self,
        path: &Path,
        cancellation: &CancellationToken,
        deadline: ProviderDeadline,
    ) -> io::Result<Vec<u8>> {
        self.read_blob_bounded(path, usize::MAX, cancellation, deadline)
    }

    pub(crate) fn read_blob_bounded(
        &self,
        path: &Path,
        limit: usize,
        cancellation: &CancellationToken,
        deadline: ProviderDeadline,
    ) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.visit_blobs(
            std::slice::from_ref(&path),
            limit,
            cancellation,
            deadline,
            |_, body| {
                bytes = body;
                Ok(())
            },
        )?;
        Ok(bytes)
    }

    pub(crate) fn read_blobs(
        &self,
        paths: &[PathBuf],
        cancellation: &CancellationToken,
        deadline: ProviderDeadline,
        mut visit: impl FnMut(&Path, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        self.visit_blobs(paths, usize::MAX, cancellation, deadline, |path, body| {
            visit(path, &body)
        })
    }

    fn visit_blobs(
        &self,
        paths: &[impl AsRef<Path>],
        limit: usize,
        cancellation: &CancellationToken,
        deadline: ProviderDeadline,
        mut visit: impl FnMut(&Path, Vec<u8>) -> io::Result<()>,
    ) -> io::Result<()> {
        let git = Git {
            root: &self.root,
            repository: Some(&self.repository),
            cancellation,
            deadline,
        };
        git.check()?;
        if paths.is_empty() {
            return Ok(());
        }
        let mut input = Vec::new();
        for path in paths {
            let entry = self.entries.get(path.as_ref()).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "path absent from staged source")
            })?;
            if !entry.is_regular() {
                return Err(invalid("staged source is not a regular blob"));
            }
            input.extend_from_slice(entry.oid.as_bytes());
            input.push(b'\n');
        }
        let mut parser = BatchReader {
            limit,
            ..Default::default()
        };
        let mut requested = paths.iter();
        let mut next = requested.next();
        let mut error = None;
        let command = git.command(&["cat-file", "--batch"]);
        let output =
            system_process_runner().run_streaming_bytes(&command, &input, &mut |mut chunk| {
                let result = (|| {
                    while !chunk.is_empty() {
                        let path = next
                            .ok_or_else(|| invalid("unexpected Git batch object"))?
                            .as_ref();
                        if let Some(bytes) = parser.consume(&mut chunk, self.entries[path].oid())? {
                            visit(path, bytes)?;
                            next = requested.next();
                        }
                    }
                    Ok(())
                })();
                on_result(result, &mut error)
            });
        finish(output, error)?;
        if next.is_some() {
            return Err(invalid("truncated Git batch"));
        }
        git.check()
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn valid_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn manifest_entry(raw: &[u8], oid_length: usize) -> io::Result<GitSourceEntry> {
    let header = std::str::from_utf8(raw).map_err(|_| invalid("invalid Git diff header"))?;
    let mut parts = header.split(' ');
    let (Some(":000000"), Some(mode), Some(old), Some(oid), Some("A"), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(invalid(
            "staged source has unresolved entries or an invalid Git diff",
        ));
    };
    if !matches!(mode, "100644" | "100755" | "120000" | "160000")
        || old.len() != oid_length
        || !old.bytes().all(|b| b == b'0')
        || oid.len() != oid_length
        || !valid_oid(oid)
        || oid.bytes().all(|b| b == b'0')
    {
        return Err(invalid("invalid staged source entry"));
    }
    Ok(GitSourceEntry {
        mode: mode.to_owned(),
        oid: oid.to_owned(),
    })
}

fn relative_path(raw: &[u8]) -> io::Result<PathBuf> {
    let raw = std::str::from_utf8(raw).map_err(|_| invalid("staged source path is not UTF-8"))?;
    let mut path = PathBuf::new();
    for part in raw.split('/') {
        let mut components = Path::new(part).components();
        if !matches!(components.next(), Some(Component::Normal(name)) if name == part)
            || components.next().is_some()
        {
            return Err(invalid("staged source path is not relative to its root"));
        }
        path.push(part);
    }
    Ok(path)
}

fn find_worktree(source: &Path) -> io::Result<Option<PathBuf>> {
    for parent in source.ancestors() {
        match std::fs::symlink_metadata(parent.join(".git")) {
            Ok(meta) if meta.is_dir() || meta.is_file() => return Ok(Some(parent.to_owned())),
            Ok(_) => return Err(invalid("unsupported Git worktree marker")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

struct Repository {
    directory: String,
    worktree: String,
}

struct Git<'a> {
    root: &'a SourceDirectory,
    repository: Option<&'a Repository>,
    cancellation: &'a CancellationToken,
    deadline: ProviderDeadline,
}

impl Git<'_> {
    fn check(&self) -> io::Result<()> {
        if self.cancellation.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Git source read cancelled",
            ));
        }
        if self.deadline.is_elapsed() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Git source read timed out",
            ));
        }
        self.root.validate_named_identity()
    }

    fn command(&self, args: &[&str]) -> ProcessCommand {
        let env_remove = std::env::vars_os()
            .map(|(key, _)| key)
            .filter(|key| {
                key.to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("GIT_")
            })
            .collect();
        let mut command = ProcessCommand {
            program: PathBuf::from("git"),
            args: [
                "--no-pager",
                "--no-optional-locks",
                "--no-replace-objects",
                "--literal-pathspecs",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "protocol.allow=never",
            ]
            .into_iter()
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect(),
            cwd: self.root.path().to_owned(),
            env_remove,
            env: [
                ("LC_ALL", "C"),
                ("GIT_NO_LAZY_FETCH", "1"),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_ALLOW_PROTOCOL", ""),
            ]
            .into_iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect(),
            capture_limits: Some((STDOUT_CAPTURE_LIMIT, STDERR_CAPTURE_LIMIT)),
            cancellation: self.cancellation.clone(),
            timeout: self.deadline.remaining(),
        };
        if let Some(repository) = self.repository {
            // Read by object identity from the discovered worktree, even if a later
            // edit places another .git marker below it. Git never rediscovers the
            // repository while consuming a captured manifest.
            command
                .args
                .insert(0, format!("--git-dir={}", repository.directory));
            command
                .args
                .insert(1, format!("--work-tree={}", repository.worktree));
            command.cwd = PathBuf::from(&repository.worktree);
        }
        command
    }

    fn text(&self, args: &[&str]) -> io::Result<String> {
        self.check()?;
        let output = system_process_runner()
            .run(&self.command(args))
            .map_err(io::Error::other)?;
        self.check()?;
        if !output.status_success || output.stdout_truncated || output.stdout_had_invalid_utf8 {
            return Err(io::Error::other("Git could not identify the staged source"));
        }
        if !output.stdout.ends_with('\n') {
            return Err(invalid("incomplete Git identity response"));
        }
        Ok(output.stdout)
    }
}

fn on_result(result: io::Result<()>, error: &mut Option<io::Error>) -> StreamControl {
    match result {
        Ok(()) => StreamControl::Continue,
        Err(failure) => {
            *error = Some(failure);
            StreamControl::Stop
        }
    }
}

fn finish(output: Result<ProcessStreamOutput, String>, error: Option<io::Error>) -> io::Result<()> {
    if let Some(error) = error {
        return Err(error);
    }
    let output = output.map_err(io::Error::other)?;
    if output.cancelled {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Git source read cancelled",
        ));
    }
    if output.timed_out {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Git source read timed out",
        ));
    }
    if !output.status_success || output.line_error.is_some() || output.stopped_by_consumer {
        return Err(io::Error::other("incomplete staged Git source"));
    }
    Ok(())
}

#[derive(Default)]
struct BatchReader {
    limit: usize,
    header: Vec<u8>,
    remaining: Option<usize>,
    body: Vec<u8>,
}

impl BatchReader {
    /// Git emits "<oid> blob <length>\n<bytes>\n". Retain at most one blob.
    fn consume(&mut self, chunk: &mut &[u8], oid: &str) -> io::Result<Option<Vec<u8>>> {
        if self.remaining.is_none() {
            let end = chunk.iter().position(|b| *b == b'\n');
            let count = end.unwrap_or(chunk.len());
            // Longest allowed header: requested OID, " blob ", decimal usize.
            if self.header.len().saturating_add(count)
                > oid.len() + 7 + usize::MAX.ilog10() as usize
            {
                return Err(invalid("invalid Git blob header length"));
            }
            self.header.extend_from_slice(&chunk[..count]);
            *chunk = &chunk[count..];
            if end.is_none() {
                return Ok(None);
            }
            *chunk = &chunk[1..];
            let length = std::str::from_utf8(&self.header)
                .ok()
                .and_then(|line| line.strip_prefix(oid))
                .and_then(|suffix| suffix.strip_prefix(" blob "))
                .filter(|length| !length.is_empty() && length.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|length| length.parse::<usize>().ok())
                .ok_or_else(|| invalid("unexpected Git blob identity, type or length"))?;
            if length > self.limit {
                return Err(invalid("staged Git blob exceeds the requested read limit"));
            }
            self.header.clear();
            self.remaining = Some(length);
        }
        let remaining = self.remaining.as_mut().expect("blob header read");
        let count = (*remaining).min(chunk.len());
        self.body.try_reserve(count).map_err(io::Error::other)?;
        self.body.extend_from_slice(&chunk[..count]);
        *remaining -= count;
        *chunk = &chunk[count..];
        if *remaining != 0 || chunk.is_empty() {
            return Ok(None);
        }
        if chunk[0] != b'\n' {
            return Err(invalid("invalid Git blob terminator"));
        }
        *chunk = &chunk[1..];
        self.remaining = None;
        Ok(Some(std::mem::take(&mut self.body)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_frames_preserve_binary_data_and_validate_the_requested_identity() {
        let oid = "8a4c34568c7648cffdd2107f1edfd157782dcc93";
        let mut stream = format!("{oid} blob 3\n").into_bytes();
        stream.extend_from_slice(&[0, 255, b'\n', b'\n']);
        stream.extend_from_slice(format!("{oid} blob 0\n\n").as_bytes());
        let mut parser = BatchReader {
            limit: 3,
            ..Default::default()
        };
        let mut bodies = Vec::new();
        for byte in stream.chunks(1) {
            let mut chunk = byte;
            if let Some(body) = parser.consume(&mut chunk, oid).unwrap() {
                bodies.push(body);
            }
            assert!(chunk.is_empty());
        }
        assert_eq!(bodies, [vec![0, 255, b'\n'], Vec::new()]);
        for header in [
            format!("{oid} tree 0\n"),
            format!("{} blob 0\n", "f".repeat(40)),
            format!("{oid} blob 1\nA!"),
        ] {
            assert!(BatchReader {
                limit: 3,
                ..Default::default()
            }
            .consume(&mut header.as_bytes(), oid)
            .is_err());
        }
        let large = format!("{oid} blob 4\n");
        assert!(parser.consume(&mut large.as_bytes(), oid).is_err());
        assert!(parser.body.is_empty());
    }

    #[test]
    fn unresolved_entries_and_unsafe_paths_are_never_regular_blobs() {
        let old = "0".repeat(64);
        let oid = "1".repeat(64);
        let raw = |mode, status| format!(":000000 {mode} {old} {oid} {status}");
        assert!(manifest_entry(raw("100755", "A").as_bytes(), 64)
            .unwrap()
            .is_regular());
        assert!(!manifest_entry(raw("120000", "A").as_bytes(), 64)
            .unwrap()
            .is_regular());
        assert!(manifest_entry(raw("100644", "U").as_bytes(), 64).is_err());
        assert!(manifest_entry(raw("100644", "A").as_bytes(), 40).is_err());
        for path in ["", "/root", "src/../outside", "src/./x", "src//x"] {
            assert!(relative_path(path.as_bytes()).is_err());
        }
    }

    #[test]
    fn medium_selected_tree_reads_the_staged_binary_and_rechecks_only_that_tree() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let source = repo.join("src");
        std::fs::create_dir_all(&source).unwrap();
        let root = Arc::new(
            unica_workspace::read::open_source_directory(&source.canonicalize().unwrap()).unwrap(),
        );
        let cancel = CancellationToken::new();
        let deadline = ProviderDeadline::no_deadline();
        let capture = || GitSourceSnapshot::capture_root(root.clone(), &cancel, deadline).unwrap();
        assert!(capture().is_none());
        let repo_dir =
            unica_workspace::read::open_source_directory(&repo.canonicalize().unwrap()).unwrap();
        let git = Git {
            root: &repo_dir,
            repository: None,
            cancellation: &cancel,
            deadline,
        };
        let run = |args: &[&str]| {
            let output = system_process_runner().run(&git.command(args)).unwrap();
            assert!(output.status_success, "{}", output.stderr);
        };
        run(&["init", "--quiet"]);
        let payload = Path::new("Пакет.bin");
        std::fs::write(source.join(payload), [0, 240, b'\n']).unwrap();
        std::fs::write(source.join("Intent.xml"), b"unpublished").unwrap();
        std::fs::write(repo.join("other.xml"), b"outside").unwrap();
        run(&["add", "--", "src/Пакет.bin", "other.xml"]);
        run(&["add", "-N", "--", "src/Intent.xml"]);
        let index = repo.join(".git/index");
        let index_before = std::fs::read(&index).unwrap();
        let before = capture().unwrap();
        assert_eq!(std::fs::read(&index).unwrap(), index_before);
        assert_eq!(before.entries().len(), 1);
        assert!(before.entries()[payload].is_regular());
        std::fs::write(source.join(payload), b"working bytes").unwrap();
        std::fs::write(source.join("Untracked.xml"), b"untracked").unwrap();
        std::fs::write(repo.join("other.xml"), b"outside changed").unwrap();
        run(&["add", "--", "other.xml"]);
        assert_eq!(before.id(), capture().unwrap().id());
        assert_eq!(
            before.read_blob(payload, &cancel, deadline).unwrap(),
            [0, 240, b'\n']
        );
        run(&["add", "--", "src/Пакет.bin"]);
        let after = capture().unwrap();
        assert_ne!(before.id(), after.id());
        let mut actual = Vec::new();
        after
            .read_blobs(&[payload.into()], &cancel, deadline, |_, body| {
                actual.extend_from_slice(body);
                Ok(())
            })
            .unwrap();
        assert_eq!(actual, b"working bytes");
        assert_eq!(
            before.read_blob(payload, &cancel, deadline).unwrap(),
            [0, 240, b'\n']
        );
        run(&["rm", "--cached", "--", "src/Пакет.bin"]);
        assert!(capture().unwrap().entries().is_empty());
        run(&["-C", source.to_str().unwrap(), "init", "--quiet"]);
        assert_eq!(
            before.read_blob(payload, &cancel, deadline).unwrap(),
            [0, 240, b'\n']
        );
    }
}
