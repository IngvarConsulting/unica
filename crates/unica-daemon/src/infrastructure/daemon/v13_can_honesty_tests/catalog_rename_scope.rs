//! Проверка границ записи при переименовании справочника.
use std::path::{Path, PathBuf};
use unica_address::address::{NodeKind, QualifiedAddress};
use unica_source_contract::proposal::{StagedApplyChange, StagedChangeKind, StagedFileState};

const MD: &str = "http://v8.1c.ru/8.3/MDClasses";
const V8: &str = "http://v8.1c.ru/8.1/data/core";
const CFG: &str = "http://v8.1c.ru/8.1/data/enterprise/current-config";

pub(super) fn permits(
    at: &QualifiedAddress,
    new_name: &str,
    changes: &[StagedApplyChange],
    change: &StagedApplyChange,
) -> bool {
    let [catalog] = at.segments() else {
        return false;
    };
    let Some(old_name) = catalog
        .name()
        .filter(|_| catalog.kind() == NodeKind::Catalog)
    else {
        return false;
    };
    let path = &change.relative_path;
    if path == Path::new("Configuration.xml") {
        return only_name_replacements(change, old_name, new_name, registration_entry);
    }
    let old = Path::new("Catalogs").join(old_name);
    let new = Path::new("Catalogs").join(new_name);
    match change.kind {
        StagedChangeKind::Remove => counterpart(path, &old, &new).is_some_and(|expected| {
            changes.iter().any(|entry| {
                entry.kind == StagedChangeKind::Create && entry.relative_path == expected
            })
        }),
        StagedChangeKind::Create => counterpart(path, &new, &old).is_some_and(|expected| {
            changes.iter().any(|entry| {
                entry.kind == StagedChangeKind::Remove && entry.relative_path == expected
            })
        }),
        StagedChangeKind::Replace => {
            path.parent() == Some(Path::new("Documents"))
                && path.extension().is_some_and(|ext| ext == "xml")
                && path
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        only_name_replacements(change, old_name, new_name, |node| {
                            document_attribute_type(node, name)
                        })
                    })
        }
    }
}

fn counterpart(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    if path == from.with_extension("xml") {
        return Some(to.with_extension("xml"));
    }
    let suffix = path.strip_prefix(from).ok()?;
    (!suffix.as_os_str().is_empty()).then(|| to.join(suffix))
}

fn registration_entry(node: roxmltree::Node<'_, '_>) -> bool {
    node.tag_name().name() == "Catalog"
        && in_metadata_path(
            node,
            &["Catalog", "ChildObjects", "Configuration", "MetaDataObject"],
        )
}

fn document_attribute_type(node: roxmltree::Node<'_, '_>, filename: &str) -> bool {
    if !node.has_tag_name((V8, "Type"))
        || !in_metadata_path(
            node,
            &[
                "Type",
                "Type",
                "Properties",
                "Attribute",
                "ChildObjects",
                "Document",
                "MetaDataObject",
            ],
        )
    {
        return false;
    }
    let Some(document) = node
        .ancestors()
        .find(|ancestor| ancestor.has_tag_name((MD, "Document")))
    else {
        return false;
    };
    document
        .children()
        .find(|child| child.has_tag_name((MD, "Properties")))
        .and_then(|properties| {
            properties
                .children()
                .find(|child| child.has_tag_name((MD, "Name")))
        })
        .and_then(|name| name.text())
        == Some(filename)
}

fn in_metadata_path(node: roxmltree::Node<'_, '_>, expected: &[&str]) -> bool {
    let nodes: Vec<_> = node
        .ancestors()
        .take_while(roxmltree::Node::is_element)
        .collect();
    nodes.len() == expected.len()
        && nodes
            .iter()
            .zip(expected)
            .enumerate()
            .all(|(depth, (node, name))| {
                node.tag_name().name() == *name
                    && (node.tag_name().namespace() == Some(MD)
                        || (depth == 0 && node.has_tag_name((V8, "Type"))))
            })
}

fn only_name_replacements(
    change: &StagedApplyChange,
    old: &str,
    new: &str,
    accepts: impl Fn(roxmltree::Node<'_, '_>) -> bool,
) -> bool {
    let (StagedFileState::Bytes(before), StagedFileState::Bytes(after)) =
        (&change.original, &change.current)
    else {
        return false;
    };
    let Ok(original) = std::str::from_utf8(before) else {
        return false;
    };
    let xml = original.strip_prefix('\u{feff}').unwrap_or(original);
    let bom_len = original.len() - xml.len();
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return false;
    };
    let mut ranges = Vec::new();
    for node in doc
        .descendants()
        .filter(|node| node.is_element() && accepts(*node))
    {
        let Some(text) = node.first_child().filter(|text| text.is_text()) else {
            continue;
        };
        let range = text.range();
        let raw = &xml[range.clone()];
        let value = raw.trim();
        let matches = if node.has_tag_name((V8, "Type")) {
            let (prefix, local) = value
                .split_once(':')
                .map_or((None, value), |(prefix, local)| (Some(prefix), local));
            local.strip_prefix("CatalogRef.") == Some(old)
                && node.lookup_namespace_uri(prefix) == Some(CFG)
        } else {
            value == old
        };
        if matches && text.text() == Some(raw) && text.next_sibling().is_none() {
            let end = bom_len + range.start + raw.trim_end().len();
            ranges.push(end - old.len()..end);
        }
    }
    if ranges.is_empty() {
        return false;
    }
    let mut expected = original.to_owned();
    for range in ranges.into_iter().rev() {
        expected.replace_range(range, new);
    }
    expected.as_bytes() == after
}

#[test]
fn small_rename_scope_checks_the_document_postimage() {
    let at = QualifiedAddress::parse("main:Catalog.Before").unwrap();
    let original = format!(
        r#"<MetaDataObject xmlns="{MD}" xmlns:v8="{V8}" xmlns:cfg="{CFG}">
<Document><Properties><Name>Sale</Name></Properties><ChildObjects>
<Attribute><Properties><Name>Item</Name><Type><v8:Type>cfg:CatalogRef.Before</v8:Type></Type></Properties></Attribute>
</ChildObjects></Document></MetaDataObject>"#
    );
    let renamed = original.replace("CatalogRef.Before", "CatalogRef.After");
    let mut change = StagedApplyChange {
        relative_path: PathBuf::from("Documents/Sale.xml"),
        kind: StagedChangeKind::Replace,
        original: StagedFileState::Bytes(original.into_bytes()),
        current: StagedFileState::Bytes(renamed.clone().into_bytes()),
    };
    assert!(permits(&at, "After", &[], &change));

    change.current =
        StagedFileState::Bytes(renamed.replace("<Name>Item", "<Name>Other").into_bytes());
    assert!(!permits(&at, "After", &[], &change));

    change.relative_path = PathBuf::from("Documents/Other.xml");
    change.current = StagedFileState::Bytes(renamed.into_bytes());
    assert!(!permits(&at, "After", &[], &change));
}
