use crate::remove::{index::RemovalWordIndex, MetaRemoveReference, MetaRemoveSearch};
use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use unica_source_contract::proposal::ReferenceFingerprint;

/// Held by the workspace actor for one bound source root. Paths outside the
/// budget take the ordinary scan, including on subsequent plans.
#[derive(Default)]
pub struct RemovalIndex {
    files: Mutex<Files>,
}

#[derive(Default)]
struct Files {
    by_path: HashMap<PathBuf, IndexedFile>,
    retained_bytes: usize,
}

struct IndexedFile {
    fingerprint: ReferenceFingerprint,
    words: Arc<RemovalWordIndex>,
    target: [u8; 32],
    references: Option<Arc<[MetaRemoveReference]>>,
    charge: usize,
}

/// All inputs of the exact matcher, including the descriptor that declares
/// the platform's short generated types. The source root owns the index.
pub(super) fn target_key(
    source_set: &str,
    kind: &str,
    name: &str,
    directory: &str,
    descriptor: &[u8],
    owned: &crate::remove::OwnedRemovalReferences,
) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut key = Sha256::new();
    for field in [
        source_set.as_bytes(),
        kind.as_bytes(),
        name.as_bytes(),
        directory.as_bytes(),
        descriptor,
    ] {
        key.update((field.len() as u64).to_be_bytes());
        key.update(field);
    }
    owned.fingerprint(&mut key);
    key.finalize().into()
}

pub(super) struct IndexedReferences {
    pub fingerprint: ReferenceFingerprint,
    pub references: Option<Arc<[MetaRemoveReference]>>,
}

pub struct RemovalIndexPass<'a> {
    index: &'a RemovalIndex,
    use_entries: bool,
    deferred: &'a Cell<bool>,
}

impl<'a> RemovalIndexPass<'a> {
    pub fn new(index: &'a RemovalIndex, use_entries: bool, deferred: &'a Cell<bool>) -> Self {
        Self {
            index,
            use_entries,
            deferred,
        }
    }

    pub(super) fn lookup(
        &self,
        path: &Path,
        search: &MetaRemoveSearch,
        target: &[u8; 32],
    ) -> Option<IndexedReferences> {
        if !self.use_entries {
            return None;
        }
        let files = self.index.files.lock().ok()?;
        let file = files.by_path.get(path)?;
        let references = if file.target == *target {
            file.references.clone()
        } else if !file.words.may_reference(search) {
            None
        } else {
            return None;
        };
        Some(IndexedReferences {
            fingerprint: file.fingerprint,
            references,
        })
    }

    pub(super) fn note_deferred(&self) {
        self.deferred.set(true);
    }

    pub(super) fn record(
        &self,
        path: &Path,
        fingerprint: ReferenceFingerprint,
        text: &str,
        target: [u8; 32],
        refs: &[MetaRemoveReference],
    ) {
        // resource-limit: removal-index.retained-bytes
        // class: retention
        // unit: bytes
        // scope: cache
        // value: 134217728
        // resource: Оценка памяти для путей, индекса и найденных ссылок одного набора исходников.
        // status: unproven
        // origin: #2168
        // problem: Неограниченный рост индекса в долгоживущем процессе.
        // on-reach: поиск обрабатывает не вошедшие в индекс файлы обычным полным проходом
        const BUDGET: usize = 128 * 1024 * 1024;
        let known_words = {
            let Ok(files) = self.index.files.lock() else {
                return;
            };
            match files.by_path.get(path) {
                Some(file) if file.fingerprint == fingerprint && file.target == target => return,
                Some(file) if file.fingerprint == fingerprint => Some(Arc::clone(&file.words)),
                None if files.retained_bytes >= BUDGET => return,
                _ => None,
            }
        };
        let words = known_words.unwrap_or_else(|| {
            let bsl = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("bsl"));
            Arc::new(if bsl {
                RemovalWordIndex::bsl(text)
            } else {
                RemovalWordIndex::xml(text)
            })
        });
        let strings: usize = refs
            .iter()
            .map(|reference| match reference {
                MetaRemoveReference::Metadata { at, property } => at.len() + property.len(),
                MetaRemoveReference::Code { at, .. } => at.len(),
            })
            .sum();
        let charge = path.as_os_str().len() * 2
            + std::mem::size_of::<(PathBuf, IndexedFile)>()
            + 32
            + words.estimated_bytes()
            + std::mem::size_of_val(refs)
            + strings;
        let Ok(mut files) = self.index.files.lock() else {
            return;
        };
        if let Some(old) = files.by_path.remove(path) {
            files.retained_bytes -= old.charge;
        }
        if charge <= BUDGET - files.retained_bytes {
            files.by_path.insert(
                path.to_owned(),
                IndexedFile {
                    fingerprint,
                    words,
                    target,
                    references: (!refs.is_empty()).then(|| Arc::from(refs)),
                    charge,
                },
            );
            files.retained_bytes += charge;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unica_source_contract::read::FileIdentity;

    #[test]
    fn remembered_edges_are_scoped_to_the_descriptor_and_relative_path() {
        let cache = RemovalIndex::default();
        let flag = Cell::new(false);
        let pass = RemovalIndexPass::new(&cache, true, &flag);
        let path = Path::new("Documents/Other.xml");
        let text = "<Type>CatalogRef.Items</Type>";
        let fingerprint = ReferenceFingerprint {
            identity: FileIdentity::from_observation(1, 2),
            length: text.len() as u64,
            sha256: [7; 32],
        };
        let search = MetaRemoveSearch::new("Items", &["CatalogRef.Items".into()], &[]);
        let refs = crate::remove::meta_remove_references("main", path, text, &search);
        assert_eq!(refs.len(), 1);
        let target = target_key(
            "main",
            "Catalog",
            "Items",
            "Catalogs",
            b"old descriptor",
            &search.owned_references,
        );
        pass.record(path, fingerprint, text, target, &refs);
        let hit = pass.lookup(path, &search, &target).unwrap();
        assert_eq!(hit.references.as_deref(), Some(&refs[..]));
        let changed = target_key(
            "main",
            "Catalog",
            "Items",
            "Catalogs",
            b"new descriptor",
            &search.owned_references,
        );
        assert!(pass.lookup(path, &search, &changed).is_none());
        assert!(pass
            .lookup(Path::new("Documents/Another.xml"), &search, &target)
            .is_none());
    }
}
