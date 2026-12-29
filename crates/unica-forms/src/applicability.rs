use unica_address::address::AddressSegment;
use unica_address::address::NodeKind;
use unica_metadata::site::{metadata_collection_matches, MetadataSiteExt};
use unica_metadata::MetaCollection;
use unica_source_contract::context::OperationSite;
use unica_source_contract::route::RouteClass;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationApplicability {
    Form,
    FormAttribute,
    FormProperties,
    FormEvent,
    FormItem,
    FormItemContainer,
    MetadataForms,
    /// An owner with forms, or the configuration root with its form slots.
    FormSlots,
}
impl OperationApplicability {
    pub const fn shape(self) -> &'static str {
        match self {
            Self::MetadataForms => "`Kind.Name` of a kind with forms",
            Self::FormSlots => {
                "`Kind.Name` of a kind with forms, or `Configuration` of a configuration"
            }
            Self::Form => "`Kind.Name.Form.F`",
            Self::FormAttribute => "`Kind.Name.Form.F.Attribute.A`",
            Self::FormProperties => {
                "`Kind.Name.Form.F` or `Kind.Name.Form.F.Attribute.A.Column.C` of a ValueTable"
            }
            Self::FormItemContainer => "`Kind.Name.Form.F[.Item.I…]`",
            Self::FormItem => "`Kind.Name.Form.F.Item.I`",
            Self::FormEvent => "`Kind.Name.Form.F[.Item.I…].Event.E`",
        }
    }
    pub fn matches(self, site: &OperationSite<'_>) -> bool {
        let segments = site.segments();
        match self {
            Self::MetadataForms => site.metadata_owner_with(MetaCollection::Forms),
            Self::FormSlots => {
                site.metadata_owner_with(MetaCollection::Forms)
                    || (site.route() == RouteClass::Configuration
                        && site.source().kind()
                            == unica_source_contract::SourceSetKind::Configuration)
            }
            Self::FormAttribute => site.route() == RouteClass::Form && is_form_attribute(segments),
            Self::FormProperties => {
                site.route() == RouteClass::Form
                    && (site
                        .form_items(segments)
                        .is_some_and(|items| items.is_empty())
                        || is_form_column(segments))
            }
            Self::Form => {
                site.route() == RouteClass::Form
                    && site
                        .form_items(segments)
                        .is_some_and(|items| items.is_empty())
            }
            Self::FormItemContainer => site.form_items(segments).is_some(),
            Self::FormItem => site
                .form_items(segments)
                .is_some_and(|items| !items.is_empty()),
            Self::FormEvent => match segments {
                [path @ .., event] => {
                    event.kind() == NodeKind::Event
                        && event.name().is_some()
                        && site.form_items(path).is_some()
                }
                [] => false,
            },
        }
    }
}
trait SiteExt {
    fn form_items<'s>(&self, segments: &'s [AddressSegment]) -> Option<&'s [AddressSegment]>;
}
impl SiteExt for OperationSite<'_> {
    /// Адрес формы или одного именованного элемента: `Owner.X.Form.F[.Item.A]`
    /// даёт сегменты `Item` после формы (пустые у самой формы). `None` —
    /// `segments` не такой адрес или маршрут не формы.
    fn form_items<'s>(&self, segments: &'s [AddressSegment]) -> Option<&'s [AddressSegment]> {
        match segments {
            [owner, form, items @ ..]
                if self.route() == RouteClass::Form
                    && owner.name().is_some()
                    && form.kind() == NodeKind::Form
                    && form.name().is_some()
                    && has_forms(owner.kind())
                    && items.len() <= 1
                    && items
                        .iter()
                        .all(|item| item.kind() == NodeKind::Item && item.name().is_some()) =>
            {
                Some(items)
            }
            _ => None,
        }
    }
}

fn has_forms(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::ExternalDataProcessor | NodeKind::ExternalReport
    ) || metadata_collection_matches(kind, MetaCollection::Forms)
}

/// Exact data-column address; visual columns use Item and are a different profile.
pub fn is_form_column(segments: &[AddressSegment]) -> bool {
    matches!(segments, [owner, form, attribute, column]
        if owner.name().is_some() && has_forms(owner.kind())
        && form.kind() == NodeKind::Form && form.name().is_some()
        && attribute.kind() == NodeKind::Attribute && attribute.name().is_some()
        && column.kind() == NodeKind::Column && column.name().is_some())
}

/// A data attribute of an owned form; an Item is a visual element.
pub fn is_form_attribute(segments: &[AddressSegment]) -> bool {
    matches!(segments, [owner, form, attribute]
        if owner.name().is_some() && has_forms(owner.kind())
        && form.kind() == NodeKind::Form && form.name().is_some()
        && attribute.kind() == NodeKind::Attribute && attribute.name().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use unica_address::address::QualifiedAddress;
    use unica_source_contract::context::SourceSetTraits;
    use unica_source_contract::{SourceProfile, SourceSetKind};

    #[test]
    fn column_creation_requires_the_named_form_attribute_parent() {
        let source = SourceSetTraits::from_profiles(
            SourceSetKind::Configuration,
            Some(SourceProfile::PlatformXml8_3_27Format2_20),
            SourceProfile::PlatformXml8_3_27Format2_20,
        );
        for (address, expected) in [
            ("main:Catalog.Items.Form.Main.Attribute.Rows", true),
            ("main:Document.Order.Form.Main.Attribute.Rows", true),
            ("main:Catalog.Items.Form.Main", false),
            ("main:Catalog.Items.Form.Main.Attribute", false),
            ("main:Catalog.Items.Form.Main.Attribute.Rows.Column", false),
            (
                "main:Catalog.Items.Form.Main.Attribute.Rows.Column.Value",
                false,
            ),
            ("main:Catalog.Items.Form.Main.Item.Rows", false),
            ("main:Catalog.Items.Attribute.Rows", false),
            ("main:DefinedType.Items.Form.Main.Attribute.Rows", false),
        ] {
            let at = QualifiedAddress::parse(address).unwrap();
            let site = OperationSite::from_route(&at, source, RouteClass::Form);
            assert_eq!(
                OperationApplicability::FormAttribute.matches(&site),
                expected,
                "{address}"
            );
            let other_route = OperationSite::from_route(&at, source, RouteClass::Metadata);
            assert!(!OperationApplicability::FormAttribute.matches(&other_route));
        }
    }
}
