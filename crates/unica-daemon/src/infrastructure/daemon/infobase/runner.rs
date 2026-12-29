//! Одна проверенная поставка на одну операцию, включая удержание агента.
use super::super::runner::{with_resolved_runner, PinnedRunner};
use super::super::v13_infobase_exports::{
    missing_runner_rejection, resolve_runner_with, BundledRunner,
};
use crate::infrastructure::bundled_tools::{program_stamp, resolve_stamped_tool};
use std::path::Path;
use unica_execution_contract::invocation::DomainResult;
use unica_refusal::RefusalCode;
use unica_source_contract::read::FileStamp;
use unica_work_control::cancellation::CancellationToken;

pub(super) fn execute(
    root: &Path,
    cwd: &Path,
    at: &str,
    cancellation: CancellationToken,
    run: impl FnOnce(&PinnedRunner, CancellationToken, &BundledRunner) -> DomainResult,
) -> DomainResult {
    let (resolved, before) = match resolve_runner_with(cwd, |root, name| {
        resolve_stamped_tool(root, name, &|v| {
            super::super::runner::check_version(v).is_ok()
        })
    }) {
        Ok(resolved) => resolved,
        Err(absence) => return missing_runner_rejection(Some(at.to_owned()), absence),
    };
    execute_verified(root, at, cancellation, &resolved, before, run)
}

fn execute_verified(
    root: &Path,
    at: &str,
    cancellation: CancellationToken,
    resolved: &BundledRunner,
    before: FileStamp,
    run: impl FnOnce(&PinnedRunner, CancellationToken, &BundledRunner) -> DomainResult,
) -> DomainResult {
    let program = &resolved.tool.program;
    let changed = || {
        DomainResult::canonical_rejection(
            Some(at.to_owned()),
            RefusalCode::ConcurrentChange,
            "the bundled runner changed during workspace preparation".to_owned(),
        )
    };
    with_resolved_runner(root, program, at, cancellation, |runner, cancellation| {
        if program_stamp(program).as_ref().ok() != Some(&before) {
            return changed();
        }
        runner.pin(before);
        run(runner, cancellation, resolved)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaced_runner_of_equal_length_is_not_the_verified_program() {
        let parent =
            unica_workspace::paths::normalize_path_identity(&std::env::temp_dir()).unwrap();
        let root = tempfile::tempdir_in(parent).unwrap();
        let path = root.path().join("runner");
        std::fs::write(&path, b"first").unwrap();
        let checked = program_stamp(&path).unwrap();
        assert_eq!(program_stamp(&path).unwrap(), checked);
        std::fs::rename(&path, root.path().join("previous")).unwrap();
        std::fs::write(&path, b"other").unwrap();
        let resolved = BundledRunner {
            tool: unica_artifact_delivery::engine::BundledTool {
                program: path.clone(),
                warnings: vec![],
                missing: None,
            },
            version: super::super::super::runner::VERSION.to_string(),
        };
        let attempt = || {
            execute_verified(
                root.path(),
                "push",
                CancellationToken::new(),
                &resolved,
                checked,
                |_, _, _| panic!("unverified program was dispatched"),
            )
        };
        assert_eq!(attempt().diagnostics[0]["code"], "concurrent_change");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(attempt().diagnostics[0]["code"], "concurrent_change");
    }
}
