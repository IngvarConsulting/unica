//! A completion answer in Unica's own terms: the names offered and the bytes
//! of the text the chosen one replaces. Plain data: nothing here parses code.

use std::ops::Range;

/// What an item is, in the editor's terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    Method,
    Function,
    Field,
    Variable,
    Class,
    Module,
    Property,
    Keyword,
    Punctuation,
    Snippet,
    Struct,
}

/// A method an item names, for its description on resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionMethod {
    pub name: String,
    /// The common module that exports it; `None` for this module's own.
    pub common_module: Option<String>,
    /// Catalog type ID for a platform member, including properties.
    pub platform_owner: Option<String>,
    /// Concrete metadata object when the catalog type is a template.
    pub applied_owner: Option<String>,
}

/// A candidate ranked below ordinary completion items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletionRecommendation {
    pub group: u8,
    pub reason: &'static str,
    pub source: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    /// An item-specific replacement when inserting the label alone is insufficient.
    pub edit: Option<CompletionEdit>,
    pub kind: CompletionKind,
    /// Orders items: the closer the name, the smaller.
    pub rank: u8,
    pub recommendation: Option<CompletionRecommendation>,
    pub detail: Option<String>,
    pub method: Option<CompletionMethod>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionEdit {
    pub replaces: Range<usize>,
    pub new_text: String,
    /// Alternative edit for clients that can place the cursor with a snippet.
    pub snippet_text: Option<String>,
    /// The spelling the client matches against the text covered by the edit.
    pub filter_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub items: Vec<CompletionItem>,
    /// List size before an opted-in client filter removed common module names.
    pub unfiltered_item_count: Option<usize>,
    /// The bytes of the text the chosen item replaces: the name typed so far.
    pub replaces: Range<usize>,
}
