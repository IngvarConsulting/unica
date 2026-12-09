//! Indexed metadata references over a retained read source.
use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use unica_address::address::QualifiedAddress;
use unica_metadata_designer::remove::{
    reference_query::{ReferenceQuery, ReferenceSearchArea},
    MetaRemoveReference,
};
use unica_source_contract::proposal::{
    ApplyPlanError, ApplyPlanErrorKind, ApplyStagingError, ApplyStagingErrorKind,
};
use unica_source_contract::read::{SourceDirectory, SourceEntry};
use unica_work_control::{cancellation::CancellationToken, provider_deadline::ProviderDeadline};
use unica_workspace::actor::ProviderRootBinding;

pub fn search(
    binding: &ProviderRootBinding,
    cache: &super::v13_large_configuration::RegistrationCache,
    target: &QualifiedAddress,
    cancellation: &CancellationToken,
    deadline: ProviderDeadline,
) -> Result<Vec<serde_json::Value>, ApplyPlanError> {
    let invalid = |message| ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message);
    if binding.source_format() != unica_source_contract::SourceFormat::PlatformXml
        || binding.source_kind().is_external()
    {
        return Err(invalid(
            "reference search requires a Designer XML configuration",
        ));
    }
    let [owner] = target.segments() else {
        return Err(invalid("expected a top-level metadata object"));
    };
    let Some((layout, name)) =
        unica_source_designer::layout::metadata_kind(owner.kind().as_str()).zip(owner.name())
    else {
        return Err(invalid("expected a named metadata object"));
    };
    let payload = PathBuf::from(layout.directory).join(name);
    let descriptor = payload.with_extension("xml");
    let reads = ReferenceReads {
        root: binding.retained_root(),
        cancellation,
        deadline,
    };
    let stage = |error| ApplyPlanError::staging(error, "at");
    let snapshot =
        super::git_source_snapshot::GitSourceSnapshot::capture(binding, cancellation, deadline)
            .map_err(|error| stage(read_error(error)))?;
    let read = |path: &Path| match &snapshot {
        Some(snapshot) => snapshot.read_blob(path, cancellation, deadline),
        None => reads.root.read_relative_regular_bounded(path, usize::MAX),
    };
    let descriptor_bytes = read(&descriptor).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                "metadata descriptor was not found",
            )
        } else {
            stage(read_error(error))
        }
    })?;
    let query = ReferenceQuery::new(layout, name, &descriptor_bytes, |form| {
        read(&payload.join("Forms").join(form).with_extension("xml"))
            .map_err(|error| error.to_string())
    })
    .map_err(|message| ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message))?;
    if layout.tag == "XDTOPackage" {
        read(&payload.join("Ext/Package.bin")).map_err(|error| stage(read_error(error)))?;
    }
    let progress = |done, total| {
        cancellation.publish_task_progress(serde_json::json!({
            "phase": {"id": "reconcile_references"},
            "count": {"done": done, "total": total, "unit": "files"},
        }))
    };
    let mut candidates = std::collections::BTreeSet::new();
    if let Some(snapshot) = &snapshot {
        candidates.extend(
            cache
                .git_references
                .candidates(
                    snapshot,
                    layout,
                    name,
                    cancellation,
                    deadline,
                    Some(&progress),
                )
                .map_err(stage)?,
        );
        candidates.insert(PathBuf::from("Configuration.xml"));
        candidates.insert(descriptor.clone());
        candidates.extend(
            snapshot
                .entries()
                .range(payload.clone()..)
                .take_while(|(path, _)| path.starts_with(&payload))
                .map(|(path, _)| path.clone()),
        );
        if layout.tag == "XDTOPackage" {
            candidates.extend(
                snapshot
                    .entries()
                    .keys()
                    .filter(|path| {
                        path.starts_with("XDTOPackages") && path.ends_with("Ext/Package.bin")
                    })
                    .cloned(),
            );
        }
    } else {
        let indexed = match query.index_ids() {
            Some(ids) => cache
                .source_references
                .candidates(
                    binding,
                    layout.tag,
                    name,
                    &ids,
                    &mut || reads.checkpoint("source index"),
                    &progress,
                )
                .map_err(stage)?,
            None => None,
        };
        if let Some(indexed) = indexed {
            candidates.extend(indexed.paths);
            candidates.insert(PathBuf::from("Configuration.xml"));
            candidates.insert(descriptor);
            candidates.extend(reads.enumerate_tree(&payload).map_err(stage)?);
            for input in indexed.unobserved {
                match input {
                    unica_workspace::read::UnobservedInput::File(path) => {
                        candidates.insert(path);
                    }
                    unica_workspace::read::UnobservedInput::Directory(path) => {
                        candidates.extend(reads.enumerate_tree(&path).map_err(stage)?)
                    }
                }
            }
        } else {
            candidates.extend(reads.enumerate_tree(Path::new("")).map_err(stage)?);
        }
    }
    let package_path = |path: &Path| {
        layout.tag == "XDTOPackage"
            && path
                .iter()
                .next()
                .is_some_and(|directory| directory.eq_ignore_ascii_case("XDTOPackages"))
            && path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("Package.bin"))
    };
    let paths: Vec<_> = candidates
        .into_iter()
        .filter(|path| {
            path != Path::new("ConfigDumpInfo.xml")
                && (package_path(path)
                    || path.extension().is_some_and(|extension| {
                        extension.eq_ignore_ascii_case("xml")
                            || extension.eq_ignore_ascii_case("bsl")
                    }))
        })
        .collect();
    let mut matches = std::collections::BTreeMap::<_, Vec<_>>::new();
    let mut collect = |path: &Path, bytes: &[u8]| -> Result<(), ApplyPlanError> {
        reads.checkpoint("reference file").map_err(stage)?;
        let area = ReferenceSearchArea::of_source(path);
        if let Some(rows) = query
            .package_references(binding.source_set_name(), path, bytes)
            .map_err(|message| ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message))?
        {
            matches.entry(area).or_default().extend(rows);
            return Ok(());
        }
        if package_path(path) {
            return Ok(());
        }
        let text = std::str::from_utf8(bytes).map_err(|error| {
            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, error.to_string())
        })?;
        let rows = query
            .references(
                binding.source_set_name(),
                path,
                text.trim_start_matches('\u{feff}'),
                |relative| read(relative).map_err(|error| error.to_string()),
            )
            .map_err(|message| ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message))?;
        matches.entry(area).or_default().extend(rows);
        Ok(())
    };
    if let Some(snapshot) = &snapshot {
        let mut failure = None;
        let streamed = snapshot.read_blobs(&paths, cancellation, deadline, |path, bytes| {
            collect(path, bytes).map_err(|error| {
                failure = Some(error);
                io::Error::other("Git reference matching stopped")
            })
        });
        if let Some(error) = failure {
            return Err(error);
        }
        streamed.map_err(|error| stage(read_error(error)))?;
    } else {
        for path in paths {
            reads.checkpoint("reference file").map_err(stage)?;
            collect(
                &path,
                &read(&path).map_err(|error| stage(read_error(error)))?,
            )?;
        }
    }
    reads
        .root
        .validate_named_identity()
        .map_err(|error| stage(read_error(error)))?;
    let mut result = Vec::new();
    for (area, matches) in matches {
        let area = match area {
            ReferenceSearchArea::Properties => "properties",
            ReferenceSearchArea::Forms => "forms",
            ReferenceSearchArea::Templates => "templates",
            ReferenceSearchArea::Help => "help",
            ReferenceSearchArea::Aggregates => "aggregates",
            ReferenceSearchArea::AdditionalIndexes => "additional_indexes",
            ReferenceSearchArea::Modules => "modules",
            ReferenceSearchArea::RouteMaps => "route_maps",
        };
        for matched in matches {
            let row = match matched {
                MetaRemoveReference::Metadata { at, property } => {
                    serde_json::json!({"at": at, "property":property, "area":area})
                }
                MetaRemoveReference::Code { at, line } => {
                    let mut row = serde_json::json!({"at": at, "line":line, "area":area});
                    if area == "modules"
                        && QualifiedAddress::parse(&at).is_ok_and(|address| {
                            address
                                .segments()
                                .last()
                                .is_some_and(|segment| segment.kind().as_str() == "Module")
                        })
                    {
                        row["kind"] = serde_json::json!("Module");
                    }
                    row
                }
            };
            result.push(row);
        }
    }
    Ok(result)
}

struct ReferenceReads<'a> {
    root: Arc<SourceDirectory>,
    cancellation: &'a CancellationToken,
    deadline: ProviderDeadline,
}
fn read_error(error: io::Error) -> ApplyStagingError {
    ApplyStagingError::new(
        ApplyStagingErrorKind::ContainmentIdentity,
        error.to_string(),
    )
}

impl ReferenceReads<'_> {
    fn names(&self, directory: &SourceDirectory) -> Result<Vec<OsString>, ApplyStagingError> {
        let result = directory.read_immediate_names_with_limit(None, || {
            self.checkpoint("enumerate").map_err(io::Error::other)
        });
        self.checkpoint("enumerate")?;
        result.map_err(read_error)
    }

    fn directory(&self, relative: &Path) -> Result<Option<SourceDirectory>, ApplyStagingError> {
        let mut directory = self.root.as_ref().clone();
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(ApplyStagingError::new(
                    ApplyStagingErrorKind::ContainmentIdentity,
                    "expected a relative source path",
                ));
            };
            match directory.retain_immediate_child_nofollow(name) {
                Ok(SourceEntry::Directory(child)) => directory = child,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(read_error(error)),
                Ok(_) => {
                    return Err(ApplyStagingError::new(
                        ApplyStagingErrorKind::ContainmentIdentity,
                        "expected a retained source directory",
                    ));
                }
            }
        }
        Ok(Some(directory))
    }
    fn checkpoint(&self, _phase: &str) -> Result<(), ApplyStagingError> {
        if self.cancellation.is_cancelled() {
            return Err(ApplyStagingError::new(
                ApplyStagingErrorKind::Cancelled,
                "reference search cancelled",
            ));
        }
        if self.deadline.is_elapsed() {
            return Err(ApplyStagingError::new(
                ApplyStagingErrorKind::Deadline,
                "reference search deadline elapsed",
            ));
        }
        Ok(())
    }
    fn enumerate_tree(&self, path: &Path) -> Result<Vec<PathBuf>, ApplyStagingError> {
        self.enumerate_tree_with_root_absence(path)
            .map(|(paths, _)| paths)
    }
    fn enumerate_tree_with_root_absence(
        &self,
        path: &Path,
    ) -> Result<(Vec<PathBuf>, bool), ApplyStagingError> {
        if path.as_os_str().is_empty() {
            self.cancellation.publish_task_progress(serde_json::json!({
                "phase": {"id": "scan_source_tree"},
            }));
        }
        let Some(directory) = self.directory(path)? else {
            return Ok((Vec::new(), true));
        };
        let mut files = Vec::new();
        let mut pending = vec![(path.to_path_buf(), directory)];
        while let Some((relative, directory)) = pending.pop() {
            for name in self.names(&directory)? {
                self.checkpoint("enumerate")?;
                if name == ".git" {
                    continue;
                }
                match directory
                    .retain_immediate_child_nofollow(&name)
                    .map_err(read_error)?
                {
                    SourceEntry::Directory(child) => pending.push((relative.join(name), child)),
                    SourceEntry::RegularFile(_) => files.push(relative.join(name)),
                    SourceEntry::ReparsePoint | SourceEntry::Unsupported => {}
                }
            }
        }
        files.sort_unstable();
        Ok((files, false))
    }
}

#[cfg(test)]
mod tests {
    use super::super::v13_large_configuration::RegistrationCache;
    use super::*;
    use unica_source_contract::workspace::WorkspaceContext;
    use unica_source_contract::{SourceFormat, SourceProfile, SourceSetKind};
    use unica_workspace::actor::{WorkspaceIdentity, WorkspaceSourceSetInput};

    #[test]
    fn warm_search_reads_only_changed_candidates_after_save() {
        if !unica_workspace::read::ObservedSourceTree::is_available() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap();
        let root = workspace.join("source");
        std::fs::create_dir_all(root.join("Catalogs")).unwrap();
        std::fs::write(root.join("Configuration.xml"), r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Fixture</Name></Properties><ChildObjects><Catalog>Items</Catalog></ChildObjects></Configuration></MetaDataObject>"#).unwrap();
        std::fs::write(root.join("Catalogs/Items.xml"), r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Catalog uuid="11111111-1111-4111-8111-111111111111"><Properties><Name>Items</Name></Properties></Catalog></MetaDataObject>"#).unwrap();
        for index in 0..20 {
            let dir = root.join(format!("CommonModules/Unrelated{index}/Ext"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("Module.bsl"), "Other = Catalogs.Other.EmptyRef();").unwrap();
        }
        let dir = root.join("CommonModules/Calls/Ext");
        std::fs::create_dir_all(&dir).unwrap();
        let module = dir.join("Module.bsl");
        std::fs::write(&module, "Old = Catalogs.Items.EmptyRef();").unwrap();
        let context = WorkspaceContext {
            cwd: workspace.clone(),
            cache_root: workspace.join(".build/unica"),
            workspace_root: workspace,
            workspace_epoch: 1,
        };
        let identity = WorkspaceIdentity::new(
            &context,
            [WorkspaceSourceSetInput::new(
                "main",
                &root,
                SourceSetKind::Configuration,
                SourceFormat::PlatformXml,
                SourceProfile::platform_xml_8_3_27_format_2_20(),
            )],
            "metadata-reference-query-fixture",
        )
        .unwrap();
        let actor = crate::infrastructure::source_workspace::new_actor(identity, context).unwrap();
        let binding = actor.bind_provider_root("main", &root).unwrap();
        let target = QualifiedAddress::parse("main:Catalog.Items").unwrap();
        let run = |cache, token| {
            search(
                &binding,
                cache,
                &target,
                token,
                ProviderDeadline::no_deadline(),
            )
            .unwrap()
        };
        let cache = RegistrationCache::default();
        let cold = CancellationToken::new().with_task_progress();
        let first = run(&cache, &cold);
        assert_eq!(first[0]["line"], 1);
        let (_, capture) = cold.task_progress().unwrap();
        assert_eq!(capture["phase"]["id"], "reconcile_references");
        assert!(
            capture["count"]["total"].as_u64().unwrap() >= 20,
            "{capture:#}"
        );

        std::fs::write(
            &module,
            "Other = Catalogs.Other.EmptyRef();\nHit = Type(\"CatalogRef.It\" + \"ems\");",
        )
        .unwrap();
        let warm = CancellationToken::new().with_task_progress();
        let started = std::time::Instant::now();
        let after = run(&cache, &warm);
        assert!(started.elapsed() <= std::time::Duration::from_secs(3));
        assert_eq!(
            after,
            [serde_json::json!({"at":"main:CommonModule.Calls","line":2,"area":"modules"})]
        );
        let (_, progress) = warm.task_progress().unwrap();
        assert_eq!(progress["phase"]["id"], "reconcile_references");
        assert_eq!(progress["count"]["total"], 1, "{progress:#}");

        let lost = CancellationToken::new().with_task_progress();
        assert_eq!(run(&RegistrationCache::default(), &lost), after);
        let (_, capture) = lost.task_progress().unwrap();
        assert_eq!(capture["phase"]["id"], "reconcile_references");
        assert!(
            capture["count"]["total"].as_u64().unwrap() >= 20,
            "{capture:#}"
        );
    }
}
