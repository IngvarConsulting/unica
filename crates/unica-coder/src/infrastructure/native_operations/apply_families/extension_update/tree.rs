//! Compare complete, retained Designer CFE trees before planning an update.

use super::ExtensionTree;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};
use unica_source_designer::owner::MD_CLASSES_NS;

const CONFIGURATION_XML: &str = "Configuration.xml";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum BaselineMismatch<'a> {
    Missing(&'a Path),
    Changed(&'a Path),
    Extra(&'a Path),
}

pub(super) fn require_baseline<'a>(
    current: &'a ExtensionTree,
    prior: &'a ExtensionTree,
) -> Result<(), BaselineMismatch<'a>> {
    for (path, expected) in prior {
        match current.get(path) {
            None => return Err(BaselineMismatch::Missing(path)),
            Some(actual) if !same_bytes(path, expected, actual) => {
                return Err(BaselineMismatch::Changed(path));
            }
            Some(_) => {}
        }
    }
    if let Some(extra) = current.keys().find(|path| !prior.contains_key(*path)) {
        return Err(BaselineMismatch::Extra(extra));
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct InvalidTreePath<'a>(pub &'a Path);

/// Both the import postimage and update comparisons use the same versioned
/// digest. Relative paths are framed separately from the file content.
pub(super) fn stamp(tree: &ExtensionTree) -> Result<[u8; 32], InvalidTreePath<'_>> {
    let mut canonical = BTreeMap::new();
    for (path, bytes) in tree {
        let name = canonical_relative(path).ok_or(InvalidTreePath(path))?;
        if canonical.insert(name, (path, bytes)).is_some() {
            return Err(InvalidTreePath(path));
        }
    }
    let mut digest = Sha256::new();
    digest.update(b"unica-extension-source-tree-v1\0");
    for (name, (path, bytes)) in canonical {
        let bytes = comparable_bytes(path, bytes);
        digest.update((name.len() as u64).to_be_bytes());
        digest.update(name.as_bytes());
        digest.update((bytes.len() as u64).to_be_bytes());
        digest.update(bytes.as_ref());
    }
    Ok(digest.finalize().into())
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ExtensionTreeChange<'a> {
    Add {
        path: &'a Path,
        bytes: &'a [u8],
    },
    Replace {
        path: &'a Path,
        before: &'a [u8],
        bytes: &'a [u8],
    },
    Remove {
        path: &'a Path,
        before: &'a [u8],
    },
}

/// Unchanged files keep their original bytes. For writes, the caller guards
/// the original preimage and stages the new package's exact bytes.
pub(super) fn changes<'a>(
    current: &'a ExtensionTree,
    update: &'a ExtensionTree,
) -> Vec<ExtensionTreeChange<'a>> {
    let paths = current.keys().chain(update.keys()).collect::<BTreeSet<_>>();
    paths
        .into_iter()
        .filter_map(|path| match (current.get(path), update.get(path)) {
            (None, Some(bytes)) => Some(ExtensionTreeChange::Add { path, bytes }),
            (Some(before), None) => Some(ExtensionTreeChange::Remove { path, before }),
            (Some(before), Some(bytes)) if !same_bytes(path, before, bytes) => {
                Some(ExtensionTreeChange::Replace {
                    path,
                    before,
                    bytes,
                })
            }
            _ => None,
        })
        .collect()
}

fn canonical_relative(path: &Path) -> Option<String> {
    let mut components = Vec::new();
    for component in path.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        let name = name.to_str()?;
        if name.contains('\\') {
            return None;
        }
        components.push(name);
    }
    (!components.is_empty()).then(|| components.join("/"))
}

fn same_bytes(path: &Path, left: &[u8], right: &[u8]) -> bool {
    left == right || comparable_bytes(path, left) == comparable_bytes(path, right)
}

fn comparable_bytes<'a>(path: &Path, bytes: &'a [u8]) -> Cow<'a, [u8]> {
    let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
        return Cow::Borrowed(bytes);
    };
    if !extension.eq_ignore_ascii_case("xml") && !extension.eq_ignore_ascii_case("bsl") {
        return Cow::Borrowed(bytes);
    }
    let body = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let Ok(text) = std::str::from_utf8(body) else {
        return Cow::Borrowed(bytes);
    };
    let text = if text.contains("\r\n") {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    };
    if path == Path::new(CONFIGURATION_XML) {
        if let Some(no_gaps) = without_child_objects_indentation(&text) {
            return Cow::Owned(no_gaps.into_bytes());
        }
    }
    match text {
        Cow::Borrowed(text) => Cow::Borrowed(text.as_bytes()),
        Cow::Owned(text) => Cow::Owned(text.into_bytes()),
    }
}

fn without_child_objects_indentation(source: &str) -> Option<String> {
    let document = roxmltree::Document::parse(source).ok()?;
    let root = document.root_element();
    if !root.has_tag_name((MD_CLASSES_NS, "MetaDataObject")) {
        return None;
    }
    let mut artifacts = root.children().filter(roxmltree::Node::is_element);
    let artifact = artifacts.next()?;
    if !artifact.has_tag_name((MD_CLASSES_NS, "Configuration")) || artifacts.next().is_some() {
        return None;
    }
    let mut containers = artifact
        .children()
        .filter(|node| node.has_tag_name((MD_CLASSES_NS, "ChildObjects")));
    let children = containers.next()?;
    if containers.next().is_some() {
        return None;
    }
    let gaps = children
        .children()
        .filter(roxmltree::Node::is_text)
        .map(|node| node.range())
        // Inspect raw bytes so an entity or CDATA cannot become indentation.
        .filter(|range| {
            source[range.clone()]
                .bytes()
                .all(|byte| matches!(byte, b' ' | b'\t' | b'\n'))
        });
    let mut output = String::new();
    let mut written = 0;
    for range in gaps {
        output.push_str(&source[written..range.start]);
        written = range.end;
    }
    if written == 0 {
        return None;
    }
    output.push_str(&source[written..]);
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const CONFIGURATION: &str = "Configuration.xml";
    const MODULE: &str = "CommonModules/Проверка/Ext/Module.bsl";

    fn extension_xml(children: &str) -> Vec<u8> {
        format!(
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.22">
  <Configuration uuid="10000000-0000-4000-8000-000000000001">
    <Properties><Name>Пакет</Name><Version>1.0</Version></Properties>
    <ChildObjects>{children}</ChildObjects>
  </Configuration>
</MetaDataObject>"#
        )
        .into_bytes()
    }

    const CHILDREN: &str = "<CommonModule>Проверка</CommonModule>\n<Language>Русский</Language>";

    fn tree(entries: &[(&str, Vec<u8>)]) -> ExtensionTree {
        entries
            .iter()
            .map(|(path, bytes)| (PathBuf::from(path), bytes.clone()))
            .collect()
    }

    fn baseline() -> ExtensionTree {
        tree(&[
            (CONFIGURATION, extension_xml(CHILDREN)),
            (
                MODULE,
                "Процедура Проверка()\nКонецПроцедуры\n".as_bytes().to_vec(),
            ),
        ])
    }

    #[test]
    fn cfe_baseline_accepts_only_the_exporters_textual_formatting() {
        let prior = baseline();
        let mut current = prior.clone();
        let with_exporter_gap = CHILDREN.replace('\n', "\r\n\t\t\t\r\n\t");
        current.insert(
            PathBuf::from(CONFIGURATION),
            extension_xml(&with_exporter_gap),
        );
        current
            .get_mut(Path::new(MODULE))
            .unwrap()
            .splice(..0, [0xef, 0xbb, 0xbf]);
        assert!(require_baseline(&current, &prior).is_ok());
        assert_eq!(stamp(&current), stamp(&prior));
        assert!(changes(&current, &prior).is_empty());
    }

    #[test]
    fn cfe_baseline_protects_content_comments_order_and_every_path() {
        let prior = baseline();
        for incompatible in [
            CHILDREN.replace("Проверка", "ДругойМодуль"),
            CHILDREN.replace('\n', "\n<!-- пользовательское пояснение -->\n"),
            CHILDREN.replace('\n', "\nсодержательный текст\n"),
            CHILDREN.replace('\n', "&#x20;"),
            "<Language>Русский</Language>\n<CommonModule>Проверка</CommonModule>".into(),
        ] {
            let mut current = prior.clone();
            current.insert(CONFIGURATION.into(), extension_xml(&incompatible));
            assert!(
                matches!(require_baseline(&current, &prior), Err(BaselineMismatch::Changed(path)) if path == Path::new(CONFIGURATION))
            );
            assert_ne!(stamp(&current), stamp(&prior));
        }

        let mut current = prior.clone();
        current.insert(MODULE.into(), b"Procedure Custom() EndProcedure".to_vec());
        assert!(
            matches!(require_baseline(&current, &prior), Err(BaselineMismatch::Changed(path)) if path == Path::new(MODULE))
        );
        assert_ne!(stamp(&current), stamp(&prior));

        let mut current = prior.clone();
        current.insert("ConfigDumpInfo.xml".into(), b"<ConfigDumpInfo/>".to_vec());
        assert!(
            matches!(require_baseline(&current, &prior), Err(BaselineMismatch::Extra(path)) if path == Path::new("ConfigDumpInfo.xml"))
        );
        assert_ne!(stamp(&current), stamp(&prior));

        let mut current = prior.clone();
        current.remove(Path::new(MODULE));
        assert!(
            matches!(require_baseline(&current, &prior), Err(BaselineMismatch::Missing(path)) if path == Path::new(MODULE))
        );
        assert_ne!(stamp(&current), stamp(&prior));
    }

    #[test]
    fn cfe_update_diff_carries_the_exact_retained_preimages() {
        let mut current = baseline();
        let old_resource = Path::new("CommonPictures/Old/Ext/Picture.bin");
        let new_resource = Path::new("CommonPictures/New/Ext/Picture.bin");
        current.insert(
            old_resource.to_path_buf(),
            vec![0xef, 0xbb, 0xbf, 0x0d, 0x0a],
        );
        let mut new = baseline();
        let old_xml = current.get(Path::new(CONFIGURATION)).unwrap();
        let new_xml = String::from_utf8(old_xml.clone())
            .unwrap()
            .replace(">1.0<", ">1.1<")
            .into_bytes();
        new.insert(CONFIGURATION.into(), new_xml.clone());
        new.insert(new_resource.to_path_buf(), vec![0x0a]);
        let diff = changes(&current, &new);

        assert_eq!(
            diff,
            [
                ExtensionTreeChange::Add {
                    path: new_resource,
                    bytes: &[0x0a]
                },
                ExtensionTreeChange::Remove {
                    path: old_resource,
                    before: &[0xef, 0xbb, 0xbf, 0x0d, 0x0a]
                },
                ExtensionTreeChange::Replace {
                    path: Path::new(CONFIGURATION),
                    before: old_xml,
                    bytes: &new_xml
                },
            ]
        );
        let mut changed_binary = current.clone();
        changed_binary.insert(old_resource.to_path_buf(), vec![0x0a]);
        assert_ne!(stamp(&current), stamp(&changed_binary));
    }
}
