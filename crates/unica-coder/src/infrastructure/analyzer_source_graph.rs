//! Build the diagnostics view of the declared source graph.

use super::source_workspace::discover_project_source_admission;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use unica_analysis_services::backend::{
    BslDiagnosticExtension, BslDiagnosticExternal, BslDiagnosticModel,
};
use unica_source_contract::read::FileIdentity;
use unica_source_contract::workspace::WorkspaceContext;
use unica_source_contract::{ProjectSourceSet, SourceFormat, SourceSetKind, SourceSetState};
use unica_workspace::paths::{normalize_path_identity, path_starts_with_host_root, same_host_path};
use unica_workspace::selection_evidence::ResolvedProjectSourceAdmission;

pub(crate) fn resolve(
    context: &WorkspaceContext,
    source_root: &Path,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Option<BslDiagnosticModel>, String> {
    source_model(context, source_root, checkpoint, false)
}

pub(crate) fn resolve_graph(
    context: &WorkspaceContext,
    source_root: &Path,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Option<BslDiagnosticModel>, String> {
    source_model(context, source_root, checkpoint, true)
}

fn source_model(
    context: &WorkspaceContext,
    source_root: &Path,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
    graph_request: bool,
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
    if !graph_request && selected_set.kind == SourceSetKind::Configuration {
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
    };
    if matches!(
        selected_set.kind,
        SourceSetKind::ExternalProcessor | SourceSetKind::ExternalReport
    ) {
        return if graph_request {
            Ok(None)
        } else {
            graph.external_model(selected_set, checkpoint)
        };
    }
    // Resolve names first. Opening directories here would pull unrelated
    // configurations into the selected component's admission checks.
    let mut bases = map
        .source_sets
        .iter()
        .filter(|s| s.kind == SourceSetKind::Configuration);
    let first = bases.next();
    let multiple = bases.next().is_some();
    let selected_base = if selected_set.kind == SourceSetKind::Configuration {
        Some(selected_set.name.as_str())
    } else {
        graph.visit(selected_set)?
    };
    if graph_request {
        for extension in map
            .source_sets
            .iter()
            .filter(|s| s.kind == SourceSetKind::Extension)
        {
            checkpoint()?;
            if graph.visit(extension)?.is_none() && multiple {
                return Err(invalid_graph(
                    "extension must select one base configuration through dependsOn",
                ));
            }
        }
    }
    let base = match (selected_base, first) {
        (Some(name), _) => graph.sets[name],
        (None, Some(base)) if !multiple => base,
        (None, Some(_)) => {
            return Err(invalid_graph(
                "extension must select one base configuration through dependsOn",
            ))
        }
        (None, None) if graph.extensions.len() == 1 => {
            // Standalone diagnostics still require an admitted extension root.
            if !graph_request {
                graph.root(selected_set)?;
            }
            return Ok(None);
        }
        (None, None) => {
            return Err(invalid_graph(
                "extension dependencies have no base configuration",
            ))
        }
    };
    let mut extensions = Vec::new();
    for (&name, link) in &graph.extensions {
        if link.base.is_some_and(|parent| parent != base.name) {
            continue;
        }
        checkpoint()?;
        let (root, identity) = graph.root(graph.sets[name])?;
        extensions.push(BslDiagnosticExtension {
            name: name.to_owned(),
            root,
            identity,
            depends_on: link.depends_on.clone(),
        });
    }
    if extensions.is_empty() {
        return Ok(None);
    }
    let (configuration, configuration_identity) = graph.root(base)?;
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
        configuration_name: base.name.clone(),
        graph_source_dir: graph_request.then_some(workspace),
        configuration,
        configuration_identity,
        extensions,
        external: None,
    }))
}

struct ExtensionLink<'a> {
    base: Option<&'a str>,
    depends_on: Vec<String>,
}

struct DiagnosticGraph<'a> {
    admission: &'a ResolvedProjectSourceAdmission,
    workspace: &'a Path,
    sets: BTreeMap<&'a str, &'a ProjectSourceSet>,
    declarations: BTreeMap<&'a str, Option<&'a [String]>>,
    visiting: BTreeSet<&'a str>,
    extensions: BTreeMap<&'a str, ExtensionLink<'a>>,
}

impl<'a> DiagnosticGraph<'a> {
    fn external_model(
        &self,
        set: &ProjectSourceSet,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<Option<BslDiagnosticModel>, String> {
        use unica_execution_contract::view_error::ViewError;
        use unica_refusal::RefusalCode;

        // Only a direct, explicit binding selects a base for EPF/ERF.
        // The single-configuration default belongs to extensions.
        let dependency = match self.declarations.get(set.name.as_str()).copied() {
            Some(Some([name])) => name,
            Some(None) => {
                return Err(invalid_graph(
                    "dependsOn must contain a sequence of source-set names",
                ))
            }
            _ => return Ok(None),
        };
        let Some(base) = self
            .sets
            .get(dependency.as_str())
            .filter(|base| base.kind == SourceSetKind::Configuration)
        else {
            return Ok(None);
        };
        if set.source_format != SourceFormat::PlatformXml
            || set.source_state != SourceSetState::Supported
        {
            return Ok(None);
        }
        let directory = self.retained_root(set)?;
        // The analyzer accepts exactly one external descriptor per root.
        // Finish reading before deciding, including sidecars and late errors.
        let inventory =
            super::external_artifact_inventory::read_inventory(&directory, set.kind, &mut || {
                checkpoint().map_err(|reason| ViewError::new(RefusalCode::Cancelled, reason))
            })
            .map_err(|error| error.to_string())?;
        let mut entries = inventory.iter();
        let (Some(owner), None) = (entries.next(), entries.next()) else {
            return Ok(None);
        };
        if !unica_address::source_set_name::valid_source_set_name_spelling(owner.name()) {
            return Err(invalid_graph(
                "an external name cannot be passed to the analyzer",
            ));
        }
        let (configuration, configuration_identity) = self.root(base)?;
        if directory.identity() == configuration_identity {
            return Err(invalid_graph(
                "diagnostic roots must be physically distinct",
            ));
        }
        Ok(Some(BslDiagnosticModel {
            graph_source_dir: None,
            configuration_name: base.name.clone(),
            configuration,
            configuration_identity,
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

    fn visit(&mut self, set: &'a ProjectSourceSet) -> Result<Option<&'a str>, String> {
        let name = set.name.as_str();
        if let Some(link) = self.extensions.get(name) {
            return Ok(link.base);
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
        let mut base = None;
        for dependency in dependencies {
            let target = self
                .sets
                .get(dependency.as_str())
                .copied()
                .ok_or_else(|| invalid_graph("dependsOn names an unknown source set"))?;
            let parent = match target.kind {
                SourceSetKind::Configuration => Some(target.name.as_str()),
                SourceSetKind::Extension => {
                    extension_dependencies.insert(dependency.clone());
                    self.visit(target)?
                }
                _ => {
                    return Err(invalid_graph(
                        "an extension depends on an unsupported source kind",
                    ))
                }
            };
            if let Some(parent) = parent {
                if base
                    .replace(parent)
                    .is_some_and(|previous| previous != parent)
                {
                    return Err(invalid_graph(
                        "extension dependencies reach several base configurations",
                    ));
                }
            }
        }
        self.visiting.remove(name);
        self.extensions.insert(
            name,
            ExtensionLink {
                base,
                depends_on: extension_dependencies.into_iter().collect(),
            },
        );
        Ok(base)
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
        resolve(context, root, &mut || Ok(()))
    }

    const GRAPH: &str = r#"
  - {name: Main, type: CONFIGURATION, path: base}
  - {name: Consumer, type: EXTENSION, path: consumer, dependsOn: [Provider]}
  - {name: Provider, type: EXTENSION, path: provider, dependsOn: [Main]}
  - {name: Independent, type: EXTENSION, path: independent}
"#;

    /// rule: INV.SOURCE.CALL-GRAPH-STATE-IS-NAMED
    #[test]
    fn graph_shares_one_model_across_both_directions_but_diagnostics_remain_scoped() {
        let (_fixture, context) = workspace(GRAPH);
        let base = context.workspace_root.join("base");
        let consumer = context.workspace_root.join("consumer");
        let graph = |root: &Path| resolve_graph(&context, root, &mut || Ok(()));
        assert_eq!(model_for(&context, &base).unwrap(), None);
        let model = graph(&base).unwrap().unwrap();
        assert_eq!(
            model.graph_source_dir.as_ref(),
            Some(&context.workspace_root)
        );
        assert!(model_for(&context, &consumer)
            .unwrap()
            .unwrap()
            .graph_source_dir
            .is_none());
        assert_eq!(model.configuration_name, "Main");
        assert_eq!(model.extensions.len(), 3);
        assert_eq!(graph(&consumer).unwrap().unwrap(), model);
        manifest(
            &context.workspace_root,
            &format!("{GRAPH}  - {{name: Other, type: CONFIGURATION, path: other}}\n"),
        );
        assert!(graph(&consumer).is_err());
    }

    /// rule: INV.SOURCE.CALL-GRAPH-STATE-IS-NAMED
    #[test]
    fn graph_selects_only_extensions_of_the_requested_configuration() {
        let entries = format!(
            "{}  - {{name: Other, type: CONFIGURATION, path: other}}\n",
            GRAPH.replace(
                "path: independent}",
                "path: independent, dependsOn: [Other]}"
            )
        );
        let (_fixture, context) = workspace(&entries);
        let graph =
            |set: &str| resolve_graph(&context, &context.workspace_root.join(set), &mut || Ok(()));
        let main = graph("base").unwrap().unwrap();
        assert_eq!(main.configuration_name, "Main");
        assert_eq!(
            main.extensions
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            ["Consumer", "Provider"]
        );
        assert_eq!(main.extensions[0].depends_on, ["Provider"]);
        for path in ["provider", "consumer"] {
            assert_eq!(graph(path).unwrap().as_ref(), Some(&main));
        }
        let other = graph("other").unwrap().unwrap();
        assert_eq!(other.configuration_name, "Other");
        assert_eq!(other.extensions.len(), 1);
        assert_eq!(other.extensions[0].name, "Independent");
        assert_eq!(graph("independent").unwrap(), Some(other));
        let isolated = entries.replace("dependsOn: [Other]", "dependsOn: [Main]");
        manifest(&context.workspace_root, &isolated);
        assert_eq!(graph("other").unwrap(), None);
        for dependency in ["Main, Other", "Consumer", "Unknown"] {
            manifest(
                &context.workspace_root,
                &entries.replace("[Main]", &format!("[{dependency}]")),
            );
            assert!(graph("base").is_err());
        }
    }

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
            assert!(before.configuration.ends_with("base"));
            assert!(before.extensions.is_empty());
            let selected = before.external.as_ref().unwrap();
            assert_eq!(selected.name, "Поставки");
            assert!(selected.root.ends_with("tools"));
            manifest(
                &context.workspace_root,
                &entries.replace("[Main]", "[Other]"),
            );
            assert!(model().configuration.ends_with("other"));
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
    fn standalone_extension_diagnostics_still_require_a_retained_root() {
        let (_fixture, context) = workspace("  - {name: Add, type: EXTENSION, path: independent}");
        let selected = context.workspace_root.join("independent");
        assert_eq!(model_for(&context, &selected).unwrap(), None);
        fs::rename(selected.join("Configuration.xml"), selected.join("hidden")).unwrap();
        assert!(model_for(&context, &selected).is_err());
        fs::rename(&selected, context.workspace_root.join("detached")).unwrap();
        assert!(model_for(&context, &selected).is_err());
    }

    #[test]
    fn selected_extension_uses_its_transitive_dependencies_only() {
        let (_fixture, context) = workspace(GRAPH);
        let model = model_for(&context, &context.workspace_root.join("consumer"))
            .unwrap()
            .unwrap();
        assert!(model.configuration.ends_with("base"));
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
            .ends_with("base"));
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
