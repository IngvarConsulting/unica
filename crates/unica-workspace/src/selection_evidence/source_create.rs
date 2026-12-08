use super::*;
use crate::actor::{ApplyAdmissionError, ProviderRootBinding};
use unica_source_contract::proposal::{
    ApplyStagingError, ApplyStagingErrorKind, StagedApplyChange, StagedFileState,
};

/// Issued only for an explicitly declared directory observed empty at admission.
/// The preview adds its closed tree of new files before the transaction is saved.
pub(super) struct SourceCreateEvidence {
    selected: String,
    root: PathBuf,
    tree: BTreeMap<OsString, PlannedEntry>,
}

enum PlannedEntry {
    Directory(BTreeMap<OsString, PlannedEntry>),
    File(Vec<u8>),
}

enum CreateTarget {
    Unavailable(&'static str),
    Empty {
        create: SourceCreateEvidence,
        local: RetainedPathObservation,
    },
}

impl RetainedSourceSelectionEvidence {
    /// Test the same destination facts as a create admission without acquiring a writer.
    pub fn can_create_source(
        &self,
        binding: &ProviderRootBinding,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<bool, SourceSelectionEvidenceError> {
        Ok(matches!(
            self.observe_create_target(binding, deadline, cancellation)?,
            CreateTarget::Empty { .. }
        ))
    }

    pub(crate) fn retain_empty_source(
        &mut self,
        binding: &ProviderRootBinding,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), ApplyAdmissionError> {
        match self
            .observe_create_target(binding, deadline, cancellation)
            .map_err(|error| {
                if error.kind() == SourceSelectionEvidenceErrorKind::Changed {
                    ApplyAdmissionError::InvalidState(error.to_string())
                } else {
                    ApplyAdmissionError::Other(error.to_string())
                }
            })? {
            CreateTarget::Unavailable(reason) => {
                Err(ApplyAdmissionError::InvalidState(reason.into()))
            }
            CreateTarget::Empty { create, local } => {
                self.memberships.insert(create.root.clone(), Vec::new());
                self.paths
                    .insert(PathBuf::from("v8project.local.yaml"), local);
                self.source_create = Some(create);
                Ok(())
            }
        }
    }

    fn observe_create_target(
        &self,
        binding: &ProviderRootBinding,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<CreateTarget, SourceSelectionEvidenceError> {
        self.validate_complete_pass(None, deadline, cancellation)?;
        let semantic = &self.admitted_semantic;
        let mut selected = semantic
            .source_sets
            .iter()
            .filter(|set| set.name == binding.source_set_name());
        let Some(row) = selected.next() else {
            return Ok(CreateTarget::Unavailable(
                "source creation requires a declared source set",
            ));
        };
        if selected.next().is_some()
            || !semantic.config_present
            || !semantic
                .configured_format_raw
                .as_deref()
                .is_some_and(|format| format.eq_ignore_ascii_case("DESIGNER"))
            || row.source_state != SourceSetState::Declared
            || row.source_format != SourceFormat::PlatformXml
            || row.format_probe_error.is_some()
            || row.kind != binding.source_kind()
        {
            return Ok(CreateTarget::Unavailable(
                "source creation requires one declared DESIGNER source set",
            ));
        }
        let Some((root, retained)) = self.separate_source_root(
            row,
            binding.source_root(),
            binding.retained_root().identity(),
        )?
        else {
            return Ok(CreateTarget::Unavailable(
                "source creation requires a separate declared directory",
            ));
        };
        // Each observation reads the local settings through the retained workspace handle.
        let local_path = Path::new("v8project.local.yaml");
        let mut checkpoint =
            || selection_checkpoint(deadline, cancellation).map_err(|error| error.to_string());
        let mut observe =
            || -> Result<Option<RetainedSelectionPass>, SourceSelectionEvidenceError> {
                selection_checkpoint(deadline, cancellation)?;
                match retained.read_immediate_names_bounded(0, || Ok(())) {
                    Ok(_) => {}
                    Err(error) if error.kind() == ErrorKind::FileTooLarge => return Ok(None),
                    Err(error) => {
                        return Err(SourceSelectionEvidenceError::provider(error.to_string()))
                    }
                }
                let mut pass = RetainedSelectionPass::new(self.workspace.clone())
                    .map_err(SourceSelectionEvidenceError::provider)?;
                let settings = pass
                    .observe_regular_unbounded(local_path, &mut checkpoint)
                    .map_err(|error| {
                        selection_checkpoint(deadline, cancellation)
                            .err()
                            .unwrap_or_else(|| SourceSelectionEvidenceError::provider(error))
                    })?;
                Ok(matches!(
                    settings,
                    SelectionRegularObservation::Exact(_) | SelectionRegularObservation::Absent
                )
                .then_some(pass))
            };
        let Some(first) = observe()? else {
            return Ok(CreateTarget::Unavailable(
                "source creation requires an empty directory and regular or absent local settings",
            ));
        };
        self.validate_complete_pass(None, deadline, cancellation)?;
        let Some(mut second) = observe()? else {
            return Err(SourceSelectionEvidenceError::changed(
                "source creation inputs changed during admission",
            ));
        };
        if !first
            .into_snapshot()
            .matches_pass_checkpointed(&second, &mut checkpoint)
            .map_err(SourceSelectionEvidenceError::provider)?
        {
            return Err(SourceSelectionEvidenceError::changed(
                "local project settings changed during admission",
            ));
        }
        retained
            .validate_named_identity()
            .map_err(changed_identity)?;
        let local = second.paths.remove(local_path).ok_or_else(|| {
            SourceSelectionEvidenceError::provider("local project settings were not observed")
        })?;
        Ok(CreateTarget::Empty {
            create: SourceCreateEvidence {
                selected: row.name.clone(),
                root,
                tree: BTreeMap::new(),
            },
            local,
        })
    }

    pub fn can_update_extension_source(
        &self,
        binding: &ProviderRootBinding,
    ) -> Result<bool, SourceSelectionEvidenceError> {
        self.extension_update_root(
            binding.source_set_name(),
            binding.source_root(),
            binding.retained_root().identity(),
        )
        .map(|root| root.is_some())
    }

    pub(crate) fn extension_update_root(
        &self,
        name: &str,
        source_root: &Path,
        identity: FileIdentity,
    ) -> Result<Option<PathBuf>, SourceSelectionEvidenceError> {
        let semantic = &self.admitted_semantic;
        let mut selected = semantic.source_sets.iter().filter(|set| set.name == name);
        let Some(row) = selected.next() else {
            return Ok(None);
        };
        if selected.next().is_some()
            || !semantic.config_present
            || row.kind != SourceSetKind::Extension
            || row.source_state != SourceSetState::Supported
            || row.source_format != SourceFormat::PlatformXml
            || row.format_probe_error.is_some()
        {
            return Ok(None);
        }
        self.separate_source_root(row, source_root, identity)
            .map(|separate| separate.map(|(path, _)| path))
    }

    pub(crate) fn extension_update_input_outside_root(
        &self,
        directory: &RetainedDirectoryCapability,
        relative: &Path,
    ) -> Result<bool, SourceSelectionEvidenceError> {
        let parent = relative.parent().ok_or_else(|| {
            SourceSelectionEvidenceError::provider("expected a workspace-relative CFE input")
        })?;
        let mut retained = self.workspace.clone();
        let components =
            normal_components(parent).map_err(SourceSelectionEvidenceError::provider)?;
        for name in components {
            retained = match retained.retain_immediate_child_nofollow(&name) {
                Ok(RetainedChildCapability::Directory(child)) => child,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(true),
                Ok(_) | Err(_) => {
                    return Err(SourceSelectionEvidenceError::changed(
                        "CFE input parent must be an ordinary workspace directory",
                    ));
                }
            };
            if retained.identity() == directory.identity() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn separate_source_root(
        &self,
        row: &CompleteSourceSetSelection,
        source_root: &Path,
        identity: FileIdentity,
    ) -> Result<Option<(PathBuf, &RetainedDirectoryCapability)>, SourceSelectionEvidenceError> {
        let root = source_root
            .strip_prefix(self.workspace.path())
            .map_err(|_| {
                SourceSelectionEvidenceError::changed("source target is outside its workspace")
            })?
            .to_path_buf();
        let retained = self.directories.get(&root).ok_or_else(|| {
            SourceSelectionEvidenceError::changed("declared source directory was not retained")
        })?;
        if identity != retained.identity() {
            return Err(SourceSelectionEvidenceError::changed(
                "declared source directory identity changed",
            ));
        }
        if root.as_os_str().is_empty()
            || self.workspace.path().join(&row.path) != source_root
            || self
                .admitted_semantic
                .source_sets
                .iter()
                .filter(|set| set.name != row.name)
                .any(|set| {
                    let peer = Path::new(&set.path);
                    self.source_contains_route(&root, peer)
                        || self.source_contains_route(peer, &root)
                })
        {
            return Ok(None);
        }
        Ok(Some((root, retained)))
    }

    fn source_contains_route(&self, parent: &Path, route: &Path) -> bool {
        // Discovery retains the physical prefixes of unsupported source sets as well.
        // Equal identities catch two spellings even on a case-insensitive volume.
        route.starts_with(parent)
            || self.source_root_identity(parent).is_some_and(|id| {
                route
                    .ancestors()
                    .any(|ancestor| self.source_root_identity(ancestor) == Some(id))
            })
    }

    pub(crate) fn bind_create_postimages(
        &mut self,
        changes: &mut [StagedApplyChange],
    ) -> Result<(), ApplyStagingError> {
        let Some(create) = &mut self.source_create else {
            return Ok(());
        };
        let invalid = || {
            ApplyStagingError::new(
                ApplyStagingErrorKind::Invariant,
                "source creation requires a nonempty plan of new regular files",
            )
        };
        if changes.is_empty() {
            return Err(invalid());
        }
        for change in changes {
            let (StagedFileState::Absent, StagedFileState::Bytes(bytes)) =
                (&change.original, &mut change.current)
            else {
                return Err(invalid());
            };
            let path = normal_components(&change.relative_path).map_err(|_| invalid())?;
            let (file, parents) = path.split_last().ok_or_else(invalid)?;
            let mut dir = &mut create.tree;
            for part in parents {
                let PlannedEntry::Directory(children) = dir
                    .entry(part.clone())
                    .or_insert_with(|| PlannedEntry::Directory(BTreeMap::new()))
                else {
                    return Err(invalid());
                };
                dir = children;
            }
            if dir
                .insert(file.clone(), PlannedEntry::File(std::mem::take(bytes)))
                .is_some()
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    pub(super) fn validate_created_source(
        &self,
        create: &SourceCreateEvidence,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), SourceSelectionEvidenceError> {
        if create.tree.is_empty() {
            return Err(SourceSelectionEvidenceError::changed(
                "missing source creation postimages",
            ));
        }
        let root = &self.directories[&create.root];
        let check = || {
            self.validate_retained_pass(None, Some(&create.root), None, deadline, cancellation)?;
            validate_created_tree(root, &create.tree, deadline, cancellation)?;
            let mut checkpoint =
                || selection_checkpoint(deadline, cancellation).map_err(|error| error.to_string());
            let (map, _) = discover_source_map_pass(
                self.workspace.clone(),
                self.discovery.as_ref(),
                &mut checkpoint,
            )
            .map_err(SourceSelectionEvidenceError::provider)?;
            let mut observed =
                CompleteProjectSourceSelection::from_map(&map, self.workspace.path());
            let selected = observed
                .source_sets
                .iter_mut()
                .find(|set| set.name == create.selected)
                .ok_or_else(|| {
                    SourceSelectionEvidenceError::changed("created source set disappeared")
                })?;
            if selected.source_state != SourceSetState::Supported
                || selected.format_probe_error.is_some()
            {
                return Err(SourceSelectionEvidenceError::changed(
                    "created files did not establish a supported source set",
                ));
            }
            // Format evidence and its resulting state are the only facts that may change.
            let admitted = self
                .admitted_semantic
                .source_sets
                .iter()
                .find(|set| set.name == create.selected)
                .expect("admission retained the declared row");
            selected.source_state = admitted.source_state;
            selected
                .format_evidence
                .clone_from(&admitted.format_evidence);
            if !self
                .admitted_semantic
                .matches_checkpointed(&observed, &mut checkpoint)
                .map_err(SourceSelectionEvidenceError::provider)?
            {
                return Err(SourceSelectionEvidenceError::changed(
                    "source map changed outside the declared source creation",
                ));
            }
            Ok(())
        };
        check()?;
        check()
    }
}

fn validate_created_tree(
    root: &RetainedDirectoryCapability,
    expected: &BTreeMap<OsString, PlannedEntry>,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<(), SourceSelectionEvidenceError> {
    let mut pending = vec![(root.clone(), expected)];
    while let Some((directory, entries)) = pending.pop() {
        let members = entries
            .iter()
            .map(|(name, entry)| SelectionMember {
                name: name.clone(),
                kind: match entry {
                    PlannedEntry::Directory(_) => SelectionMemberKind::Directory,
                    PlannedEntry::File(_) => SelectionMemberKind::RegularFile,
                },
            })
            .collect::<Vec<_>>();
        validate_membership(&directory, &members, None, deadline, cancellation)?;
        for (name, entry) in entries {
            selection_checkpoint(deadline, cancellation)?;
            let child = directory
                .retain_immediate_child_nofollow(name)
                .map_err(changed_identity)?;
            match (entry, child) {
                (PlannedEntry::File(bytes), RetainedChildCapability::RegularFile(file)) => {
                    validate_regular_bytes(&file, bytes, deadline, cancellation)?;
                    file.validate_named_identity_relative()
                        .map_err(changed_identity)?;
                }
                (PlannedEntry::Directory(children), RetainedChildCapability::Directory(child)) => {
                    pending.push((child, children))
                }
                _ => {
                    return Err(SourceSelectionEvidenceError::changed(
                        "source creation member changed kind",
                    ))
                }
            }
        }
        directory
            .validate_named_identity()
            .map_err(changed_identity)?;
    }
    Ok(())
}
