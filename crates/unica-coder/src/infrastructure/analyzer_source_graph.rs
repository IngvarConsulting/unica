//! Build the diagnostics view of the declared source graph.

use super::source_workspace::discover_project_source_admission;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use unica_analysis_services::backend::{
    BslDiagnosticExtension, BslDiagnosticExternal, BslDiagnosticModel,
};
use unica_source_contract::read::{FileIdentity, SourceDirectory, SourceEntry};
use unica_source_contract::workspace::WorkspaceContext;
use unica_source_contract::{ProjectSourceSet, SourceFormat, SourceSetKind, SourceSetState};
use unica_workspace::paths::{normalize_path_identity, path_starts_with_host_root, same_host_path};
use unica_workspace::selection_evidence::ResolvedProjectSourceAdmission;

// The pinned CLI only searches two levels below the source directory.
const CONFIGURATION_DISCOVERY_DEPTH: usize = 2;
const CONFIGURATION_PROBE_ENTRIES: usize = 4096;
const EXTERNAL_DESCRIPTOR_SCAN_BYTES: usize = 1024 * 1024;

pub(crate) fn resolve(
    context: &WorkspaceContext,
    source_root: &Path,
    allow_standalone_external: bool,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Option<BslDiagnosticModel>, String> {
    let workspace = normalize_path_identity(&context.workspace_root)?;
    let selected = normalize_path_identity(source_root)?;
    let admission = discover_project_source_admission(&workspace, checkpoint)?;
    let map = admission.map();
    if !path_starts_with_host_root(&selected, &workspace) {
        return Err(invalid_graph(
            "the selected diagnostic root is outside the workspace",
        ));
    }
    let mut selected_sets = map.source_sets.iter().filter(|set| {
        closed_relative_path(&set.path)
            .is_ok_and(|path| same_host_path(&workspace.join(path), &selected))
    });
    let Some(selected_set) = selected_sets.next() else {
        return Ok(None);
    };
    if selected_sets.next().is_some() {
        return Err(invalid_graph(
            "the selected diagnostic root belongs to several sets",
        ));
    }
    if selected_set.kind == SourceSetKind::Configuration {
        return Ok(None);
    }
    let mut sets = BTreeMap::new();
    for set in &map.source_sets {
        if sets.insert(set.name.as_str(), set).is_some() {
            return Err(invalid_graph("declared source-set names are not unique"));
        }
    }
    let declarations = map
        .declared_dependencies
        .iter()
        .map(|(name, dependencies)| (name.as_str(), dependencies.as_deref()))
        .collect();
    let mut graph = DiagnosticGraph {
        admission: &admission,
        workspace: &workspace,
        sets,
        declarations,
        visiting: BTreeSet::new(),
        extensions: BTreeMap::new(),
        bases: BTreeMap::new(),
    };
    if matches!(
        selected_set.kind,
        SourceSetKind::ExternalProcessor | SourceSetKind::ExternalReport
    ) {
        return graph.external_model(selected_set, allow_standalone_external, checkpoint);
    }
    graph.visit(selected_set)?;
    if graph.bases.is_empty() {
        let mut bases = map
            .source_sets
            .iter()
            .filter(|set| set.kind == SourceSetKind::Configuration);
        match (bases.next(), bases.next()) {
            (Some(base), None) => {
                graph.bases.insert(&base.name, graph.root(base)?);
            }
            (None, _) if graph.extensions.len() == 1 => return Ok(None),
            (None, _) => {
                return Err(invalid_graph(
                    "extension dependencies have no base configuration",
                ))
            }
            _ => {
                return Err(invalid_graph(
                    "extension must select one base configuration through dependsOn",
                ))
            }
        }
    }
    if graph.bases.len() != 1 {
        return Err(invalid_graph(
            "extension dependencies reach several base configurations",
        ));
    }
    let (configuration, configuration_identity) = graph
        .bases
        .into_values()
        .next()
        .expect("one base was checked");
    let extensions = graph.extensions.into_values().collect::<Vec<_>>();
    let mut roots = BTreeSet::from([configuration_identity]);
    let mut names = BTreeSet::new();
    if extensions
        .iter()
        .any(|set| !names.insert(set.name.to_lowercase()) || !roots.insert(set.identity))
    {
        return Err(invalid_graph(
            "diagnostic roots must be physically distinct",
        ));
    }
    Ok(Some(BslDiagnosticModel {
        configuration: Some((configuration, configuration_identity)),
        extensions,
        external: None,
    }))
}

struct DiagnosticGraph<'a> {
    admission: &'a ResolvedProjectSourceAdmission,
    workspace: &'a Path,
    sets: BTreeMap<&'a str, &'a ProjectSourceSet>,
    declarations: BTreeMap<&'a str, Option<&'a [String]>>,
    visiting: BTreeSet<&'a str>,
    extensions: BTreeMap<&'a str, BslDiagnosticExtension>,
    bases: BTreeMap<&'a str, (PathBuf, FileIdentity)>,
}

impl<'a> DiagnosticGraph<'a> {
    fn external_model(
        &self,
        set: &ProjectSourceSet,
        allow_standalone_external: bool,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<Option<BslDiagnosticModel>, String> {
        use unica_execution_contract::view_error::ViewError;
        use unica_refusal::RefusalCode;

        // Only a direct, explicit binding selects a base for EPF/ERF.
        // The single-configuration default belongs to extensions.
        let base = match self.declarations.get(set.name.as_str()).copied() {
            Some(Some([name])) => {
                let Some(base) = self
                    .sets
                    .get(name.as_str())
                    .filter(|base| base.kind == SourceSetKind::Configuration)
                else {
                    return Ok(None);
                };
                Some(*base)
            }
            Some(None) => {
                return Err(invalid_graph(
                    "dependsOn must contain a sequence of source-set names",
                ))
            }
            None | Some(Some([]))
                if allow_standalone_external && set.kind == SourceSetKind::ExternalProcessor =>
            {
                None
            }
            _ => return Ok(None),
        };
        if set.source_format != SourceFormat::PlatformXml
            || set.source_state != SourceSetState::Supported
        {
            return Ok(None);
        }
        let directory = self.retained_root(set)?;
        // The analyzer accepts exactly one external descriptor per root.
        // Finish reading before deciding, including sidecars and late errors.
        let mut xml_count = 0;
        let mut native_header = false;
        let mut root_names = Vec::new();
        let inventory = super::external_artifact_inventory::read_observed_inventory(
            &directory,
            set.kind,
            None,
            &mut || checkpoint().map_err(|reason| ViewError::new(RefusalCode::Cancelled, reason)),
            &mut |path, is_xml| {
                if base.is_none() {
                    xml_count += usize::from(is_xml);
                    if root_names.len() <= CONFIGURATION_PROBE_ENTRIES {
                        root_names.push(path.as_os_str().to_os_string());
                    }
                }
            },
            &mut |bytes| {
                if base.is_none() {
                    native_header = has_native_processor_header(bytes);
                }
            },
        )
        .map_err(|error| error.to_string())?;
        let mut entries = inventory.iter();
        let (Some(owner), None) = (entries.next(), entries.next()) else {
            return Ok(None);
        };
        // The pinned CLI classifies the standalone export by its only XML
        // stem. A sidecar or an alias would change the analyzer's owner.
        if base.is_none() {
            let mut remaining = CONFIGURATION_PROBE_ENTRIES;
            if xml_count != 1
                || !native_header
                || owner.descriptor().file_stem() != Some(OsStr::new(owner.name()))
                || !configuration_discovery_is_clear(
                    &directory,
                    root_names,
                    CONFIGURATION_DISCOVERY_DEPTH,
                    &mut remaining,
                    checkpoint,
                )?
            {
                return Ok(None);
            }
        }
        if !unica_address::source_set_name::valid_source_set_name_spelling(owner.name()) {
            return Err(invalid_graph(
                "an external name cannot be passed to the analyzer",
            ));
        }
        let configuration = base.map(|base| self.root(base)).transpose()?;
        if configuration
            .as_ref()
            .is_some_and(|(_, identity)| *identity == directory.identity())
        {
            return Err(invalid_graph(
                "diagnostic roots must be physically distinct",
            ));
        }
        Ok(Some(BslDiagnosticModel {
            configuration,
            extensions: Vec::new(),
            external: Some(BslDiagnosticExternal {
                name: owner.name().to_owned(),
                root: directory.path().to_path_buf(),
                identity: directory.identity(),
            }),
        }))
    }

    fn root(&self, set: &ProjectSourceSet) -> Result<(PathBuf, FileIdentity), String> {
        let directory = self.retained_root(set)?;
        Ok((directory.path().to_path_buf(), directory.identity()))
    }

    fn retained_root(
        &self,
        set: &ProjectSourceSet,
    ) -> Result<unica_source_contract::read::SourceDirectory, String> {
        let relative = closed_relative_path(&set.path)?;
        if set.source_state != SourceSetState::Supported
            || set.source_format != SourceFormat::PlatformXml
        {
            return Err(invalid_graph(
                "a required source set has no supported retained root",
            ));
        }
        let expected = self
            .admission
            .source_root_identity(&relative)
            .ok_or_else(|| invalid_graph("a required source root was not retained"))?;
        let root = self.workspace.join(relative);
        let directory = unica_workspace::read::open_source_directory(&root).map_err(|_| {
            invalid_graph("a required source root is no longer a retained directory")
        })?;
        if directory.identity() != expected || directory.validate_named_identity().is_err() {
            return Err(invalid_graph(
                "a required source root changed during admission",
            ));
        }
        Ok(directory)
    }

    fn visit(&mut self, set: &'a ProjectSourceSet) -> Result<(), String> {
        let name = set.name.as_str();
        if self.extensions.contains_key(name) {
            return Ok(());
        }
        if !self.visiting.insert(name) {
            return Err(invalid_graph("extension dependencies contain a cycle"));
        }
        if !unica_address::source_set_name::valid_source_set_name_spelling(name) {
            return Err(invalid_graph(
                "an extension name cannot be passed to the analyzer",
            ));
        }
        let dependencies = self
            .declarations
            .get(name)
            .copied()
            .flatten()
            .ok_or_else(|| {
                invalid_graph("dependsOn must contain a sequence of source-set names")
            })?;
        let mut extension_dependencies = BTreeSet::new();
        for dependency in dependencies {
            let target = self
                .sets
                .get(dependency.as_str())
                .copied()
                .ok_or_else(|| invalid_graph("dependsOn names an unknown source set"))?;
            match target.kind {
                SourceSetKind::Configuration => {
                    self.bases.insert(&target.name, self.root(target)?);
                }
                SourceSetKind::Extension => {
                    self.visit(target)?;
                    extension_dependencies.insert(dependency.clone());
                }
                _ => {
                    return Err(invalid_graph(
                        "an extension depends on an unsupported source kind",
                    ))
                }
            }
        }
        self.visiting.remove(name);
        let (root, identity) = self.root(set)?;
        self.extensions.insert(
            name,
            BslDiagnosticExtension {
                name: name.to_owned(),
                root,
                identity,
                depends_on: extension_dependencies.into_iter().collect(),
            },
        );
        Ok(())
    }
}

fn closed_relative_path(path: &str) -> Result<PathBuf, String> {
    let mut result = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => result.push(part),
            _ => return Err(invalid_graph("a required source root leaves the workspace")),
        }
    }
    Ok(result)
}

fn invalid_graph(reason: &str) -> String {
    format!("diagnostic source graph is unavailable: {reason}")
}

/// The pinned analyzer classifies an explicit export from the first MiB.
/// Inventory checks the XML owner separately. This proves the literal opening
/// tags of a native export without interpreting alternative XML spellings.
fn has_native_processor_header(bytes: &[u8]) -> bool {
    let Ok(source) = std::str::from_utf8(&bytes[..bytes.len().min(EXTERNAL_DESCRIPTOR_SCAN_BYTES)])
    else {
        return false;
    };
    let source = source.trim_start_matches('\u{feff}').trim_start();
    let container = if source.starts_with("<?xml ") {
        let Some((_, rest)) = source.split_once("?>") else {
            return false;
        };
        rest.trim_start()
    } else {
        source
    };
    let Some((opening, contents)) = container
        .strip_prefix("<MetaDataObject")
        .and_then(|tag| tag.split_once('>'))
    else {
        return false;
    };
    opening.starts_with(char::is_whitespace)
        && contents
            .trim_start()
            .strip_prefix("<ExternalDataProcessor")
            .is_some_and(|tag| tag.starts_with(char::is_whitespace) || tag.starts_with('>'))
}

/// Keep the previous analysis when the CLI could discover a configuration
/// inside the external root, or this optional proof exceeds its scan budget.
fn configuration_discovery_is_clear(
    directory: &SourceDirectory,
    names: Vec<OsString>,
    depth: usize,
    remaining: &mut usize,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<bool, String> {
    let Some(left) = remaining.checked_sub(names.len()) else {
        return Ok(false);
    };
    *remaining = left;
    if names
        .iter()
        .any(|name| name.eq_ignore_ascii_case("Configuration.xml"))
    {
        return Ok(false);
    }
    if depth == 0 {
        return Ok(true);
    }

    for name in names {
        checkpoint()?;
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let child = match directory.retain_immediate_child_nofollow(&name) {
            Ok(SourceEntry::Directory(child)) => child,
            Ok(SourceEntry::RegularFile(_)) => continue,
            _ => return Ok(false),
        };
        let mut interrupted = None;
        let names = child.read_immediate_names_bounded(*remaining, || {
            checkpoint().map_err(|reason| {
                interrupted = Some(reason);
                std::io::ErrorKind::Interrupted.into()
            })
        });
        if let Some(reason) = interrupted {
            return Err(reason);
        }
        let Ok(names) = names else {
            return Ok(false);
        };
        if !configuration_discovery_is_clear(&child, names, depth - 1, remaining, checkpoint)? {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn workspace(entries: &str) -> (TempDir, WorkspaceContext) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        for path in ["base", "other", "consumer", "provider", "independent"] {
            fs::create_dir(root.join(path)).unwrap();
            fs::write(
                root.join(path).join("Configuration.xml"),
                r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration /></MetaDataObject>"#,
            )
            .unwrap();
        }
        manifest(root, entries);
        let context = WorkspaceContext {
            cwd: root.to_path_buf(),
            workspace_root: root.to_path_buf(),
            cache_root: root.join(".build/unica"),
            workspace_epoch: 0,
        };
        (fixture, context)
    }

    fn manifest(root: &Path, entries: &str) {
        fs::write(
            root.join("v8project.yaml"),
            format!("format: DESIGNER\nsource-set:\n{entries}"),
        )
        .unwrap();
    }

    fn model_for(
        context: &WorkspaceContext,
        root: &Path,
    ) -> Result<Option<BslDiagnosticModel>, String> {
        resolve(context, root, false, &mut || Ok(()))
    }

    const GRAPH: &str = r#"
  - {name: Main, type: CONFIGURATION, path: base}
  - {name: Consumer, type: EXTENSION, path: consumer, dependsOn: [Provider]}
  - {name: Provider, type: EXTENSION, path: provider, dependsOn: [Main]}
  - {name: Independent, type: EXTENSION, path: independent}
"#;

    fn external(root: &Path, kind: &str, name: &str) {
        fs::create_dir_all(root.join(name).join("Ext")).unwrap();
        fs::write(root.join(format!("{name}.xml")),format!(
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><{kind}><Properties><Name>{name}</Name></Properties></{kind}></MetaDataObject>"#
        )).unwrap();
        fs::write(root.join(name).join("Ext/ObjectModule.bsl"), "").unwrap();
    }

    const EXTERNAL: &str = r#"
  - {name: Main, type: CONFIGURATION, path: base}
  - {name: Other, type: CONFIGURATION, path: other}
  - {name: Tools, type: EXTERNAL_REPORTS, path: tools, dependsOn: [Main]}
"#;

    #[test]
    fn bound_external_report_and_processor_follow_the_selected_base() {
        for (kind, tag) in [
            ("EXTERNAL_REPORTS", "ExternalReport"),
            ("EXTERNAL_DATA_PROCESSORS", "ExternalDataProcessor"),
        ] {
            let entries = EXTERNAL.replace("EXTERNAL_REPORTS", kind);
            let (_fixture, context) = workspace(&entries);
            let root = context.workspace_root.join("tools");
            external(&root, tag, "Поставки");
            let model = || model_for(&context, &root).unwrap().expect("explicit base");
            let before = model();
            assert!(before
                .configuration
                .as_ref()
                .is_some_and(|(path, _)| path.ends_with("base")));
            assert!(before.extensions.is_empty());
            let selected = before.external.as_ref().unwrap();
            assert_eq!(selected.name, "Поставки");
            assert!(selected.root.ends_with("tools"));
            manifest(
                &context.workspace_root,
                &entries.replace("[Main]", "[Other]"),
            );
            assert!(model()
                .configuration
                .is_some_and(|(path, _)| path.ends_with("other")));
            manifest(
                &context.workspace_root,
                &entries.replace(", dependsOn: [Main]", ""),
            );
            assert!(model_for(&context, &root).unwrap().is_none());
            manifest(&context.workspace_root, &entries);
            assert_eq!(before, model());
        }
    }

    /// rule: INV.SOURCE.EXTERNAL-ARTIFACT-ROOTS
    #[test]
    fn scoped_standalone_processor_keeps_only_its_proven_export() {
        let entries = EXTERNAL
            .replace("EXTERNAL_REPORTS", "EXTERNAL_DATA_PROCESSORS")
            .replace(", dependsOn: [Main]", "");
        let (_fixture, context) = workspace(&entries);
        let root = context.workspace_root.join("tools");
        external(&root, "ExternalDataProcessor", "Один");
        let scoped = || resolve(&context, &root, true, &mut || Ok(())).unwrap();

        assert!(model_for(&context, &root).unwrap().is_none());
        for dependency in ["", ", dependsOn: []"] {
            manifest(
                &context.workspace_root,
                &entries.replace("path: tools}", &format!("path: tools{dependency}}}")),
            );
            let model = scoped().expect("one canonical external processor");
            assert!(model.configuration.is_none());
            assert!(model.extensions.is_empty());
            let owner = model.external.unwrap();
            assert_eq!(owner.name, "Один");
            assert_eq!(
                owner.identity,
                unica_workspace::read::open_source_directory(&root)
                    .unwrap()
                    .identity()
            );
        }

        let sidecar = root.join("ConfigDumpInfo.xml");
        fs::write(
            &sidecar,
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/formats/platform_xml/2.20/template-new-xml/seed/ConfigDumpInfo.xml"
            )),
        )
        .unwrap();
        assert!(scoped().is_none());
        fs::remove_file(sidecar).unwrap();
        let nested = root.join("other/config");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("configuration.XML"), "<not-read/>").unwrap();
        assert!(scoped().is_none());
        fs::remove_dir_all(root.join("other")).unwrap();
        assert!(scoped().is_some());

        let descriptor = root.join("Один.xml");
        let original = fs::read_to_string(&descriptor).unwrap();
        let prefixed = original
            .replace(
                "<MetaDataObject ",
                "<md:MetaDataObject xmlns:md=\"http://v8.1c.ru/8.3/MDClasses\" ",
            )
            .replace("</MetaDataObject>", "</md:MetaDataObject>");
        fs::write(&descriptor, prefixed).unwrap();
        assert!(scoped().is_none());
        fs::write(&descriptor, original).unwrap();

        fs::rename(root.join("Один.xml"), root.join("alias.xml")).unwrap();
        fs::rename(root.join("Один"), root.join("alias")).unwrap();
        assert!(scoped().is_none());
        external(&root, "ExternalDataProcessor", "Другой");
        assert!(scoped().is_none());
    }

    /// rule: INV.SOURCE.EXTERNAL-ARTIFACT-ROOTS
    #[test]
    fn external_graph_never_picks_the_first_artifact_or_a_default_base() {
        let (_fixture, context) = workspace(EXTERNAL);
        let root = context.workspace_root.join("tools");
        external(&root, "ExternalReport", "Один");
        let one_base = EXTERNAL.replace("  - {name: Other, type: CONFIGURATION, path: other}", "");
        for edge in ["", ", dependsOn: []"] {
            manifest(
                &context.workspace_root,
                &one_base.replace(", dependsOn: [Main]", edge),
            );
            assert!(model_for(&context, &root).unwrap().is_none());
        }
        manifest(&context.workspace_root, EXTERNAL);
        external(&root, "ExternalReport", "Два");
        assert!(model_for(&context, &root).unwrap().is_none());
        fs::write(root.join("Последний.xml"), "broken").unwrap();
        assert!(model_for(&context, &root).is_err());
    }

    #[test]
    fn external_model_distinguishes_root_replacement_and_malformed_dependencies() {
        let (_fixture, context) = workspace(EXTERNAL);
        let root = context.workspace_root.join("tools");
        external(&root, "ExternalReport", "Один");
        let first = model_for(&context, &root).unwrap().unwrap();
        fs::rename(&root, context.workspace_root.join("old-tools")).unwrap();
        external(&root, "ExternalReport", "Один");
        let second = model_for(&context, &root).unwrap().unwrap();
        assert_ne!(first.external, second.external);
        manifest(&context.workspace_root, &EXTERNAL.replace("[Main]", "Main"));
        assert!(model_for(&context, &root).is_err());
    }

    #[test]
    fn selected_extension_uses_its_transitive_dependencies_only() {
        let (_fixture, context) = workspace(GRAPH);
        let model = model_for(&context, &context.workspace_root.join("consumer"))
            .unwrap()
            .unwrap();
        assert!(model
            .configuration
            .is_some_and(|(path, _)| path.ends_with("base")));
        assert_eq!(
            model
                .extensions
                .iter()
                .map(|set| (set.name.as_str(), set.depends_on.as_slice()))
                .collect::<Vec<_>>(),
            [
                ("Consumer", &["Provider".to_owned()][..]),
                ("Provider", &[][..])
            ],
        );
        assert!(model.extensions[0].root.ends_with("consumer"));
        assert!(model.extensions[1].root.ends_with("provider"));
        assert!(model_for(&context, &context.workspace_root.join("base"))
            .unwrap()
            .is_none());
    }

    #[test]
    fn source_model_key_changes_for_an_edge_but_ignores_comments_and_other_sets() {
        let (_fixture, context) = workspace(GRAPH);
        let selected = context.workspace_root.join("consumer");
        let model = || model_for(&context, &selected).unwrap().unwrap();
        let original = model();
        manifest(
            &context.workspace_root,
            &format!("# formatting only\n{GRAPH}"),
        );
        assert_eq!(model(), original);
        let indirect = GRAPH.replace(
            "path: independent}",
            "path: independent, dependsOn: [Main]}",
        );
        manifest(&context.workspace_root, &indirect);
        assert_eq!(model(), original);
        let changed = GRAPH.replace("dependsOn: [Provider]", "dependsOn: [Main]");
        manifest(&context.workspace_root, &changed);
        assert_ne!(model(), original);
        assert_eq!(model().extensions.len(), 1);
        assert!(model().external.is_none());
    }

    #[test]
    fn replacing_a_dependency_directory_invalidates_the_same_named_model() {
        let (_fixture, context) = workspace(GRAPH);
        let selected = context.workspace_root.join("consumer");
        let before = model_for(&context, &selected).unwrap().unwrap();
        let provider = context.workspace_root.join("provider");
        let detached = context.workspace_root.join("prev-provider");
        fs::rename(&provider, &detached).unwrap();
        fs::create_dir(&provider).unwrap();
        fs::copy(
            detached.join("Configuration.xml"),
            provider.join("Configuration.xml"),
        )
        .unwrap();

        let after = model_for(&context, &selected).unwrap().unwrap();
        assert_eq!(before.extensions[1].root, after.extensions[1].root);
        assert_ne!(before, after);
    }

    #[test]
    fn linked_dependency_is_not_admitted_even_inside_the_workspace() {
        let (_fixture, context) = workspace(GRAPH);
        let selected = context.workspace_root.join("consumer");
        let provider = context.workspace_root.join("provider");
        let alias = context.workspace_root.join("alias");
        unica_workspace::test_support::native::create_directory_alias(&provider, &alias).unwrap();
        manifest(
            &context.workspace_root,
            &GRAPH.replace("path: provider", "path: alias"),
        );
        let error = model_for(&context, &selected).unwrap_err();
        assert!(!error.contains("failed to parse"), "{error}");
    }

    #[test]
    fn does_not_guess_between_bases_or_ignore_conflicting_or_unknown_dependencies() {
        let (_fixture, context) = workspace(GRAPH);
        let selected = context.workspace_root.join("consumer");
        let both = format!("{GRAPH}  - {{name: Other, type: CONFIGURATION, path: other}}\n");
        manifest(&context.workspace_root, &both);
        assert!(model_for(&context, &selected)
            .unwrap()
            .unwrap()
            .configuration
            .is_some_and(|(path, _)| path.ends_with("base")));
        for graph in [
            both.replace("dependsOn: [Main]", "dependsOn: [Main, Other]"),
            both.replace("dependsOn: [Main]", "dependsOn: [Consumer]"),
            both.replace("dependsOn: [Main]", "dependsOn: [Nobody]"),
            both.replace("dependsOn: [Main]", "dependsOn: Main"),
            both.replace(", dependsOn: [Main]", ""),
            both.replace("path: provider", "path: ../unrelated"),
        ] {
            manifest(&context.workspace_root, &graph);
            assert!(model_for(&context, &selected).is_err(), "{graph}");
        }
    }
}
