//! Per-file candidate indices for the reference scan of `object.remove`.
//! A hit always needs the ordinary matcher to determine its meaning and location.

use super::{is_reference_word_char, MetaRemoveSearch};
use memchr::{memchr_iter, memmem};
use std::mem::{size_of, size_of_val};
use std::sync::LazyLock;

// resource-limit: object-remove.bsl-filter-words
// class: retention
// unit: count
// scope: file
// value: 128
// resource: Число 64-битных слов фильтра одного модуля BSL.
// status: unproven
// origin: #2168
// problem: Размер фильтра растёт с длиной модуля.
// on-reach: размер фильтра остаётся постоянным; возможные совпадения проверяет полный поиск
const MAX_FILTER_WORDS: usize = 128;
// resource-limit: object-remove.xml-qualified-pairs
// class: retention
// unit: count
// scope: file
// value: 128
// resource: Число различных ключей вида квалификатор.имя в индексе одного XML-файла.
// status: unproven
// origin: #2168
// problem: Большое число разных ссылок увеличивает объём индекса.
// on-reach: если ключей больше предела, файл целиком проверяет обычный поиск
const MAX_XML_PAIRS: usize = 128;
// resource-limit: object-remove.reference-index-input-bytes
// class: step
// unit: bytes
// scope: file
// value: 1048576
// resource: Объём одного файла для построения индекса кандидатов.
// status: unproven
// origin: #2168
// problem: Индексирование крупного файла увеличивает время первого поиска.
// on-reach: при превышении предела обычный поиск проверяет файл полностью
const MAX_INDEXED_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Input {
    Xml,
    Bsl,
}

/// XML keeps qualified pairs, BSL keeps a Bloom filter of whole words.
/// Its caller owns the proof that the bytes still match the indexed version.
#[derive(Clone, Debug)]
pub struct RemovalWordIndex(Entries);

#[derive(Clone, Debug)]
enum Entries {
    XmlPairs(Box<[u64]>),
    BslWords(Box<[u64]>),
    Unindexed,
}

impl RemovalWordIndex {
    pub fn xml(text: &str) -> Self {
        let raw = text.as_bytes();
        // Character references and adjacent CDATA can form a qualified name
        // missing from the raw bytes. Predefined entities introduce punctuation,
        // and XML whitespace normalization cannot create a word or a dot.
        // If parsing fails the reference scanner matches the raw text instead.
        if raw.len() > MAX_INDEXED_BYTES
            || memmem::find(raw, b"&#").is_some()
            || memmem::find(raw, b"<![CDATA[").is_some()
        {
            return Self(Entries::Unindexed);
        }

        let mut pairs = Vec::new();
        for pair in memchr_iter(b'.', raw).filter_map(|dot| qualified_pair(text, dot)) {
            pairs.push(pair_hash(pair));
            // Sorting batches bounds scratch space even for a file repeating
            // the same few references. Retain an index only if all pairs fit.
            if pairs.len() == 2 * MAX_XML_PAIRS {
                pairs.sort_unstable();
                pairs.dedup();
                if pairs.len() > MAX_XML_PAIRS {
                    return Self(Entries::Unindexed);
                }
            }
        }
        let pairs = unique(pairs);
        if pairs.len() > MAX_XML_PAIRS {
            return Self(Entries::Unindexed);
        }
        Self(Entries::XmlPairs(pairs.into_boxed_slice()))
    }

    pub fn bsl(text: &str) -> Self {
        if text.len() > MAX_INDEXED_BYTES {
            return Self(Entries::Unindexed);
        }
        let words = text
            .len()
            .div_ceil(128)
            .clamp(1, MAX_FILTER_WORDS)
            .next_power_of_two();
        let mut bits = vec![0; words].into_boxed_slice();
        let mut hash = None;
        for ch in text.chars().chain(std::iter::once(' ')) {
            let basic = basic_word_char(ch);
            if !basic && !ch.is_ascii() && is_unindexed_case_variant(ch) {
                return Self(Entries::Unindexed);
            }
            if basic || is_reference_word_char(ch) {
                hash = Some(hash_word_char(hash.unwrap_or(WORD_HASH_SEED), ch));
            } else if let Some(word) = hash.take() {
                for bit in bsl_positions(words, word) {
                    bits[bit / 64] |= 1 << (bit % 64);
                }
            }
        }
        Self(Entries::BslWords(bits))
    }

    pub fn estimated_bytes(&self) -> usize {
        size_of::<Self>()
            + match &self.0 {
                Entries::XmlPairs(keys) | Entries::BslWords(keys) => size_of_val(keys.as_ref()),
                Entries::Unindexed => 0,
            }
    }

    /// A negative applies only to `meta_remove_references`. Composition cleanup,
    /// access restrictions and form command groups have their own matches.
    pub fn may_reference(&self, search: &MetaRemoveSearch) -> bool {
        match &self.0 {
            Entries::XmlPairs(pairs) => {
                let contains = |key| pairs.binary_search(&key).is_ok();
                !search.owned_references.is_empty()
                    || search.patterns.required_keys.may_occur(contains)
                    || search.query_patterns.required_keys.may_occur(contains)
            }
            Entries::BslWords(bits) => search.bsl_patterns.required_keys.may_occur(|hash| {
                bsl_positions(bits.len(), hash)
                    .iter()
                    .all(|bit| bits[bit / 64] & (1 << (bit % 64)) != 0)
            }),
            Entries::Unindexed => true,
        }
    }
}

// Every dot of a chain supplies an edge, including both A.B and B.C in A.B.C.
// The exact XML matcher uses these same identifier boundaries on its literals.
fn qualified_pair(text: &str, dot: usize) -> Option<&str> {
    let start = text[..dot].trim_end_matches(is_reference_word_char).len();
    let end = text.len()
        - text[dot + 1..]
            .trim_start_matches(is_reference_word_char)
            .len();
    (start < dot && end > dot + 1).then(|| &text[start..end])
}

fn pair_hash(pair: &str) -> u64 {
    // Collisions only nominate additional files for the ordinary matcher.
    pair.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

fn bsl_positions(words: usize, hash: u64) -> [usize; 2] {
    let mask = words * 64 - 1;
    [hash as usize & mask, (hash >> 32) as usize & mask]
}

/// At least one key per alternative must be present for that literal to
/// match. An alternative with no provable key requires the ordinary scan.
pub(super) struct RequiredKeys(Option<Vec<u64>>);

impl RequiredKeys {
    pub(super) fn from_patterns(patterns: &[String], input: Input) -> Self {
        let hashes: Option<Vec<_>> = patterns
            .iter()
            .map(|pattern| match input {
                Input::Xml => memchr_iter(b'.', pattern.as_bytes())
                    .find_map(|dot| qualified_pair(pattern, dot))
                    .map(pair_hash),
                // ASCII punctuation in a BSL literal is invariant under regex case
                // folding. The final component is usually the object's name.
                Input::Bsl => pattern
                    .rsplit(|ch: char| ch.is_ascii() && !is_reference_word_char(ch))
                    .find(|word| !word.is_empty() && word.chars().all(basic_word_char))
                    .map(word_hash),
            })
            .collect();
        Self(hashes.map(unique))
    }

    pub(super) fn extend(&mut self, other: Self) {
        self.0 = self.0.take().zip(other.0).map(|(mut keys, added)| {
            keys.extend(added);
            unique(keys)
        });
    }

    fn may_occur(&self, contains: impl Fn(u64) -> bool) -> bool {
        self.0
            .as_ref()
            .is_none_or(|keys| keys.iter().copied().any(contains))
    }
}

fn unique(mut hashes: Vec<u64>) -> Vec<u64> {
    hashes.sort_unstable();
    hashes.dedup();
    hashes
}

fn basic_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | 'А'..='я' | 'Ё' | 'ё')
}

fn is_unindexed_case_variant(ch: char) -> bool {
    // Ask the exact matcher's regex engine about exceptional equivalents such
    // as K/K, ſ/S and historical Cyrillic letters. Arbitrary other scripts can
    // occur in the file without affecting a probe from the indexed alphabet.
    static BASIC_CASE_CLASS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new("(?i:[a-zа-яё])").expect("literal identifier class"));
    BASIC_CASE_CLASS.is_match(ch.encode_utf8(&mut [0; 4]))
}

const WORD_HASH_SEED: u64 = 0xcbf29ce484222325;

fn word_hash(word: &str) -> u64 {
    word.chars().fold(WORD_HASH_SEED, hash_word_char)
}

fn hash_word_char(hash: u64, ch: char) -> u64 {
    let folded = match ch {
        'A'..='Z' => ch.to_ascii_lowercase() as u32,
        'А'..='Я' => ch as u32 + ('а' as u32 - 'А' as u32),
        'Ё' => 'ё' as u32,
        _ => ch as u32,
    };
    (hash ^ u64::from(folded)).wrapping_mul(0x100000001b3)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remove::{meta_remove_references, meta_remove_searches};
    use std::path::Path;

    fn assert_bsl_hit(search: &MetaRemoveSearch, text: &str) {
        let module = Path::new("CommonModules/Calls/Ext/Module.bsl");
        assert!(
            !meta_remove_references("main", module, text, search).is_empty(),
            "{text}"
        );
        assert!(RemovalWordIndex::bsl(text).may_reference(search), "{text}");
    }

    #[test]
    fn bsl_probes_follow_the_actual_literals_and_case_insensitive_matcher() {
        for (name, pattern, text) in [
            ("Счёт_2", "Счёт_2.", "сЧЁТ_2.Прочитать()"),
            ("Key", "Key.", "Key.Run()"),
            ("Set", "Set.", "ſET.Run()"),
            ("Σ", "Σ.", "ς.Run()"),
            ("Вход", "Вход.", "ᲀход.Прочитать()"),
            ("Мод", "Мод.", "(Мод.Процедура())"),
        ] {
            let search = MetaRemoveSearch::new(name, &[pattern.into()], &[]);
            assert_bsl_hit(&search, text);
        }
        let overlapping = MetaRemoveSearch::new("Part", &["Part.".into(), "LongPart.".into()], &[]);
        assert_bsl_hit(&overlapping, "LONGPART.Run()");
        let ordinary = MetaRemoveSearch::new("Other", &["Other.".into()], &[]);
        assert!(!RemovalWordIndex::bsl("Мод.Вызов();").may_reference(&ordinary));
    }

    #[test]
    fn short_generated_type_uses_the_childs_name_without_the_removed_owner() {
        let service = br#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses">
          <IntegrationService><Properties><Name>Bus</Name></Properties><ChildObjects>
          <IntegrationServiceChannel><Properties><Name>Inbox</Name></Properties></IntegrationServiceChannel>
          </ChildObjects></IntegrationService></MetaDataObject>"#;
        let (_, code) =
            meta_remove_searches("IntegrationService", "Bus", "IntegrationServices", service)
                .unwrap();
        assert_bsl_hit(&code, r#"Тип("КаналСервисаИнтеграцииМенеджер.iNbOx");"#);
        assert_bsl_hit(&code, r#"Type("IntegrationServiceChannelManager.INBOX");"#);
        assert!(!RemovalWordIndex::bsl("").may_reference(&code));
    }

    #[test]
    fn xml_candidates_cover_decoded_values_and_search_specific_alternatives() {
        let xml = Path::new("Documents/Order.xml");
        let search = MetaRemoveSearch::new(
            "Units",
            &["CatalogRef.Units".into()],
            &["Справочник.Units".into()],
        );
        for value in [
            "CatalogRef.Units",
            "CatalogRef.&#85;nits",
            "CatalogRef.Un<![CDATA[its]]>",
        ] {
            let text = format!("<Document><Type>{value}</Type></Document>");
            assert!(!meta_remove_references("main", xml, &text, &search).is_empty());
            assert!(RemovalWordIndex::xml(&text).may_reference(&search));
        }
        let alternatives = MetaRemoveSearch::new(
            "Part",
            &["CatalogRef.LongPart".into()],
            &["Table.Other".into()],
        );
        for text in [
            "<Type>CatalogRef.LongPart</Type>",
            "<query>Table.Other</query>",
        ] {
            assert!(RemovalWordIndex::xml(text).may_reference(&alternatives));
        }
        assert!(!RemovalWordIndex::xml("<Type>Different</Type>").may_reference(&search));
    }

    #[test]
    fn xml_comments_separate_text_nodes_but_cdata_can_complete_a_word() {
        let path = Path::new("Documents/Order.xml");
        let search = MetaRemoveSearch::new("Units", &["CatalogRef.Units".into()], &[]);
        // The attribute satisfies the raw name prefilter in all three cases.
        // Only the content of Type could match the actual reference.
        for (content, matches) in [
            ("CatalogRef.Un<!-- keep -->its", false),
            ("CatalogRef.Units<!-- keep -->Extra", true),
            ("CatalogRef.Un<![CDATA[its]]>Extra", false),
            ("CatalogRef.Un<![CDATA[its]]>", true),
        ] {
            let xml = format!(r#"<Doc marker="LongUnitsLabel"><Type>{content}</Type></Doc>"#);
            let found = !meta_remove_references("main", path, &xml, &search).is_empty();
            assert_eq!(found, matches, "{content}");
            assert!(
                !found || RemovalWordIndex::xml(&xml).may_reference(&search),
                "{content}"
            );
        }
    }

    #[test]
    fn xml_edges_distinguish_objects_with_the_same_unqualified_name() {
        let search = MetaRemoveSearch::new("Счёт", &["Catalog.Счёт".into()], &[]);
        let separate = "<Doc>Catalog.Другой Document.Счёт Catalog.Счётчик</Doc>";
        assert!(!RemovalWordIndex::xml(separate).may_reference(&search));

        // A node may hold a longer path or even occur in a damaged source.
        for text in [
            "<Doc>(Data.Catalog.Счёт.Attribute.Code)</Doc>",
            "<Doc damaged='Catalog.Счёт'",
        ] {
            assert!(
                !meta_remove_references("main", Path::new("Other.xml"), text, &search).is_empty()
            );
            assert!(RemovalWordIndex::xml(text).may_reference(&search));
        }
    }

    #[test]
    fn an_unqualified_uuid_alternative_requires_the_xml_scan() {
        let uuid = "91507efe-fa31-4a10-aa9d-a2914b2b197e";
        let search = MetaRemoveSearch::new("Probe", &["Sequence.Probe".into(), uuid.into()], &[]);
        let text = format!("<Item>{uuid}</Item>");
        assert!(RemovalWordIndex::xml(&text).may_reference(&search));
    }

    #[test]
    fn an_xml_file_with_too_many_distinct_edges_falls_back_as_a_whole() {
        let text = (0..=MAX_XML_PAIRS)
            .map(|n| format!("Document.Name{n} "))
            .collect::<String>();
        let unknown = MetaRemoveSearch::new("Other", &["Catalog.Other".into()], &[]);
        assert!(RemovalWordIndex::xml(&text).may_reference(&unknown));
        let repeated = "Document.Name ".repeat(3 * MAX_XML_PAIRS);
        assert!(!RemovalWordIndex::xml(&repeated).may_reference(&unknown));
    }

    #[test]
    fn a_trailing_dot_admits_the_next_identifier_without_weakening_the_previous_boundary() {
        let search = MetaRemoveSearch::new("Bus", &["Bus.".into(), "Service.Bus".into()], &[]);
        for text in ["Bus.Read()", "Service.BUS", "BUS._field", "(bus.Ёмкость)"] {
            assert_bsl_hit(&search, text);
        }
        let path = Path::new("Modules/Service.bsl");
        assert!(
            meta_remove_references("main", path, "Service.BusExtra; SubBus.Read()", &search)
                .is_empty()
        );
    }

    #[test]
    fn unindexable_literals_and_oversized_files_use_the_reference_scan() {
        let search = MetaRemoveSearch::new("", &["()".into()], &[]);
        assert!(RemovalWordIndex::bsl("").may_reference(&search));
        let ordinary = MetaRemoveSearch::new("X", &["Type.X".into()], &[]);
        let text = " ".repeat(MAX_INDEXED_BYTES + 1);
        for index in [RemovalWordIndex::xml(&text), RemovalWordIndex::bsl(&text)] {
            assert!(index.may_reference(&ordinary));
            assert_eq!(index.estimated_bytes(), size_of::<RemovalWordIndex>());
        }
    }
}
