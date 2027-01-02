//! Сопоставление диагностик с узлами и модулями.

use super::*;
use std::path::{Path, PathBuf};
use unica_diagnostics::model::DiagnosticModuleScope;
use unica_source_contract::read::SourceEntry;
use unica_source_designer::module_layout::{
    external_module_metadata_address, logical_module_from_metadata, platform_xml_module_identity,
};

// resource-limit: check.diagnostic-neighbor-entries
// class: corpus
// unit: count
// scope: request
// value: 4096
// resource: Записи каталогов, перечисляемые для уточнения ошибки выхода анализатора.
// status: unproven
// origin: #3799
// problem: После выхода анализатора с ошибкой повторный обход крупного проекта откладывает отказ.
// on-reach: остаётся исходный отказ анализатора.
// evidence: В синтетической конфигурации для #3799 10 записей, в выгрузке all_kinds 2.20 — 248.
pub(super) const DIAGNOSTIC_NEIGHBOR_ENTRY_LIMIT: usize = 4096;

// resource-limit: check.diagnostic-neighbor-bytes
// class: corpus
// unit: bytes
// scope: request
// value: 16777216
// resource: Суммарный объём BSL-файлов, прочитанных для уточнения ошибки выхода анализатора.
// status: unproven
// origin: #3799
// problem: Второе чтение всего BSL корпуса после ошибки откладывает отказ и требует дополнительной памяти.
// on-reach: остаётся исходный отказ анализатора.
// evidence: В корпусе #3799 183 байта BSL, в выгрузке all_kinds 2.20 — 17 522 байта. Предел временный.
pub(super) const DIAGNOSTIC_NEIGHBOR_BYTE_LIMIT: usize = 16 * 1024 * 1024;

impl<'a> LogicalViewReadAuthority<'a> {
    pub fn diagnostic_mapping(
        &self,
        at: &QualifiedAddress,
        workspace: &unica_source_contract::workspace::WorkspaceContext,
    ) -> Result<crate::infrastructure::diagnostics::CanonicalDiagnosticMapping, ViewError> {
        use unica_address::source_target::TargetKind;
        let admitted = self.snapshot(at)?;
        let canonical = self.canonical_address(at, &admitted)?;
        let capability = self
            .profile
            .module_prefix_capability(&canonical)
            .ok_or_else(|| {
                ViewError::new(
                    RefusalCode::BadValue,
                    "BSL diagnostics requires a module or its body",
                )
            })?;
        let (module_at, _) = shared_module_prefix(&canonical, self.profile, capability)
            .map_err(|error| ViewError::new(RefusalCode::BadValue, error))?;
        // A logical read proves the module capability and its owner. Analysis
        // also needs the source file itself, as does resolving its location.
        self.read_exact(&module_at, &admitted)?;
        let target = module_source_address(&module_at, capability)?;
        let relative = self.existing_export_path(&module_at, None)?;
        let context = self.diagnostic_context(workspace, Some(target), TargetKind::Module);
        crate::infrastructure::diagnostics::CanonicalDiagnosticMapping::from_proven_module(
            context,
            relative.into(),
        )
        .map_err(|error| ViewError::detailed(RefusalDetail::SourceUnreadable, error))
    }

    /// Prove a damaged analyzer input without interpreting its process output.
    /// The caller has already established that the analyzer exited.
    pub fn unreadable_diagnostic_neighbor(
        &self,
        checked: &QualifiedAddress,
        scope: &DiagnosticModuleScope,
    ) -> Result<Option<QualifiedAddress>, ViewError> {
        self.read_checkpoint()?;
        let root = self.read.retained_root();
        let Ok(checked_path) = scope.module_path.strip_prefix(root.path()) else {
            return Ok(None);
        };
        if scope.source_set != self.read.source_set()
            || scope.source_root != root.path()
            || !unica_adapter_bsl_analyzer::filters::cli_source_uses_default_scope(root.path())
        {
            return Ok(None);
        }
        let Ok(admitted) = self.snapshot(checked) else {
            self.read_checkpoint()?;
            return Ok(None);
        };

        let mut pending = vec![PathBuf::new()];
        let mut entries_left = DIAGNOSTIC_NEIGHBOR_ENTRY_LIMIT;
        let mut bytes_left = DIAGNOSTIC_NEIGHBOR_BYTE_LIMIT;
        while let Some(relative) = pending.pop() {
            self.read_checkpoint()?;
            if entries_left == 0 || bytes_left == 0 {
                return Ok(None);
            }
            let Ok(directory) = relative
                .components()
                .try_fold(root.clone(), |parent, part| {
                    parent.retain_directory_child(part.as_os_str())
                })
            else {
                continue;
            };
            let Ok(names) = directory.read_immediate_names_bounded(entries_left, || {
                self.read_checkpoint()
                    .map_err(|error| std::io::Error::other(error.to_string()))
            }) else {
                self.read_checkpoint()?;
                return Ok(None);
            };
            entries_left -= names.len();
            for name in names {
                self.read_checkpoint()?;
                let path = relative.join(&name);
                match directory.retain_immediate_child_nofollow(&name) {
                    Ok(SourceEntry::Directory(child))
                        if !matches!(name.to_str(), Some(".git" | ".build"))
                            && child
                                .relative_file_stamp(Path::new("Configuration.xml"))
                                .is_ok_and(|stamp| stamp.is_none()) =>
                    {
                        pending.push(path);
                    }
                    Ok(SourceEntry::RegularFile(file))
                        if path != checked_path
                            && path.extension().is_some_and(|ext| ext == "bsl") =>
                    {
                        let Ok(metadata) =
                            file.try_clone_file().and_then(|reader| reader.metadata())
                        else {
                            continue;
                        };
                        if metadata.len() > bytes_left as u64 {
                            return Ok(None);
                        }
                        let Ok(bytes) = file.read_bounded(bytes_left) else {
                            return Ok(None);
                        };
                        bytes_left -= bytes.len();
                        if std::str::from_utf8(&bytes).is_err()
                            && file.validate_named_identity().is_ok()
                        {
                            if let Some(address) =
                                self.diagnostic_neighbor_address(&path, &admitted)
                            {
                                self.read_checkpoint()?;
                                return Ok(root
                                    .validate_named_identity()
                                    .is_ok()
                                    .then_some(address));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        self.read_checkpoint()?;
        Ok(None)
    }

    fn diagnostic_neighbor_address(
        &self,
        path: &Path,
        admitted: &ViewSourceSnapshot,
    ) -> Option<QualifiedAddress> {
        let metadata = match self.read.source_set_kind() {
            kind @ (SourceSetKind::ExternalProcessor | SourceSetKind::ExternalReport) => {
                external_module_metadata_address(path, kind)?
            }
            SourceSetKind::Configuration | SourceSetKind::Extension => {
                platform_xml_module_identity(path).ok()?.address.to_string()
            }
        };
        let logical = logical_module_from_metadata(&metadata)?;
        let address =
            QualifiedAddress::parse(&format!("{}:{logical}", self.read.source_set())).ok()?;
        let capability = self.profile.module_prefix_capability(&address)?;
        self.verify_module_owner(&address, capability, admitted)
            .ok()?;
        let exported = self.existing_export_path(&address, None).ok()?;
        (Path::new(&exported) == path).then_some(address)
    }

    /// Mapping of a metadata object or the configuration root, proved by the
    /// same typed read as `view`. Findings on its own elements keep their
    /// metadata focus; separately addressable children stay their own targets.
    pub fn diagnostic_node_mapping(
        &self,
        at: &QualifiedAddress,
        workspace: &unica_source_contract::workspace::WorkspaceContext,
    ) -> Result<crate::infrastructure::diagnostics::CanonicalDiagnosticMapping, ViewError> {
        use unica_address::source_target::TargetKind;
        let admitted = self.snapshot(at)?;
        let canonical = self.canonical_address(at, &admitted)?;
        let route = route_logical_address(&canonical, self.profile)
            .map_err(|error| ViewError::new(RefusalCode::NotFound, error.to_string()))?;
        let (target, kind) = match (route.reader(), canonical.segments()) {
            (LogicalReader::Configuration, [_]) => (None, TargetKind::SourceRoot),
            // Объект любого вида, включая общий модуль, чей маршрут ведёт в
            // читатель модулей: целью остаётся сам объект.
            (_, [owner]) if owner.name().is_some() => (
                Some(
                    MetadataAddress::parse_logical(&format!(
                            "{}.{}",
                            owner.kind().as_str(),
                            owner.name().unwrap_or_default()
                        ),
                    )
                    .map_err(|error| ViewError::new(RefusalCode::BadValue, error.to_string()))?,
                ),
                TargetKind::MetadataObject,
            ),
            _ => {
                return Err(ViewError::new(
                    RefusalCode::BadValue,
                    "provider diagnostics requires a module, a metadata object or the configuration root",
                ))
            }
        };
        self.read_exact(&canonical, &admitted)?;
        crate::infrastructure::diagnostics::CanonicalDiagnosticMapping::from_proven_node(
            self.diagnostic_context(workspace, target, kind),
        )
        .map_err(|error| ViewError::detailed(RefusalDetail::SourceUnreadable, error))
    }

    pub(super) fn diagnostic_context(
        &self,
        workspace: &unica_source_contract::workspace::WorkspaceContext,
        metadata_path: Option<MetadataAddress>,
        target_kind: unica_address::source_target::TargetKind,
    ) -> unica_diagnostics::model::DiagnosticContext {
        use unica_address::source_target::ResolvedTarget;
        use unica_diagnostics::model::DiagnosticContext;
        use unica_source_contract::workspace::ResolvedSourceRoot;
        use unica_source_contract::{ProjectSourceSet, SourceFormat, SourceSetState};
        let source_set = self.read.source_set().to_owned();
        DiagnosticContext::new(
            workspace.clone(),
            ProjectSourceSet {
                name: source_set.clone(),
                kind: self.read.source_set_kind(),
                path: self.read.root_path().to_string_lossy().into_owned(),
                source_format: SourceFormat::PlatformXml,
                source_state: SourceSetState::Supported,
                format_evidence: Vec::new(),
                format_probe_error: None,
            },
            ResolvedSourceRoot {
                source_set: Some(source_set.clone()),
                path: self.read.root_path().to_path_buf(),
            },
            ResolvedTarget {
                source_set,
                metadata_path,
                target_kind,
            },
        )
    }
}
