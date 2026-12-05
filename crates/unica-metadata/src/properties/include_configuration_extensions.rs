//! `IncludeConfigurationExtensions`: the ExchangePlan flag.
use super::*;

pub(super) const SPEC: MetadataPropertySpec = property(
    "IncludeConfigurationExtensions",
    MetaPropertyKey::IncludeConfigurationExtensions,
    MetaPropertyValueKind::Boolean,
    &[MetadataKind::ExchangePlan],
);
