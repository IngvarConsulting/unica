#![allow(clippy::result_large_err)]
//! Хеш и состав наборов получают из одного чтения проектного файла.
mod registrars;
use super::super::v13_infobase_exports::{
    digest_with_observer, open_workspace_file, CONFIG_NAME, LOCAL_CONFIG_NAME,
};
use super::super::v13_source_set_name::valid_source_set_name_spelling;
use super::super::v13_workspace_bootstrap::PROJECT_CONFIG_MAX_BYTES;
use super::outcome::{PlannedStep, STEPS_MAX};
use super::reject_push as reject;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::Path;
use unica_execution_contract::invocation::DomainResult;
use unica_redaction::redactor;
use unica_refusal::RefusalCode;

/// Состояние входов, обязанное совпасть у превью и применения: проектный файл
/// с локальным дополнением и объявленный в нём состав наборов. Содержимое
/// деревьев исходников сюда не входит: его перемену раннер показывает
/// режимом шага, и она ловится сверкой режимов, а не байтов.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct StableInputs {
    config_sha256: String,
    pub(in super::super) excluded: Option<Vec<std::path::PathBuf>>,
    local_config_sha256: Option<String>,
    pub(super) selection: PushSelection,
}

impl StableInputs {
    pub(in super::super) fn profile(&self) -> String {
        format!(
            "{}:{}",
            self.config_sha256,
            self.local_config_sha256.as_deref().unwrap_or_default()
        )
    }
    pub(in super::super) fn declaration_matches(&self, rev: [u8; 32]) -> bool {
        self.config_sha256 == rev.iter().map(|b| format!("{b:02x}")).collect::<String>()
    }
}

pub(in super::super) fn observe(
    root: &Path,
    selected: Option<&str>,
) -> Result<StableInputs, DomainResult> {
    let text = read_config(root)?;
    let config_sha256 = format!("{:x}", Sha256::digest(text.as_bytes()));
    let mut local = Vec::new();
    // Как в read_yaml_config, разбираем только ограниченный слой. Хеш
    // по-прежнему охватывает все байты независимо от размера файла.
    let digest = digest_with_observer(root, Path::new(LOCAL_CONFIG_NAME), |chunk| {
        if local.len() + chunk.len() <= PROJECT_CONFIG_MAX_BYTES {
            local.extend_from_slice(chunk);
        }
    })
    .map_err(|error| reject(RefusalCode::InvalidState, error))?;
    let document = parse_config(&text)?;
    let layer = match &digest {
        None => Some(serde_yaml::Value::Null),
        Some((_, size)) if *size == local.len() as u64 => serde_yaml::from_slice(&local).ok(),
        _ => None,
    };
    let excluded = layer.as_ref().and_then(|local| {
        ["workPath", "localPath"]
            .into_iter()
            .filter_map(|key| local.get(key).or_else(|| document.get(key)))
            .map(|value| {
                let path = value.as_str()?;
                if path.is_empty() || path.contains('$') {
                    return None;
                }
                unica_workspace::paths::normalize_path_identity(&root.join(path)).ok()
            })
            .collect::<Option<Vec<_>>>()
    });
    Ok(StableInputs {
        excluded,
        config_sha256,
        local_config_sha256: digest.map(|(hash, _)| hash),
        selection: push_selection(&document, selected)?,
    })
}

fn read_config(root: &Path) -> Result<String, DomainResult> {
    let read = || {
        let file = open_workspace_file(root, Path::new(CONFIG_NAME))?.ok_or_else(|| {
            format!("{CONFIG_NAME} is missing; call unica.view with no arguments for the shortest setup recipe")
        })?;
        std::io::read_to_string(file).map_err(|error| format!("{CONFIG_NAME}: {error}"))
    };
    read().map_err(|error| {
        let mut result = reject(RefusalCode::InvalidState, error);
        result.next.push(json!({
            "tool": "unica.view", "args": {},
            "reason": "inspect workspace setup and the required v8project.yaml recipe"
        }));
        result
    })
}

pub(super) fn selection_for_confirmation(
    root: &Path,
    target: Option<&str>,
) -> Result<PushSelection, DomainResult> {
    push_selection(&parse_config(&read_config(root)?)?, target)
}

fn parse_config(text: &str) -> Result<serde_yaml::Value, DomainResult> {
    serde_yaml::from_str(text).map_err(|error| {
        reject(
            RefusalCode::InvalidState,
            format!(
                "{CONFIG_NAME} is not valid YAML: {}",
                redactor(&error.to_string())
            ),
        )
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PushSelection {
    pub(super) names: Vec<String>,
    dependencies: std::collections::BTreeMap<String, Vec<String>>,
    // Source kind and directory belong to the same declaration as the dependency graph.
    bindings: std::collections::BTreeMap<String, (String, String)>,
    pub(super) external: Vec<String>,
}

impl PushSelection {
    /// Согласие связано с каталогами и зависимостями даже при прежних именах наборов.
    pub(super) fn confirmation_subject(&self, question: &str) -> String {
        format!("{question}\n{}", json!([self.dependencies, self.bindings]))
    }

    pub(super) fn subset(&self, target: &str) -> Self {
        let mut included = std::collections::BTreeSet::from([target]);
        for name in self.names.iter().rev() {
            if included.contains(name.as_str()) {
                included.extend(self.dependencies[name].iter().map(String::as_str));
            }
        }
        let mut selection = self.clone();
        selection
            .names
            .retain(|name| included.contains(name.as_str()));
        selection
            .external
            .retain(|name| included.contains(name.as_str()));
        selection
            .bindings
            .retain(|name, _| included.contains(name.as_str()));
        selection
            .dependencies
            .retain(|name, _| included.contains(name.as_str()));
        selection
    }

    /// Only the divergence path needs a native name for the proposed pull.
    pub(super) fn pull_extension(&self, root: &Path, name: &str) -> Option<String> {
        use super::super::v13_infobase_exports::{
            closed_workspace_relative_path, valid_1c_identifier,
        };
        use std::io::Read;
        let (kind, directory) = self.bindings.get(name)?;
        if kind != "EXTENSION" {
            return None;
        }
        let descriptor = closed_workspace_relative_path(directory)
            .ok()?
            .join("Configuration.xml");
        let file = open_workspace_file(root, &descriptor).ok()??;
        let mut xml = String::new();
        file.take(PROJECT_CONFIG_MAX_BYTES as u64 + 1)
            .read_to_string(&mut xml)
            .ok()?;
        if xml.len() > PROJECT_CONFIG_MAX_BYTES {
            return None;
        }
        let doc = roxmltree::Document::parse(&xml).ok()?;
        let mut node = doc.root_element();
        if !node.has_tag_name("MetaDataObject") {
            return None;
        }
        for tag in ["Configuration", "Properties", "Name"] {
            let mut matching = node.children().filter(|child| child.has_tag_name(tag));
            node = matching.next()?;
            if matching.next().is_some() {
                return None;
            }
        }
        let value = node.text()?;
        (node.children().count() == 1 && valid_1c_identifier(value)).then(|| value.to_owned())
    }

    pub(super) fn writes(&self, name: &str) -> bool {
        self.dependencies.contains_key(name) && !self.external.iter().any(|set| set == name)
    }

    pub(super) fn overwrite_sets(&self) -> Vec<String> {
        let sets: Vec<_> = self
            .names
            .iter()
            .filter(|name| self.writes(name))
            .cloned()
            .collect();
        // Даже запрос только внешнего набора не отменяет подтверждение force.
        if sets.is_empty() {
            self.names.clone()
        } else {
            sets
        }
    }

    // Раннер выбирает порядок независимых шагов. Зависимости идут первыми.
    pub(super) fn matches(&self, plan: &[PlannedStep]) -> bool {
        let mut seen = std::collections::BTreeSet::new();
        plan.len() == self.names.len()
            && plan.iter().all(|step| {
                self.dependencies.get(&step.source_set).is_some_and(|deps| {
                    deps.iter().all(|dep| seen.contains(dep))
                        && seen.insert(&step.source_set)
                        && (!step.external || !step.changed_infobase())
                })
            })
    }
}

fn push_selection(
    document: &serde_yaml::Value,
    target: Option<&str>,
) -> Result<PushSelection, DomainResult> {
    // Исполнение не повторяет preview раннера, поэтому проект EDT отклоняется
    // до любого запуска раннера, а не по его плану.
    if document
        .get("format")
        .and_then(serde_yaml::Value::as_str)
        .is_some_and(|format| format.eq_ignore_ascii_case("EDT"))
    {
        return Err(reject(
            RefusalCode::InvalidState,
            format!("{CONFIG_NAME} declares EDT sources; push serves Designer sources only"),
        ));
    }
    let mut dependencies = std::collections::BTreeMap::new();
    let mut bindings = std::collections::BTreeMap::new();
    let mut names = Vec::new();
    let mut external = Vec::new();
    for entry in document
        .get("source-set")
        .and_then(serde_yaml::Value::as_sequence)
        .into_iter()
        .flatten()
    {
        let Some(name) = entry.get("name").and_then(serde_yaml::Value::as_str) else {
            return Err(reject(
                RefusalCode::InvalidState,
                format!("{CONFIG_NAME} declares a source-set without a name"),
            ));
        };
        let kind = entry
            .get("type")
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or("CONFIGURATION");
        let path = entry
            .get("path")
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or_default();
        bindings.insert(name.to_owned(), (kind.to_owned(), path.to_owned()));
        if matches!(kind, "EXTERNAL_DATA_PROCESSORS" | "EXTERNAL_REPORTS") {
            external.push(name.to_string());
        }
        let deps: Vec<String> = entry
            .get("dependsOn")
            .cloned()
            .map(serde_yaml::from_value)
            .transpose()
            .map_err(|_| {
                reject(
                    RefusalCode::InvalidState,
                    "dependsOn must list source set names",
                )
            })?
            .unwrap_or_default();
        if dependencies.insert(name.to_string(), deps).is_some() {
            return Err(reject(
                RefusalCode::InvalidState,
                "duplicate source set in v8project.yaml",
            ));
        }
        names.push(name.to_string());
    }
    if names.is_empty() {
        return Err(reject(
            RefusalCode::InvalidState,
            format!("{CONFIG_NAME} declares no source-set; there is nothing to import"),
        ));
    }
    if let Some(name) = target {
        if !dependencies.contains_key(name) {
            return Err(reject(RefusalCode::BadValue,format!("push sourceSet `{name}` is not declared in v8project.yaml; declared source sets: {}",names.join(", "))));
        }
    }
    let mut ordered = Vec::new();
    let mut ready = std::collections::BTreeSet::new();
    while ordered.len() != names.len() {
        let before = ordered.len();
        for name in &names {
            if !ready.contains(name) && dependencies[name].iter().all(|dep| ready.contains(dep)) {
                ordered.push(name.clone());
                ready.insert(name);
            }
        }
        if ordered.len() == before {
            return Err(reject(
                RefusalCode::InvalidState,
                "unknown or cyclic source set dependency in v8project.yaml",
            ));
        }
    }
    let selection = PushSelection {
        names: ordered,
        bindings,
        external,
        dependencies,
    };
    let selection = match target {
        Some(name) => selection.subset(name),
        None => selection,
    };
    // После записи нужно уметь прочитать квитанцию целиком.
    if selection.names.len() > STEPS_MAX
        || selection
            .names
            .iter()
            .any(|name| !valid_source_set_name_spelling(name))
    {
        return Err(reject(
            RefusalCode::InvalidState,
            "push selection exceeds the step limit or contains an invalid source set name",
        ));
    }
    Ok(selection)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_digest_and_declared_sets_follow_each_observation() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(CONFIG_NAME);
        let initial = "source-set: [{name: main}]";
        std::fs::write(&path, initial).unwrap();
        let first = observe(root.path(), None).unwrap();
        assert_eq!(
            first.config_sha256,
            format!("{:x}", Sha256::digest(initial.as_bytes()))
        );
        assert_eq!(first.selection.names, ["main"]);
        std::fs::write(&path, "source-set: [{name: changed}]").unwrap();
        let second = observe(root.path(), None).unwrap();
        assert_ne!(first.config_sha256, second.config_sha256);
        assert_eq!(second.selection.names, ["changed"]);
        assert!(observe(root.path(), Some("main")).is_err());
        std::fs::write(root.path().join(LOCAL_CONFIG_NAME), "infobases: {}").unwrap();
        assert_ne!(observe(root.path(), None).unwrap(), second);
    }
}
