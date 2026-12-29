//! Compare complete, retained Designer CFE trees before planning an update.

use super::ExtensionTree;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};
use unica_source_designer::layout::common_picture_resource_owner;
use unica_source_designer::owner::MD_CLASSES_NS;
use unica_workspace::actor::ExtensionBaselineVersion;

const CONFIGURATION_XML: &str = "Configuration.xml";
const SVG_NS: &str = "http://www.w3.org/2000/svg";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BaselineMismatch<'a> {
    Missing(&'a Path),
    Changed(&'a Path),
    Extra(&'a Path),
}

pub(crate) fn require_baseline<'a>(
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
pub(super) fn stamp(
    tree: &ExtensionTree,
    version: ExtensionBaselineVersion,
) -> Result<[u8; 32], InvalidTreePath<'_>> {
    let mut canonical = BTreeMap::new();
    for (path, bytes) in tree {
        let name = canonical_relative(path).ok_or(InvalidTreePath(path))?;
        if canonical.insert(name, (path, bytes)).is_some() {
            return Err(InvalidTreePath(path));
        }
    }
    let mut digest = Sha256::new();
    digest.update(match version {
        ExtensionBaselineVersion::V1 => b"unica-extension-source-tree-v1\0",
        ExtensionBaselineVersion::V2 => b"unica-extension-source-tree-v2\0",
    });
    for (name, (path, bytes)) in canonical {
        let bytes = comparable_bytes(path, bytes, version);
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
    let version = ExtensionBaselineVersion::V2;
    left == right || comparable_bytes(path, left, version) == comparable_bytes(path, right, version)
}

fn comparable_bytes<'a>(
    path: &Path,
    bytes: &'a [u8],
    version: ExtensionBaselineVersion,
) -> Cow<'a, [u8]> {
    let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
        return Cow::Borrowed(bytes);
    };
    if version == ExtensionBaselineVersion::V2
        && extension == "svg"
        && common_picture_resource_owner(path).is_some()
    {
        return comparable_svg_bytes(bytes);
    }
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

// Keep the BOM and every character other than CRLF. The layout proves the
// resource role and the SVG namespace proves that the payload is XML text.
fn comparable_svg_bytes(bytes: &[u8]) -> Cow<'_, [u8]> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Cow::Borrowed(bytes);
    };
    let xml = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.contains("\r\n")
        && roxmltree::Document::parse(xml)
            .is_ok_and(|document| document.root_element().has_tag_name((SVG_NS, "svg")))
    {
        Cow::Owned(text.replace("\r\n", "\n").into_bytes())
    } else {
        Cow::Borrowed(bytes)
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
        assert_eq!(
            stamp(&current, ExtensionBaselineVersion::V2),
            stamp(&prior, ExtensionBaselineVersion::V2)
        );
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
            assert_ne!(
                stamp(&current, ExtensionBaselineVersion::V2),
                stamp(&prior, ExtensionBaselineVersion::V2)
            );
        }

        let mut current = prior.clone();
        current.insert(MODULE.into(), b"Procedure Custom() EndProcedure".to_vec());
        assert!(
            matches!(require_baseline(&current, &prior), Err(BaselineMismatch::Changed(path)) if path == Path::new(MODULE))
        );
        assert_ne!(
            stamp(&current, ExtensionBaselineVersion::V2),
            stamp(&prior, ExtensionBaselineVersion::V2)
        );

        let mut current = prior.clone();
        current.insert("ConfigDumpInfo.xml".into(), b"<ConfigDumpInfo/>".to_vec());
        assert!(
            matches!(require_baseline(&current, &prior), Err(BaselineMismatch::Extra(path)) if path == Path::new("ConfigDumpInfo.xml"))
        );
        assert_ne!(
            stamp(&current, ExtensionBaselineVersion::V2),
            stamp(&prior, ExtensionBaselineVersion::V2)
        );

        let mut current = prior.clone();
        current.remove(Path::new(MODULE));
        assert!(
            matches!(require_baseline(&current, &prior), Err(BaselineMismatch::Missing(path)) if path == Path::new(MODULE))
        );
        assert_ne!(
            stamp(&current, ExtensionBaselineVersion::V2),
            stamp(&prior, ExtensionBaselineVersion::V2)
        );
    }

    const SVG: &str = "CommonPictures/Mark/Ext/Picture/Picture.svg";
    const PNG: &str = "CommonPictures/Other/Ext/Picture/Picture.png";
    const SVG_LF: &str =
        "\u{feff}<svg xmlns=\"http://www.w3.org/2000/svg\">\n<path fill=\"red\"/>\n</svg>\n";

    #[test]
    fn cfe_svg_baseline_accepts_crlf_without_enabling_svg_content_changes() {
        let windows_svg = SVG_LF.replace('\n', "\r\n").into_bytes();
        let prior = tree(&[(SVG, SVG_LF.as_bytes().to_vec())]);
        let current = tree(&[(SVG, windows_svg.clone())]);
        assert_eq!(require_baseline(&current, &prior), Ok(()));
        assert!(changes(&current, &prior).is_empty());
        let stamp = super::super::extension_source_stamp(&prior).unwrap();
        assert!(super::super::extension_source_matches_stamp(&current, stamp).unwrap());

        let changed_svg = SVG_LF.replace("red", "blue").into_bytes();
        let changed = tree(&[(SVG, changed_svg.clone())]);
        assert_eq!(
            require_baseline(&changed, &prior),
            Err(BaselineMismatch::Changed(Path::new(SVG)))
        );
        assert!(!super::super::extension_source_matches_stamp(&changed, stamp).unwrap());
        assert_eq!(
            changes(&current, &changed),
            [ExtensionTreeChange::Replace {
                path: Path::new(SVG),
                before: &windows_svg,
                bytes: &changed_svg,
            }]
        );
    }

    #[test]
    fn cfe_svg_comparison_requires_designer_layout_and_utf8_svg_contents() {
        let unrelated = "Ext/Picture.svg";
        let fake = "<svg xmlns=\"urn:foreign\">\r\n</svg>".as_bytes();
        for (path, before, after) in [
            (
                SVG,
                fake.to_vec(),
                fake.iter().copied().filter(|b| *b != b'\r').collect(),
            ),
            (SVG, b"\x89PNG\r\n".to_vec(), b"\x89PNG\n".to_vec()),
            (
                PNG,
                SVG_LF.replace('\n', "\r\n").into_bytes(),
                SVG_LF.as_bytes().to_vec(),
            ),
            (
                unrelated,
                SVG_LF.replace('\n', "\r\n").into_bytes(),
                SVG_LF.as_bytes().to_vec(),
            ),
        ] {
            let prior = tree(&[(path, before)]);
            let current = tree(&[(path, after)]);
            assert_eq!(
                require_baseline(&current, &prior),
                Err(BaselineMismatch::Changed(Path::new(path)))
            );
            let stamp = super::super::extension_source_stamp(&prior).unwrap();
            assert!(!super::super::extension_source_matches_stamp(&current, stamp).unwrap());
        }
    }

    #[test]
    fn cfe_baseline_checks_an_alpha6_stamp_using_the_original_resource_bytes() {
        use unica_workspace::actor::ExtensionBaselineStamp;

        let svg = SVG_LF.replace('\n', "\r\n").into_bytes();
        let png = b"\x89PNG\r\n\x1a\nimage".to_vec();
        let installed = tree(&[(SVG, svg), (PNG, png)]);
        // Digest of these two paths and exact bytes using the released v1 framing.
        let stamp = ExtensionBaselineStamp {
            version: ExtensionBaselineVersion::V1,
            digest: [
                0x33, 0x12, 0xb8, 0x04, 0x37, 0x70, 0xd5, 0xd4, 0x42, 0x66, 0xb8, 0x47, 0x3e, 0x93,
                0xac, 0x2e, 0x6d, 0xe6, 0x30, 0x3a, 0xf2, 0xe1, 0xa9, 0xf2, 0xc8, 0xe5, 0xf0, 0x9b,
                0x43, 0x48, 0x99, 0xe0,
            ],
        };
        assert!(super::super::extension_source_matches_stamp(&installed, stamp).unwrap());

        for (path, bytes) in [
            (
                SVG,
                SVG_LF
                    .replace("red", "blue")
                    .replace('\n', "\r\n")
                    .into_bytes(),
            ),
            (PNG, b"\x89PNG\n\x1a\nimage".to_vec()),
        ] {
            let mut changed = installed.clone();
            changed.insert(path.into(), bytes);
            assert!(!super::super::extension_source_matches_stamp(&changed, stamp).unwrap());
        }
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
        assert_ne!(
            stamp(&current, ExtensionBaselineVersion::V2),
            stamp(&changed_binary, ExtensionBaselineVersion::V2)
        );
    }
}
