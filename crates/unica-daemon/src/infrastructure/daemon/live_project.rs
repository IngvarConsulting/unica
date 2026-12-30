//! One subscription for an admitted actor. Never pass a runner-supplied
//! path to the filesystem. The idle daemon is not owned by the watcher.
use super::infobase::inputs::{observe, StableInputs};
use crate::infrastructure::source_workspace::{WorkspaceActor, WorkspaceActorRegistry};
use notify::{EventKind, RecursiveMode, Watcher};
use std::path::Path;
use std::sync::{mpsc, Arc};
use unica_workspace::project_history::{Cut, ProjectHistory};

#[derive(Clone, Default)]
pub(super) struct Projects(pub Option<Arc<WorkspaceActorRegistry>>);
impl std::fmt::Debug for Projects {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Projects")
    }
}
impl Projects {
    pub(super) fn capture(&self, root: &Path, inputs: Option<&StableInputs>) -> Cut {
        let Some(actors) = self.0.as_ref() else {
            return Cut::default();
        };
        let owned;
        let inputs = match inputs {
            Some(i) => i,
            None => {
                let Ok(i) = observe(root, None) else {
                    return Cut::default();
                };
                owned = i;
                &owned
            }
        };
        if let Some(h) = actors.observed_project(root, &inputs.profile()) {
            return h.capture();
        }
        // The first command without an editor still needs workspace admission.
        // Until the initial enumeration finishes the runner uses its disk path.
        let cold = super::server::admit_history(root, actors, inputs);
        actors
            .observed_project(root, &inputs.profile())
            .map(|h| h.capture())
            .unwrap_or(cold)
    }
}

pub(super) fn connect(
    actor: &Arc<WorkspaceActor>,
    declaration: Option<[u8; 32]>,
    profile: Option<&str>,
) {
    let Some(revision) = declaration else { return };
    let history = actor.project_history_for(profile);
    let root = actor.identity().workspace_root().to_owned();
    let weak = Arc::downgrade(&history);
    history.observe(|| {
        // Recursive registration can itself walk the tree on some hosts.
        // Neither ping nor the admitting call waits for it.
        std::thread::Builder::new()
            .name("project-history".into())
            .spawn(move || {
                let Ok(inputs) = observe(&root, None) else {
                    return;
                };
                if !inputs.declaration_matches(revision) {
                    return;
                }
                let profile = inputs.profile();
                let Some(excluded) = inputs.excluded else {
                    return;
                };
                let Some(history) = weak.upgrade() else {
                    return;
                };
                let Ok((watcher, rx)) = watch(&history, profile, excluded) else {
                    return;
                };
                drop(history);
                while rx.recv().is_ok() {
                    let Some(model) = weak.upgrade() else { break };
                    model.initialize();
                }
                drop(watcher);
            })
            .ok()
    });
}

fn watch(
    history: &Arc<ProjectHistory>,
    profile: String,
    excluded: Vec<std::path::PathBuf>,
) -> notify::Result<(notify::RecommendedWatcher, mpsc::Receiver<()>)> {
    let weak = Arc::downgrade(history);
    let mut watcher = notify::RecommendedWatcher::new(
        move |event: notify::Result<notify::Event>| {
            let Some(model) = weak.upgrade() else { return };
            match event {
                Err(_) => model.stop_observing(),
                Ok(e) if e.need_rescan() => model.lost(),
                Ok(e) if matches!(e.kind, EventKind::Access(_)) => (),
                Ok(e) if !e.paths.is_empty() => {
                    use notify::event::{ModifyKind, RenameMode};
                    match e.kind {
                        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
                            model.rename_half(&e.paths, true)
                        }
                        EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
                            model.rename_half(&e.paths, false)
                        }
                        EventKind::Modify(ModifyKind::Name(RenameMode::Both))
                            if e.paths.len() == 2 =>
                        {
                            model.rename_half(&e.paths[..1], true);
                            model.rename_half(&e.paths[1..], false);
                        }
                        _ => model.changed(&e.paths),
                    }
                }
                _ => model.lost(),
            }
        },
        notify::Config::default().with_follow_symlinks(false),
    )?;
    for root in history.roots() {
        watcher.watch(root, RecursiveMode::Recursive)?;
    }
    let (wake, rx) = mpsc::sync_channel(1);
    history.start(profile, wake, excluded);
    Ok((watcher, rx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::source_workspace::actor_registry;
    use std::time::Duration;
    use unica_source_contract::{workspace::WorkspaceContext, SourceFormat, SourceSetKind};
    use unica_workspace::actor::WorkspaceSourceSetInput;
    use unica_workspace::source_profile::platform_xml_source_profile;

    #[test]
    fn project_history_observes_external_changes_under_an_ignored_subsystem() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let sets = root.join("src");
        let local = sets.join("Local");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(sets.join(".gitignore"), "Local/").unwrap();
        std::fs::write(
            root.join("v8project.yaml"),
            "format: DESIGNER\nsource-set: [{name: main, type: CONFIGURATION, path: src}]\n",
        )
        .unwrap();
        let actors = Arc::new(actor_registry());
        let kind = SourceSetKind::Configuration;
        let ctx = WorkspaceContext {
            workspace_root: root.into(),
            cwd: root.into(),
            cache_root: root.join(".build/unica"),
            workspace_epoch: 1,
        };
        let actor = actors
            .get_or_create(
                &ctx,
                [WorkspaceSourceSetInput::new(
                    "main",
                    &sets,
                    kind,
                    SourceFormat::PlatformXml,
                    platform_xml_source_profile(kind, &sets),
                )],
                "watch-test",
            )
            .unwrap();
        let model = actor.project_history();
        let inputs = observe(root, None).unwrap();
        let (_watcher, rx) = watch(&model, inputs.profile(), vec![]).unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        model.initialize();
        let projects = Projects(Some(actors));
        let before = projects.capture(root, Some(&inputs));
        let initial = before.tree("main").unwrap();
        assert!(initial.is_empty());
        let saved = local.join("Module.bsl");
        std::fs::write(&saved, b"one").unwrap();
        // Create and write notifications can straddle a refresh. A cut
        // invalidated during the read is unavailable until the next wake.
        // Check the first available cut, even if its contents are wrong.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let published = loop {
            rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .unwrap();
            let next = projects.capture(root, Some(&inputs));
            if next.tree("main").is_some() {
                break next;
            }
        };
        let updated = published.tree("main").unwrap();
        assert_eq!(updated.len(), 1);
        assert_eq!(
            updated.changes_since(&initial.position).unwrap().next(),
            Some((
                "Local/Module.bsl",
                Some("43dd47ea691c90a5fa7827892c70241913351963")
            ))
        );
        let mut full = Vec::new();
        let token = unica_work_control::cancellation::CancellationToken::new();
        super::super::runner_progress::send_project(
            &mut full,
            &token,
            "id",
            "binding",
            None,
            Some(updated),
        )
        .unwrap();
        let answer: serde_json::Value = serde_json::from_slice(&full).unwrap();
        assert_eq!(answer["entries"][0][0], "Local/Module.bsl");
        assert_eq!(answer["count"], 1);
        assert!(answer["base"].is_null());
        assert!(String::from_utf8(full).unwrap().ends_with(",\"count\":1}"));
        // Cancel after the first bytes of an actual project have been written.
        struct Interrupt<'a>(
            &'a unica_work_control::cancellation::CancellationToken,
            Vec<u8>,
        );
        impl std::io::Write for Interrupt<'_> {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.1.extend_from_slice(buf);
                if self.1.ends_with(b"[") {
                    self.0.cancel();
                }
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let cancel = unica_work_control::cancellation::CancellationToken::new();
        let mut mid = Interrupt(&cancel, Vec::new());
        let err = super::super::runner_progress::send_project(
            &mut mid,
            &cancel.protect_process_on_spawn(),
            "id",
            "binding",
            None,
            Some(updated),
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        assert!(mid.1.ends_with(b"["));
        std::fs::remove_file(saved).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        let removed = loop {
            rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
                .unwrap();
            let next = model.capture();
            if next.tree("main").is_some_and(|t| t.is_empty()) {
                break next;
            }
        };
        let mut diff = vec![];
        super::super::runner_progress::send_project(
            &mut diff,
            &token,
            "id",
            "binding",
            Some(&updated.position),
            removed.tree("main"),
        )
        .unwrap();
        let answer: serde_json::Value = serde_json::from_slice(&diff).unwrap();
        assert_eq!(
            answer["entries"],
            serde_json::json!([["Local/Module.bsl", null]])
        );
        assert_eq!(answer["base"], serde_json::json!(updated.position));
    }
}
