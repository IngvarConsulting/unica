//! Candidate XML and BSL inputs for one observed source root.
mod slots;
use memchr::memchr_iter;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use unica_metadata::identifier::is_1c_identifier;
use unica_source_designer::layout::{MetadataLayout, METADATA_KINDS};
use uuid::Uuid;

#[derive(Clone, Eq, Hash, PartialEq)]
enum Target {
    Name(&'static str, String),
    Id(Uuid),
}

#[derive(Deserialize, Serialize)]
struct SavedFile {
    digest: [u8; 32],
    names: Option<Vec<SavedTarget>>,
}

#[derive(Deserialize, Serialize)]
enum SavedTarget {
    Name(String, String),
    Id(String),
}

impl SavedTarget {
    fn target(self) -> Option<Target> {
        match self {
            Self::Name(kind, name) => Some(Target::Name(indexed_layout(&kind)?.tag, name)),
            Self::Id(raw) => Uuid::parse_str(&raw).ok().map(Target::Id),
        }
    }
}

/// Relative XML/BSL paths for one source root. The caller supplies the complete
/// snapshot and applies every file change before using a lookup. This index
/// retains no source text and does not establish that a snapshot is current.
#[derive(Default)]
pub struct ReferenceIndex {
    by_target: HashMap<Target, BTreeSet<Arc<Path>>>,
    by_file: HashMap<Arc<Path>, HashSet<Target>>,
    // A source that cannot be indexed still takes the ordinary exact path.
    uncertain: BTreeSet<Arc<Path>>,
    digests: HashMap<PathBuf, [u8; 32]>,
    // History is only a parsing cache. It never contributes to candidate
    // selection until the current retained bytes have been read and verified.
    history: HashMap<PathBuf, SavedFile>,
}

impl ReferenceIndex {
    pub fn from_history(bytes: &[u8]) -> Self {
        Self {
            history: serde_json::from_slice(bytes).unwrap_or_default(),
            ..Self::default()
        }
    }

    pub fn finish_verifying_history(&mut self) {
        self.history.clear();
    }

    pub fn snapshot(&self) -> serde_json::Result<Vec<u8>> {
        let files = self
            .digests
            .iter()
            .filter_map(|(path, digest)| {
                let name = path.to_str()?;
                let names = (!self.uncertain.contains(path.as_path())).then(|| {
                    self.by_file
                        .get(path.as_path())
                        .into_iter()
                        .flatten()
                        .map(|target| match target {
                            Target::Name(kind, name) => {
                                SavedTarget::Name((*kind).into(), name.clone())
                            }
                            Target::Id(id) => SavedTarget::Id(id.to_string()),
                        })
                        .collect()
                });
                Some((
                    name,
                    SavedFile {
                        digest: *digest,
                        names,
                    },
                ))
            })
            .collect::<HashMap<_, _>>();
        serde_json::to_vec(&files)
    }

    /// The external XML/BSL candidate scan is complete for this kind. The
    /// planner must still check the configuration root and owned files directly.
    pub fn supports_kind(kind: &str) -> bool {
        (QUALIFIED_KINDS.contains(&kind) || super::DESCRIPTOR_KINDS.contains(&kind))
            && indexed_layout(kind).is_some()
    }

    pub fn observed_digest(&self, path: &Path) -> Option<[u8; 32]> {
        self.digests.get(path).copied()
    }

    /// Index a new or changed file from the snapshot, replacing its old edges.
    pub fn replace(&mut self, relative: &Path, bytes: &[u8]) {
        self.remove(relative);
        if relative == Path::new("ConfigDumpInfo.xml") {
            return;
        }
        let Some(ext) = relative.extension().and_then(|ext| ext.to_str()) else {
            return;
        };
        let xml = ext.eq_ignore_ascii_case("xml");
        if !xml && !ext.eq_ignore_ascii_case("bsl") {
            return;
        }
        let digest = Sha256::digest(bytes).into();
        self.digests.insert(relative.to_owned(), digest);
        let names = match self
            .history
            .remove(relative)
            .filter(|saved| saved.digest == digest)
        {
            Some(SavedFile {
                names: Some(names), ..
            }) => names
                .into_iter()
                .map(SavedTarget::target)
                .collect::<Option<HashSet<_>>>(),
            Some(SavedFile { names: None, .. }) => None,
            None => std::str::from_utf8(bytes)
                .ok()
                .and_then(|text| file_edges(text, xml)),
        };
        let Some(names) = names else {
            self.uncertain.insert(Arc::from(relative));
            return;
        };
        if names.is_empty() {
            return;
        }
        let path: Arc<Path> = relative.into();
        for name in &names {
            self.by_target
                .entry(name.clone())
                .or_default()
                .insert(path.clone());
        }
        self.by_file.insert(path, names);
    }

    /// Forget a removed file, including any earlier undecodable version.
    pub fn remove(&mut self, relative: &Path) {
        self.digests.remove(relative);
        self.uncertain.remove(relative);
        if let Some(names) = self.by_file.remove(relative) {
            for name in names {
                if let Some(paths) = self.by_target.get_mut(&name) {
                    paths.remove(relative);
                    if paths.is_empty() {
                        self.by_target.remove(&name);
                    }
                }
            }
        }
    }

    /// Returns candidate files for a target with a covered reference vocabulary.
    pub fn candidates_for(&self, kind: &str, name: &str, ids: &[Uuid]) -> Option<BTreeSet<&Path>> {
        if !is_1c_identifier(name) || !Self::supports_kind(kind) {
            return None;
        }
        self.lookup(kind, name, ids)
    }

    fn lookup(&self, kind: &str, name: &str, ids: &[Uuid]) -> Option<BTreeSet<&Path>> {
        let layout = indexed_layout(kind)?;
        let keys = std::iter::once(Target::Name(layout.tag, name.to_lowercase()))
            .chain(ids.iter().copied().map(Target::Id));
        Some(
            keys.filter_map(|key| self.by_target.get(&key))
                .flatten()
                .chain(&self.uncertain)
                .map(Arc::as_ref)
                .collect(),
        )
    }
}

fn indexed_layout(kind: &str) -> Option<&'static MetadataLayout> {
    VOCABULARY
        .as_ref()?
        .kinds
        .iter()
        .copied()
        .find(|layout| layout.tag == kind)
}

struct Vocabulary {
    kinds: Vec<&'static MetadataLayout>,
    qualifiers: regex::RegexSet,
}

// Inclusion requires both a qualified exact matcher and a planner that does
// not look for names or IDs in other per-file slots. New kinds use the full
// scan until their representations have been examined.
const QUALIFIED_KINDS: &[&str] = &[
    "Catalog",
    "Document",
    "Enum",
    "Constant",
    "InformationRegister",
    "AccumulationRegister",
    "AccountingRegister",
    "ChartOfAccounts",
    "ChartOfCharacteristicTypes",
    "ChartOfCalculationTypes",
    "BusinessProcess",
    "Task",
    "ExchangePlan",
    "DocumentJournal",
    "Report",
    "DataProcessor",
    "ScheduledJob",
    "EventSubscription",
    "HTTPService",
    "WebService",
    "DefinedType",
    "DocumentNumerator",
    "SettingsStorage",
    "WSReference",
    "Language",
];

fn qualified_kind(layout: &MetadataLayout) -> Option<String> {
    let kind = unica_address::address::NodeKind::parse(layout.tag).ok()?;
    if (!QUALIFIED_KINDS.contains(&layout.tag) && !super::DESCRIPTOR_KINDS.contains(&layout.tag))
        || (unica_metadata::applicability::tracks_removal_reference_ids(kind)
            && !super::DESCRIPTOR_KINDS.contains(&layout.tag))
    {
        return None;
    }
    let name = "ReferenceTarget";
    let patterns = super::qualified_patterns(layout, name);
    let suffix = format!(".{name}");
    let mut aliases = BTreeSet::new();
    for pattern in patterns.iter() {
        let qualifier = pattern.strip_suffix(&suffix)?;
        if !is_1c_identifier(qualifier) {
            return None;
        }
        aliases.insert(regex::escape(qualifier));
    }
    Some(format!(
        r"(?i)\A(?:{})\z",
        aliases.into_iter().collect::<Vec<_>>().join("|")
    ))
}

static VOCABULARY: LazyLock<Option<Vocabulary>> = LazyLock::new(|| {
    let (kinds, expressions): (Vec<_>, Vec<_>) = METADATA_KINDS
        .iter()
        .filter_map(|kind| qualified_kind(kind).map(|expr| (kind, expr)))
        .unzip();
    let qualifiers = regex::RegexSet::new(expressions).ok()?;
    Some(Vocabulary { kinds, qualifiers })
});

fn file_edges(text: &str, xml: bool) -> Option<HashSet<Target>> {
    let vocabulary = VOCABULARY.as_ref()?;
    let mut names = HashSet::new();
    let inspect = |value: &str, names: &mut HashSet<Target>| {
        // Inspect every dot, including adjacent pairs in Catalog.Catalog.X.
        let delimiter = |ch: char| !(ch.is_alphanumeric() || ch == '_');
        for dot in memchr_iter(b'.', value.as_bytes()) {
            let prefix = value[..dot].rsplit(delimiter).next().unwrap_or_default();
            if !vocabulary.qualifiers.is_match(prefix) {
                continue;
            }
            let name = value[dot + 1..].split(delimiter).next().unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            if is_1c_identifier(name) {
                let name = name.to_lowercase();
                for kind in vocabulary.qualifiers.matches(prefix) {
                    names.insert(Target::Name(vocabulary.kinds[kind].tag, name.clone()));
                }
            } else if !name.is_ascii() {
                // The BSL matcher uses Unicode simple case folding, including
                // equivalents outside the metadata alphabet (such as ſ / S).
                return None;
            }
        }
        Some(())
    };
    if xml {
        let document = roxmltree::Document::parse(text.trim_start_matches('\u{feff}')).ok()?;
        for node in document.descendants().filter(roxmltree::Node::is_element) {
            slots::xml_targets(node, &mut names);
            for attribute in node.attributes() {
                inspect(attribute.value(), &mut names)?;
            }
            let mut parts = node
                .children()
                .filter(roxmltree::Node::is_text)
                .filter_map(|n| n.text());
            if let Some(first) = parts.next() {
                inspect(first, &mut names)?;
                if let Some(second) = parts.next() {
                    inspect(second, &mut names)?;
                    let mut joined = String::from(first);
                    joined.push_str(second);
                    for part in parts {
                        inspect(part, &mut names)?;
                        joined.push_str(part);
                    }
                    // Compositions accept simple content joined across comments,
                    // processing instructions and CDATA. The reference scanner
                    // can also match each individual text node above.
                    inspect(&joined, &mut names)?;
                }
            }
        }
    } else {
        inspect(text, &mut names)?;
        if let Some(function) = vocabulary
            .kinds
            .iter()
            .find(|kind| kind.tag == "FunctionalOption")
        {
            for (name, _) in super::functional_option_calls(text) {
                names.insert(Target::Name(function.tag, name.to_lowercase()));
            }
        }
        for (_, value) in super::joined_bsl_literals(text) {
            inspect(&value, &mut names)?;
        }
    }
    Some(names)
}
