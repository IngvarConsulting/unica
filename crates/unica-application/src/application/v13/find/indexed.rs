//! Precomputed search facts for confirmed layout descriptors. The caller
//! supplies addresses bound to the source set and its current owner.
use super::{
    bounded_levenshtein, direct_score, normalize, FindCandidate, FindFactKind, NameRanker,
    NEAREST_BOUND,
};

/// One descriptor and all its fields share a single string buffer. Only
/// the path needs a second spelling: the caller already owns the original
/// names and synonym. Byte offsets come only from complete string appends.
pub struct NameKeys {
    text: String,
    path_end: usize,
    folded_path_end: usize,
    synonym_end: usize,
    owner_end: usize,
    fields: Vec<usize>,
}

impl NameKeys {
    pub fn new(path: String, name: &str, synonym: Option<&str>) -> Self {
        let path_end = path.len();
        let mut text = path;
        let folded = normalize(&text);
        text.push_str(&folded);
        let folded_path_end = text.len();
        if let Some(value) = distinct_synonym(name, synonym) {
            text.push_str(&normalize(value));
        }
        let synonym_end = text.len();
        text.push_str(&normalize(name));
        let owner_end = text.len();
        Self {
            text,
            path_end,
            folded_path_end,
            synonym_end,
            owner_end,
            fields: Vec::new(),
        }
    }

    pub fn push_field(&mut self, name: &str) {
        self.text.push_str(&normalize(name));
        self.fields.push(self.text.len());
    }

    pub fn compact(&mut self) {
        self.text.shrink_to_fit();
        self.fields.shrink_to_fit();
    }

    pub fn owner<'a>(&'a self, name: &'a str, synonym: Option<&'a str>) -> IndexedName<'a> {
        let synonym = distinct_synonym(name, synonym);
        let folded_name = &self.text[self.synonym_end..self.owner_end];
        let folded_synonym = &self.text[self.folded_path_end..self.synonym_end];
        debug_assert_eq!(folded_name, normalize(name));
        debug_assert_eq!(folded_synonym, normalize(synonym.unwrap_or_default()));
        IndexedName {
            keys: self,
            name,
            folded_name,
            synonym,
            folded_synonym: synonym.map(|_| folded_synonym),
        }
    }

    /// Ordinals are assigned before filtering invalid or duplicate addresses.
    pub fn field<'a>(&'a self, ordinal: usize, name: &'a str) -> Option<IndexedName<'a>> {
        let end = *self.fields.get(ordinal)?;
        let start = if ordinal == 0 {
            self.owner_end
        } else {
            self.fields[ordinal - 1]
        };
        let folded_name = &self.text[start..end];
        debug_assert_eq!(folded_name, normalize(name));
        Some(IndexedName {
            keys: self,
            name,
            folded_name,
            synonym: None,
            folded_synonym: None,
        })
    }
}

fn distinct_synonym<'a>(name: &str, synonym: Option<&'a str>) -> Option<&'a str> {
    synonym.filter(|value| !value.is_empty() && *value != name)
}

#[derive(Clone, Copy)]
pub struct IndexedName<'a> {
    keys: &'a NameKeys,
    name: &'a str,
    folded_name: &'a str,
    synonym: Option<&'a str>,
    folded_synonym: Option<&'a str>,
}

impl<'a> IndexedName<'a> {
    fn title(self) -> &'a str {
        self.synonym.unwrap_or(self.name)
    }

    // Same identity accounting as FindDocument::new with Name, ExportPath
    // and an optional Synonym. Address and Kind count as both data and facts.
    pub fn estimated_identity_bytes(self, at: &str, kind: &str) -> usize {
        [
            at.len(),
            kind.len(),
            self.title().len(),
            self.name.len(),
            self.keys.path_end,
            self.synonym.map_or(0, str::len),
            at.len(),
            kind.len(),
        ]
        .into_iter()
        .fold(0, usize::saturating_add)
    }
}

impl NameRanker {
    pub fn offer_indexed(&mut self, at: &str, kind: &str, entry: IndexedName<'_>) {
        self.offer_folded(at, kind, entry, &normalize(at))
    }
    pub fn offer_folded(&mut self, at: &str, kind: &str, entry: IndexedName<'_>, address: &str) {
        if !self.eligible(at, kind) {
            return;
        }

        // Lowercasing may depend on neighbours (e.g. Greek final sigma).
        debug_assert_eq!(address, normalize(at));
        let name = entry.folded_name;
        let facts = [
            (FindFactKind::Name, Some(name)),
            (
                FindFactKind::ExportPath,
                Some(&entry.keys.text[entry.keys.path_end..entry.keys.folded_path_end]),
            ),
            (FindFactKind::Synonym, entry.folded_synonym),
            (FindFactKind::Address, Some(address)),
            (FindFactKind::Kind, Some(self.repeated.kind.get(kind))),
        ];
        let direct = facts
            .into_iter()
            .filter_map(|(origin, value)| {
                direct_score(origin, value?, &self.query).map(|score| (score, origin))
            })
            .min_by_key(|&(score, _)| score);
        let candidate = |reason| FindCandidate {
            at: at.to_owned(),
            kind: kind.to_owned(),
            title: entry.title().to_owned(),
            path: Some(entry.keys.text[..entry.keys.path_end].to_owned()),
            reason,
        };
        if let Some((score, origin)) = direct {
            self.admit_direct(score, candidate(origin.reason().to_string()));
        } else if self.suggesting && self.nearest_query.len() <= NEAREST_BOUND {
            let closest = [(FindFactKind::Name, name), (FindFactKind::Address, address)]
                .into_iter()
                .filter_map(|(origin, value)| {
                    bounded_levenshtein(&self.nearest_query, value).map(|score| (score, origin))
                })
                .min_by_key(|&(score, _)| score);
            if let Some((score, origin)) = closest {
                self.admit(score, candidate(format!("nearest:{}", origin.reason())));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{FindDocument, FindFact, FindRequest, QualifiedAddress};
    use super::*;

    #[test]
    fn compact_index_uses_folded_utf8_offsets_across_fields() {
        let path = "Справочники/İ.xml";
        let mut keys = NameKeys::new(path.to_string(), "İ", Some("ΕΛΛΑΣ"));
        for field in ["İ", "ΟΣ", "Валюта"] {
            keys.push_field(field);
        }
        keys.compact();
        let owner = keys.owner("İ", Some("ΕΛΛΑΣ"));
        assert_eq!(owner.folded_name, "i\u{307}");
        assert_eq!(owner.folded_synonym, Some("ελλας"));
        for (i, (name, folded)) in [("İ", "i\u{307}"), ("ΟΣ", "ος"), ("Валюта", "валюта")]
            .into_iter()
            .enumerate()
        {
            let item = keys.field(i, name).unwrap();
            assert_eq!(item.folded_name, folded);
            assert_eq!(item.title(), name);
            assert!(item.folded_synonym.is_none());
            assert_eq!(&item.keys.text[..item.keys.path_end], path);
        }
        assert!(keys.field(3, "Missing").is_none());
    }

    /// rule: INV.WIRE.SEARCH-CORPUS
    #[test]
    fn indexed_and_streamed_names_share_order_evidence_and_capacity() {
        let docs = [
            ("other:Catalog.A", "Catalog", "A", "A", "Catalogs/A.xml"),
            (
                "main:Catalog.Items",
                "Catalog",
                "Items",
                "База",
                "Catalogs/Items.xml",
            ),
            (
                "main:Catalog.Items.Attribute.ΟΣ",
                "Attribute",
                "ΟΣ",
                "",
                "Catalogs/Items.xml",
            ),
            (
                "main:Catalog.Склад",
                "Catalog",
                "Склад",
                "СКЛАД",
                "Catalogs/Склад.xml",
            ),
        ];
        for query in [
            "Items",
            "Itmes",
            "other:catalog.a",
            "БАЗА",
            "склад",
            "ΟΣ",
            "Каталог",
            "C:/src/Catalogs/Items.xml",
            "Catalog",
            "main:catalog.items.attribute.ΟΣ",
            "x".repeat(33).as_str(),
        ] {
            let request = FindRequest::new(query).unwrap();
            let scoped = request
                .clone()
                .with_scope(QualifiedAddress::parse("main:Catalog.Items").unwrap())
                .with_kind("Catalog")
                .unwrap();
            for request in [request, scoped] {
                for after in [None, Some((0, "main:Catalog.Items".to_string()))] {
                    let make = || {
                        NameRanker::new(
                            request.clone(),
                            docs.map(|d| d.0.to_owned()),
                            1,
                            after.clone(),
                        )
                    };
                    let mut reference = make();
                    let mut indexed = make();
                    let mut mixed = make();
                    for (i, (at, kind, name, synonym, path)) in docs.into_iter().enumerate() {
                        let mut facts = vec![
                            FindFact::new(FindFactKind::Name, name),
                            FindFact::new(FindFactKind::ExportPath, path),
                        ];
                        if !synonym.is_empty() && synonym != name {
                            facts.push(FindFact::new(FindFactKind::Synonym, synonym));
                        }
                        let title = if synonym.is_empty() { name } else { synonym };
                        let doc = FindDocument::new(at, kind, title, facts).with_path(path);
                        let keys = NameKeys::new(path.to_string(), name, Some(synonym));
                        let entry = keys.owner(name, Some(synonym));
                        assert_eq!(
                            doc.estimated_identity_bytes(),
                            entry.estimated_identity_bytes(at, kind)
                        );
                        indexed.offer_indexed(at, kind, entry);
                        if i % 2 == 0 {
                            mixed.offer(doc.clone());
                        } else {
                            mixed.offer_indexed(at, kind, entry);
                        }
                        reference.offer(doc);
                    }
                    assert_eq!(indexed.watched_presence(), reference.watched_presence());
                    assert_eq!(mixed.watched_presence(), reference.watched_presence());
                    let expected = reference.finish();
                    assert_eq!(indexed.finish(), expected, "indexed {query}");
                    assert_eq!(mixed.finish(), expected, "mixed {query}");
                }
            }
        }
    }
}
