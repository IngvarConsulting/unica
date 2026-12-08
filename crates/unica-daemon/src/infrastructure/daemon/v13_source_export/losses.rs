use serde::Serialize;
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use unica_process::runner::ProcessOutput;
use unica_workspace::paths::{
    host_path_relative_to, host_path_text, is_foreign_absolute_path, normalize_path_identity,
    same_host_path,
};

/// A full export can remove the source set's own .git directory.
#[derive(Clone, Debug)]
pub(super) struct GitLocation {
    target: PathBuf,
    worktree: PathBuf,
}

impl GitLocation {
    /// Output of `git rev-parse --is-inside-work-tree --show-toplevel`.
    pub(super) fn from_git(target: &Path, output: &ProcessOutput) -> Option<Self> {
        if !output.status_success || output.stdout_truncated || output.stdout_had_invalid_utf8 {
            return None;
        }
        let worktree = git_root(&output.stdout)?.to_path_buf();
        let target = normalize_path_identity(target).ok()?;
        Some(Self { target, worktree })
    }
}

fn git_root(text: &str) -> Option<&Path> {
    // Git terminates the path with a newline. On Unix, other newlines can be part of its name.
    let root = text
        .strip_prefix("true\n")
        .and_then(|root| root.strip_suffix('\n'))
        .or_else(|| text.strip_prefix("true\r\n")?.strip_suffix("\r\n"))?;
    let path = Path::new(root);
    path.is_absolute().then_some(path)
}

fn workspace_name(
    name: &str,
    workspace: &Path,
    target: &Path,
    worktree: Option<&Path>,
) -> Option<String> {
    let path = Path::new(name);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        if is_foreign_absolute_path(name)
            || !path.components().all(|c| matches!(c, Component::Normal(_)))
        {
            return None;
        }
        worktree?.join(path)
    };
    let relative = host_path_relative_to(&absolute, target)?;
    if relative.as_os_str().is_empty() {
        return None;
    }
    let relative = host_path_relative_to(&absolute, workspace)?;
    let text = host_path_text(relative.to_str()?.to_owned());
    // A displayed path must keep the same relative meaning for MCP clients
    // on either OS. In particular a literal Unix backslash is not a slash.
    if text.contains('\\') || is_foreign_absolute_path(&text) || text.chars().any(char::is_control)
    {
        return None;
    }
    Some(text)
}

#[derive(Serialize)]
pub(super) struct Losses {
    pub(super) count: u64,
    named: Vec<String>,
}

impl Losses {
    pub(super) fn has_git_names(value: &Value) -> bool {
        value["named"].as_array().is_some_and(|names| {
            names.iter().take(20).any(|name| {
                name.as_str()
                    .is_some_and(|name| Path::new(name).is_relative())
            })
        })
    }

    pub(super) fn reported(
        value: &Value,
        workspace: &Path,
        target: &Path,
        location: Option<&GitLocation>,
    ) -> Option<Self> {
        let count = value.get("count")?.as_u64()?;
        if count == 0 {
            return None;
        }
        let worktree = location
            .filter(|location| same_host_path(target, &location.target))
            .map(|location| location.worktree.as_path());
        // CTR.WIRE.PULL-DATA: only the first 20 examples accompany the total.
        let named = value["named"]
            .as_array()
            .into_iter()
            .flatten()
            .take(count.min(20) as usize)
            .filter_map(|item| workspace_name(item.as_str()?, workspace, target, worktree))
            .collect();
        Some(Self { count, named })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn git_discovery_preserves_the_name_between_the_header_and_the_terminator() {
        let root = std::env::temp_dir().join("line\nbreak");
        for end in ["\n", "\r\n"] {
            assert_eq!(
                git_root(&format!("true{end}{}{end}", root.display())),
                Some(root.as_path())
            );
        }
        assert!(git_root("false\n").is_none());
    }

    #[test]
    fn nested_project_and_no_git_spellings_name_only_files_in_the_selected_set() {
        let worktree = std::env::temp_dir().join("repository");
        let workspace = worktree.join("project");
        let target = workspace.join("src");
        let location = GitLocation {
            target: target.clone(),
            worktree: worktree.clone(),
        };
        let raw = json!({"count": 42, "named": [
            "project/src/Код.bsl", target.join("catalog/a.xml"), "project/src2/near.xml",
            "project/src/../outside", workspace.join("private.yaml"), worktree.join("private.txt"),
            "project/src/line\nbreak", "project/src", "project/src/dir\\..\\escape", "C:private",
            "project/src/report:old.xml",
        ]});
        let losses = Losses::reported(&raw, &workspace, &target, Some(&location)).unwrap();
        assert_eq!(losses.count, 42);
        assert_eq!(
            losses.named,
            ["src/Код.bsl", "src/catalog/a.xml", "src/report:old.xml"]
        );
        let losses = Losses::reported(&raw, &workspace, &target, None).unwrap();
        assert_eq!(losses.named, ["src/catalog/a.xml"]);
        let other = workspace.join("other");
        assert!(Losses::reported(&raw, &workspace, &other, Some(&location))
            .unwrap()
            .named
            .is_empty());
    }

    #[test]
    fn loss_examples_are_bounded_independently_of_the_total_and_optional_data() {
        let workspace = std::env::temp_dir().join("workspace");
        let target = workspace.join("src");
        let location = GitLocation {
            target: target.clone(),
            worktree: workspace.clone(),
        };
        let read = |value: &Value| Losses::reported(value, &workspace, &target, Some(&location));
        let paths: Vec<_> = (0..32).map(|i| format!("src/file{i}.xml")).collect();
        let losses = read(&json!({"count": 8000, "named": paths})).unwrap();
        assert_eq!(losses.count, 8000);
        assert_eq!(losses.named, paths[..20]);
        assert_eq!(
            read(&json!({"count": 1, "named": paths})).unwrap().named,
            paths[..1]
        );
        for value in [
            Value::Null,
            json!([]),
            json!({"count": 0, "named": []}),
            json!({"count": -1}),
        ] {
            assert!(read(&value).is_none());
        }
        let unnamed = read(&json!({"count": 4, "named": [null, 7]})).unwrap();
        assert_eq!(unnamed.count, 4);
        assert!(unnamed.named.is_empty());
    }
}
