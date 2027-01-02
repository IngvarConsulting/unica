//! Choice settings of existing application fields, separate from root properties.
use crate::{MetaCollection, MetadataKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberChoiceProperty {
    FoldersAndItems,
    Form,
    HistoryOnInput,
    QuickChoice,
    CreateOnInput,
}

impl MemberChoiceProperty {
    pub const ALL: &'static [Self] = &[
        Self::FoldersAndItems,
        Self::Form,
        Self::HistoryOnInput,
        Self::QuickChoice,
        Self::CreateOnInput,
    ];
    pub const fn argument(self) -> &'static str {
        match self {
            Self::FoldersAndItems => "choiceFoldersAndItems",
            Self::Form => "choiceForm",
            Self::HistoryOnInput => "choiceHistoryOnInput",
            Self::QuickChoice => "quickChoice",
            Self::CreateOnInput => "createOnInput",
        }
    }
    pub const fn public_name(self) -> &'static str {
        match self {
            Self::FoldersAndItems => "ChoiceFoldersAndItems",
            Self::Form => "ChoiceForm",
            Self::HistoryOnInput => "ChoiceHistoryOnInput",
            Self::QuickChoice => "QuickChoice",
            Self::CreateOnInput => "CreateOnInput",
        }
    }
    pub const fn values(self) -> Option<&'static [&'static str]> {
        match self {
            Self::FoldersAndItems => Some(&["Items", "Folders", "FoldersAndItems"]),
            Self::HistoryOnInput => Some(&["Auto", "DontUse"]),
            Self::QuickChoice | Self::CreateOnInput => Some(&["Auto", "Use", "DontUse"]),
            Self::Form => None,
        }
    }
    pub fn applies_to_reference(self, table: Option<&str>) -> bool {
        match table.and_then(|name| name.split_once('.')) {
            Some(("Catalog", name)) => !name.is_empty() && !name.contains('.'),
            Some(("Document", name)) => {
                self != Self::FoldersAndItems && !name.is_empty() && !name.contains('.')
            }
            _ => false,
        }
    }

    pub fn accepts(self, value: &str) -> bool {
        self.values().is_none_or(|values| values.contains(&value))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MemberChoiceChanges(pub Vec<(MemberChoiceProperty, String)>);

pub fn narrow_member_choice_schema(schema: &mut serde_json::Value, ty: &serde_json::Value) {
    let table = match ty["variants"].as_array().map(Vec::as_slice) {
        Some([variant]) if variant["kind"] == "reference" => variant["metadataPath"].as_str(),
        _ => None,
    };
    if let Some(fields) = schema
        .pointer_mut("/properties/values/properties")
        .and_then(serde_json::Value::as_object_mut)
    {
        for &property in MemberChoiceProperty::ALL {
            if property != MemberChoiceProperty::Form && !property.applies_to_reference(table) {
                fields.remove(property.argument());
            }
        }
    }
}

/// This slice supports configuration Catalog/Document fields and independent
/// information-register fields. Numeric accumulation resources are outside it.
pub fn member_choice_site(
    owner: MetadataKind,
    collection: MetaCollection,
    in_section: bool,
) -> bool {
    match (owner, collection) {
        (MetadataKind::Catalog | MetadataKind::Document, MetaCollection::Attributes) => true,
        (
            MetadataKind::InformationRegister,
            MetaCollection::Attributes | MetaCollection::Dimensions | MetaCollection::Resources,
        ) => !in_section,
        _ => false,
    }
}
