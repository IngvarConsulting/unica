use crate::descriptor_operations::PropertiesSite;
use crate::site::{metadata_collection_matches, MetadataSiteExt};
use crate::MetaCollection;
use unica_address::address::{AddressSegment, NodeKind};
use unica_source_contract::context::OperationSite;
use unica_source_contract::route::RouteClass;
use unica_source_contract::SourceSetKind;

/// These roots must have no incoming references, including compositions and code.
pub fn requires_unreferenced_removal(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::CommonAttribute
            | NodeKind::CommonCommand
            | NodeKind::CommonPicture
            | NodeKind::FunctionalOption
            | NodeKind::FunctionalOptionsParameter
            | NodeKind::Style
            | NodeKind::StyleItem
            | NodeKind::PaletteColor
            | NodeKind::XdtoPackage
            | NodeKind::Subsystem
    )
}

/// Kinds with a descriptor, registration and supported removal in this source set.
pub fn supports_object_remove(kind: NodeKind, source: SourceSetKind) -> bool {
    crate::MetadataKind::parse(kind.as_str()).is_ok()
        || kind == NodeKind::CommonTemplate
        || (source == SourceSetKind::Configuration && requires_unreferenced_removal(kind))
        || (source == SourceSetKind::Configuration && tracks_removal_reference_ids(kind))
        || (source == SourceSetKind::Configuration
            && matches!(
                kind,
                NodeKind::Role
                    | NodeKind::CommonForm
                    | NodeKind::DocumentNumerator
                    | NodeKind::SessionParameter
                    | NodeKind::SettingsStorage
                    | NodeKind::WsReference
                    | NodeKind::Language
            ))
}

/// These configuration objects may also be named by UUID in typed XML slots.
pub fn tracks_removal_reference_ids(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Bot
            | NodeKind::WebSocketClient
            | NodeKind::FilterCriterion
            | NodeKind::Sequence
            | NodeKind::IntegrationService
            | NodeKind::Queue
    )
}

pub fn object_copy_collection(segments: &[AddressSegment]) -> Option<NodeKind> {
    match segments {
        [root]
            if root.name().is_none()
                && matches!(root.kind(), NodeKind::Catalog | NodeKind::Document) =>
        {
            Some(root.kind())
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationApplicability {
    ExchangePlan,
    Configuration,
    ConfigurationRoot,
    DeclaredConfigurationRoot,
    DeclaredExtensionRoot,
    DeclaredExternalRoot,
    ObjectCopyCollection,
    RenamableCatalog,
    Event,
    ExtensionRoot,
    ExternalDataSourceRoot,
    ExternalDataCube,
    ExternalDataTable,
    MetadataDimensionsOrExternalCube,
    MetadataResourcesOrExternalCube,
    Interface,
    InterfaceGroup,
    Metadata,
    /// A typed metadata object whose descriptor may carry `Ext/Help`.
    MetadataWithHelp,
    MetadataRelations,
    RemovableObject,
    MetadataAttribute,
    MetadataAttributeContainer,
    /// An attribute of a catalog tabular section in a configuration source.
    CatalogTabularAttribute,
    MetadataColumn,
    MetadataColumns,
    MetadataCommand,
    MetadataCommands,
    MetadataDimension,
    MetadataDimensions,
    MetadataEnumValue,
    MetadataEnumValues,
    MetadataOrRoleOrSubsystem,
    MetadataPredefinedItem,
    MetadataPredefinedItems,
    MetadataResource,
    MetadataResources,
    MetadataTabularSection,
    MetadataTabularSections,
    MetadataTemplate,
    MetadataTemplates,
    NestedSubsystem,
    Subsystem,
    SupportRule,
}
pub fn support_configuration_root(segments: &[unica_address::address::AddressSegment]) -> bool {
    matches!(segments, [root] if root.kind() == NodeKind::Configuration && root.name().is_none())
}

/// The nodes that carry an own vendor support record: a top-level metadata
/// object, and below it a form, template or command, an attribute, a tabular
/// section and its attribute, a dimension, a resource, and a nested
/// subsystem. Every segment names its node.
pub fn support_record_path(segments: &[unica_address::address::AddressSegment]) -> bool {
    let [owner, rest @ ..] = segments else {
        return false;
    };
    if owner.name().is_none()
        || !owner.kind().is_metadata_kind()
        || matches!(
            owner.kind(),
            NodeKind::Form | NodeKind::Template | NodeKind::Command | NodeKind::Configuration
        )
        || rest.iter().any(|segment| segment.name().is_none())
    {
        return false;
    }
    if owner.kind() == NodeKind::ExternalDataSource {
        return crate::external_data_source::kind(segments).is_some();
    }
    let kinds = rest
        .iter()
        .map(|segment| segment.kind())
        .collect::<Vec<_>>();
    match kinds.as_slice() {
        [] => true,
        [NodeKind::Form | NodeKind::Template | NodeKind::Command | NodeKind::Attribute]
        | [NodeKind::TabularSection]
        | [NodeKind::TabularSection, NodeKind::Attribute]
        | [NodeKind::Dimension | NodeKind::Resource] => owner.kind() != NodeKind::Subsystem,
        nested if owner.kind() == NodeKind::Subsystem => {
            nested.iter().all(|kind| *kind == NodeKind::Subsystem)
        }
        _ => false,
    }
}

impl OperationApplicability {
    pub const fn shape(self) -> &'static str {
        match self {
            Self::ExchangePlan => "`ExchangePlan.Name`",
            Self::Configuration => "`Configuration`",
            Self::ConfigurationRoot => "`Configuration` of a configuration, not of an extension",
            Self::DeclaredConfigurationRoot => "`Configuration` of an empty declared configuration set",
            Self::DeclaredExtensionRoot => "`Configuration` of an empty declared extension set",
            Self::DeclaredExternalRoot => "`ExternalDataProcessor` or `ExternalReport` of the corresponding empty declared set",
            Self::ObjectCopyCollection => "`Catalog` or `Document` collection of an ordinary configuration",
            Self::RenamableCatalog => "a named `Catalog` of an ordinary Designer XML 2.20 configuration",
            Self::ExtensionRoot => "`Configuration` of an extension",
            Self::ExternalDataSourceRoot => "`ExternalDataSource.Name` of an ordinary configuration",
            Self::ExternalDataCube => "`ExternalDataSource.S.Cube.C` of an ordinary configuration",
            Self::ExternalDataTable => "`ExternalDataSource.S.Table.T` or `ExternalDataSource.S.Cube.C.DimensionTable.T` of an ordinary configuration",
            Self::MetadataDimensionsOrExternalCube => "a register with dimensions or `ExternalDataSource.S.Cube.C`",
            Self::MetadataResourcesOrExternalCube => "a register with resources or `ExternalDataSource.S.Cube.C`",
            Self::Metadata => "`Kind.Name`",
            Self::MetadataRelations => "`Kind.Name` of a kind with supported relations",
            Self::MetadataWithHelp => "`Kind.Name` of a kind with a help page",
            Self::RemovableObject => "a named metadata object supported by object.remove",
            Self::SupportRule => {
                "`Configuration` of a configuration, `Kind.Name` or its node with an own support record: `.Form.F`, `.Template.T`, `.Command.C`, `.Attribute.A`, `.TabularSection.T[.Attribute.A]`, `.Dimension.D`, `.Resource.R`; external data source descendants; `Subsystem.A[.Subsystem.B…]`"
            }
            Self::MetadataOrRoleOrSubsystem => {
                "`Configuration`, `Kind.Name`, `CommonForm.Name.Metadata`, `Kind.Name.Form.Name.Metadata`, `Role.Name`, `Subsystem.Name[.Subsystem.Child]` or `Catalog.Name.StandardAttribute.Owner`"
            }
            Self::MetadataAttributeContainer => {
                "`Kind.Name` of a kind with attributes or `Kind.Name.TabularSection.T`"
            }
            Self::MetadataTabularSections => "`Kind.Name` of a kind with tabular sections",
            Self::MetadataDimensions => "`Kind.Name` of a register with dimensions",
            Self::MetadataResources => "`Kind.Name` of a register with resources",
            Self::MetadataEnumValues => "`Enum.Name`",
            Self::MetadataColumns => "`DocumentJournal.Name`",
            Self::MetadataTemplates => "`Kind.Name` of a kind with templates",
            Self::MetadataCommands => "`Kind.Name` of a kind with commands",
            Self::MetadataPredefinedItems => "`Kind.Name` of a kind with predefined items",
            Self::MetadataAttribute => "`Kind.Name[.TabularSection.T].Attribute.A`",
            Self::CatalogTabularAttribute => {
                "`Catalog.Name.TabularSection.T.Attribute.A` of a configuration"
            }
            Self::MetadataTabularSection => "`Kind.Name.TabularSection.T`",
            Self::MetadataDimension => "`Kind.Name.Dimension.D` of a register",
            Self::MetadataResource => "`Kind.Name.Resource.R` of a register",
            Self::MetadataEnumValue => "`Enum.Name.EnumValue.V`",
            Self::MetadataColumn => "`DocumentJournal.Name.Column.C`",
            Self::MetadataCommand => "`Kind.Name.Command.C`",
            Self::MetadataTemplate => "`Kind.Name.Template.T`",
            Self::MetadataPredefinedItem => "`Kind.Name.PredefinedItem.P`",
            Self::Subsystem => "`Subsystem.Name[.Subsystem.Child]`",
            Self::NestedSubsystem => "`Subsystem.Parent.Subsystem.Child`",
            Self::Interface => "`Subsystem.Name[.Subsystem.Child].Interface`",
            Self::InterfaceGroup => "`Subsystem.Name[.Subsystem.Child].Interface.Group.G`",
            Self::Event => "an `Event` of a module or a form",
        }
    }
    pub fn matches(self, site: &OperationSite<'_>) -> bool {
        let segments = site.segments();
        let terminal = site.terminal();
        let external = || {
            (site.source().kind() == SourceSetKind::Configuration
                && site.route() == RouteClass::Metadata)
                .then(|| crate::external_data_source::kind(segments))
                .flatten()
        };
        match self {
            Self::ExternalDataSourceRoot => external() == Some(NodeKind::ExternalDataSource),
            Self::ExternalDataCube => external() == Some(NodeKind::Cube),
            Self::ExternalDataTable => {
                matches!(external(), Some(NodeKind::Table | NodeKind::DimensionTable))
            }
            Self::MetadataDimensionsOrExternalCube => {
                external() == Some(NodeKind::Cube)
                    || site.metadata_owner_with(MetaCollection::Dimensions)
            }
            Self::MetadataResourcesOrExternalCube => {
                external() == Some(NodeKind::Cube)
                    || site.metadata_owner_with(MetaCollection::Resources)
            }
            Self::ExchangePlan => {
                matches!(segments, [only] if only.kind() == NodeKind::ExchangePlan && only.name().is_some())
            }
            Self::Configuration => site.route() == RouteClass::Configuration,
            Self::DeclaredConfigurationRoot
            | Self::DeclaredExtensionRoot
            | Self::DeclaredExternalRoot => {
                use crate::apply_operations::MetadataOperation;
                let operation = match self {
                    Self::DeclaredConfigurationRoot => MetadataOperation::ConfigurationCreate,
                    Self::DeclaredExtensionRoot => MetadataOperation::ExtensionCreate,
                    Self::DeclaredExternalRoot => MetadataOperation::ExternalCreate,
                    _ => unreachable!(),
                };
                crate::source_creation::destination_kind(operation, segments)
                    == Some(site.source().kind())
            }
            Self::ObjectCopyCollection => {
                site.source().kind() == SourceSetKind::Configuration
                    && site.route() == RouteClass::Metadata
                    && object_copy_collection(segments).is_some()
            }
            Self::RenamableCatalog => {
                site.route() == RouteClass::Metadata
                    && site.source().kind() == SourceSetKind::Configuration
                    && site.source().exact_writable_profile()
                        == Some(unica_source_contract::format_identity::INITIAL_DESIGNER_PROFILE)
                    && matches!(segments, [catalog] if catalog.kind() == NodeKind::Catalog && catalog.name().is_some())
            }
            Self::ConfigurationRoot => {
                site.route() == RouteClass::Configuration
                    && site.source().kind() == SourceSetKind::Configuration
            }
            Self::ExtensionRoot => {
                site.route() == RouteClass::Configuration
                    && site.source().kind() == SourceSetKind::Extension
            }
            Self::Metadata => site.metadata_object().is_some(),
            Self::MetadataWithHelp => site
                .metadata_object()
                .is_some_and(crate::metadata_kind_has_help),
            Self::MetadataRelations => site
                .metadata_object()
                .is_some_and(|kind| !crate::metadata_relation_specs(kind).is_empty()),
            Self::RemovableObject => {
                matches!(segments, [owner] if owner.name().is_some()
                    && supports_object_remove(owner.kind(), site.source().kind())
                    && crate::kind_line_refusal(
                        owner.kind().as_str(),
                        site.source().exact_writable_profile().and_then(|profile| profile.semantic_line())
                    ).is_none())
            }
            Self::MetadataOrRoleOrSubsystem => PropertiesSite::from_site(site).is_some(),
            Self::MetadataAttributeContainer => {
                site.metadata_owner_with(MetaCollection::Attributes)
                    || site
                        .metadata_member(NodeKind::TabularSection, MetaCollection::TabularSections)
            }
            Self::MetadataTabularSections => {
                site.metadata_owner_with(MetaCollection::TabularSections)
            }
            Self::MetadataDimensions => site.metadata_owner_with(MetaCollection::Dimensions),
            Self::MetadataResources => site.metadata_owner_with(MetaCollection::Resources),
            Self::MetadataEnumValues => site.metadata_owner_with(MetaCollection::EnumValues),
            Self::MetadataColumns => site.metadata_owner_with(MetaCollection::Columns),
            Self::MetadataTemplates => site.metadata_owner_with(MetaCollection::Templates),
            Self::MetadataCommands => site.metadata_owner_with(MetaCollection::Commands),
            Self::MetadataPredefinedItems => {
                site.metadata_owner_with(MetaCollection::PredefinedItems)
            }
            Self::MetadataAttribute => {
                site.route() == RouteClass::Metadata
                    && terminal.kind() == NodeKind::Attribute
                    && terminal.name().is_some()
                    && match segments {
                        [owner, _] => {
                            owner.name().is_some()
                                && metadata_collection_matches(
                                    owner.kind(),
                                    MetaCollection::Attributes,
                                )
                        }
                        [owner, section, _] => {
                            owner.name().is_some()
                                && section.kind() == NodeKind::TabularSection
                                && section.name().is_some()
                                && metadata_collection_matches(
                                    owner.kind(),
                                    MetaCollection::TabularSections,
                                )
                        }
                        _ => false,
                    }
            }
            Self::CatalogTabularAttribute => {
                site.route() == RouteClass::Metadata
                    && site.source().kind() == SourceSetKind::Configuration
                    && matches!(segments, [owner, section, attribute]
                        if owner.kind() == NodeKind::Catalog
                            && owner.name().is_some()
                            && section.kind() == NodeKind::TabularSection
                            && section.name().is_some()
                            && attribute.kind() == NodeKind::Attribute
                            && attribute.name().is_some())
            }
            Self::MetadataTabularSection => {
                site.metadata_member(NodeKind::TabularSection, MetaCollection::TabularSections)
            }
            Self::MetadataDimension => {
                site.metadata_member(NodeKind::Dimension, MetaCollection::Dimensions)
            }
            Self::MetadataResource => {
                site.metadata_member(NodeKind::Resource, MetaCollection::Resources)
            }
            Self::MetadataEnumValue => {
                site.metadata_member(NodeKind::EnumValue, MetaCollection::EnumValues)
            }
            Self::MetadataColumn => site.metadata_member(NodeKind::Column, MetaCollection::Columns),
            Self::MetadataCommand => {
                site.metadata_member(NodeKind::Command, MetaCollection::Commands)
            }
            Self::MetadataTemplate => site.owned_template(),
            Self::MetadataPredefinedItem => {
                site.metadata_member(NodeKind::PredefinedItem, MetaCollection::PredefinedItems)
            }
            Self::Subsystem => {
                site.route() == RouteClass::Subsystem
                    && segments.iter().all(|segment| {
                        segment.kind() == NodeKind::Subsystem && segment.name().is_some()
                    })
            }
            Self::NestedSubsystem => Self::Subsystem.matches(site) && site.segments().len() > 1,
            Self::Interface => {
                site.route() == RouteClass::Interface
                    && terminal.kind() == NodeKind::Interface
                    && segments[..segments.len() - 1].iter().all(|segment| {
                        segment.kind() == NodeKind::Subsystem && segment.name().is_some()
                    })
            }
            Self::InterfaceGroup => {
                site.route() == RouteClass::Interface
                    && matches!(segments, [owners @ .., interface, group]
                    if interface.kind() == NodeKind::Interface
                        && group.kind() == NodeKind::Group
                        && group.name().is_some()
                        && !owners.is_empty()
                        && owners.iter().all(|segment| {
                            segment.kind() == NodeKind::Subsystem && segment.name().is_some()
                        }))
            }
            Self::SupportRule => {
                (site.source().kind() == SourceSetKind::Configuration
                    && support_configuration_root(segments))
                    || support_record_path(segments)
            }
            Self::Event => {
                terminal.kind() == NodeKind::Event
                    && terminal.name().is_some()
                    && match site.route() {
                        RouteClass::Form => true,
                        // Событие объекта пишется в модуль платформы, которого
                        // у расширения нет.
                        RouteClass::Module | RouteClass::Metadata => {
                            site.source().kind() != SourceSetKind::Extension
                        }
                        _ => false,
                    }
            }
        }
    }
}
