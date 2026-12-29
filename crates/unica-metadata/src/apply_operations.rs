use crate::applicability::OperationApplicability;
use crate::contracts::MetadataSite;
use crate::{MetaCollection, RelationEditMode};
use unica_operation_contract::OperationContract;
use unica_operation_contract::OperationSkeleton;

macro_rules! metadata_operations {
    ($($variant:ident => ($name:literal, $applicability:ident, $skeleton:ident)),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum MetadataOperation {
            $($variant),+
        }

        impl MetadataOperation {
            pub const fn descriptor(self) -> unica_operations::OperationDescriptor {
                match self { $(Self::$variant => {
                    static BUNDLE: unica_operations::TypedOperationBundle<MetadataOperation> = unica_operations::TypedOperationBundle::new(MetadataOperation::$variant);
                    unica_operations::OperationDescriptor::bind(&BUNDLE)
                }),+ }
            }

            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name),+
                }
            }

            pub const fn applicability(self) -> OperationApplicability {
                match self {
                    $(Self::$variant => OperationApplicability::$applicability),+
                }
            }

            pub const fn skeleton(self) -> OperationSkeleton {
                match self {
                    $(Self::$variant => OperationSkeleton::$skeleton),+
                }
            }

            /// Convert the public spelling at the request boundary. Dispatch
            /// and contracts use the returned identity rather than its name.
            pub fn named(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|operation| operation.name() == name)
            }

            #[cfg(any(test, feature = "test-support"))]
            pub fn is_named(name: &str) -> bool {
                Self::named(name).is_some()
            }
        }
    };
}

metadata_operations!(
    ConfigurationCreate => ("configuration.create", DeclaredConfigurationRoot, Values),
    ExtensionCreate => ("extension.create", DeclaredExtensionRoot, Values),
    ExtensionImport => ("extension.import", DeclaredExtensionRoot, Values),
    ExtensionUpdate => ("extension.update", ExtensionRoot, Values),
    ExternalCreate => ("external.create", DeclaredExternalRoot, Values),
    ObjectBorrow => ("object.borrow", ExtensionRoot, From),
    ObjectCreate => ("object.create", Configuration, Values),
    ObjectCopy => ("object.copy", ObjectCopyCollection, Values),
    ObjectRename => ("object.rename", RenamableCatalog, Values),
    ObjectRemove => ("object.remove", RemovableObject, Target),
    ExternalTableAdd => ("table.add", ExternalDataSourceRoot, Items),
    ExternalCubeAdd => ("cube.add", ExternalDataSourceRoot, Items),
    ExternalFunctionAdd => ("function.add", ExternalDataSourceRoot, Items),
    ExternalDimensionTableAdd => ("dimensionTable.add", ExternalDataCube, Items),
    ExternalFieldAdd => ("field.add", ExternalDataTable, Items),
    RelationAdd => ("relation.add", MetadataRelations, Values),
    RelationRemove => ("relation.remove", MetadataRelations, Values),
    RelationReplace => ("relation.replace", MetadataRelations, Values),
    HelpCreate => ("help.create", MetadataWithHelp, Values),
    AttributeAdd => ("attribute.add", MetadataAttributeContainer, Items),
    AttributeSet => ("attribute.set", MetadataAttribute, Values),
    AttributeRemove => ("attribute.remove", MetadataAttribute, Target),
    AttributeCopy => ("attribute.copy", CatalogTabularAttribute, Values),
    TabularSectionAdd => ("tabularSection.add", MetadataTabularSections, Items),
    TabularSectionSet => ("tabularSection.set", MetadataTabularSection, Values),
    TabularSectionRemove => ("tabularSection.remove", MetadataTabularSection, Target),
    DimensionAdd => ("dimension.add", MetadataDimensionsOrExternalCube, Items),
    DimensionSet => ("dimension.set", MetadataDimension, Values),
    DimensionRemove => ("dimension.remove", MetadataDimension, Target),
    ResourceAdd => ("resource.add", MetadataResourcesOrExternalCube, Items),
    ResourceSet => ("resource.set", MetadataResource, Values),
    ResourceRemove => ("resource.remove", MetadataResource, Target),
    EnumValueAdd => ("enumValue.add", MetadataEnumValues, Items),
    EnumValueSet => ("enumValue.set", MetadataEnumValue, Values),
    EnumValueRemove => ("enumValue.remove", MetadataEnumValue, Target),
    ColumnAdd => ("column.add", MetadataColumns, Items),
    ColumnSet => ("column.set", MetadataColumn, Values),
    ColumnRemove => ("column.remove", MetadataColumn, Target),
    TemplateAdd => ("template.add", MetadataTemplates, Items),
    TemplateSet => ("template.set", MetadataTemplate, Values),
    TemplateRemove => ("template.remove", MetadataTemplate, Target),
    CommandAdd => ("command.add", MetadataCommands, Items),
    CommandSet => ("command.set", MetadataCommand, Values),
    CommandRemove => ("command.remove", MetadataCommand, Target),
    PredefinedItemAdd => ("predefinedItem.add", MetadataPredefinedItems, Items),
    PredefinedItemSet => ("predefinedItem.set", MetadataPredefinedItem, Values),
    PredefinedItemRemove => ("predefinedItem.remove", MetadataPredefinedItem, Target),
    ContentSet => ("content.set", ExchangePlan, Items),
);

impl MetadataOperation {
    pub const fn creates_source_root(self) -> bool {
        matches!(
            self,
            Self::ConfigurationCreate
                | Self::ExtensionCreate
                | Self::ExtensionImport
                | Self::ExternalCreate
        )
    }

    /// The registered external-source operations match the whole logical owner.
    pub fn external_child(
        self,
        owner: Option<unica_address::address::NodeKind>,
    ) -> Option<unica_address::address::NodeKind> {
        use unica_address::address::NodeKind;
        match (self, owner) {
            (Self::ExternalTableAdd, None | Some(NodeKind::ExternalDataSource)) => {
                Some(NodeKind::Table)
            }
            (Self::ExternalCubeAdd, None | Some(NodeKind::ExternalDataSource)) => {
                Some(NodeKind::Cube)
            }
            (Self::ExternalFunctionAdd, None | Some(NodeKind::ExternalDataSource)) => {
                Some(NodeKind::Function)
            }
            (Self::ExternalDimensionTableAdd, None | Some(NodeKind::Cube)) => {
                Some(NodeKind::DimensionTable)
            }
            (Self::ExternalFieldAdd, None | Some(NodeKind::Table | NodeKind::DimensionTable)) => {
                Some(NodeKind::Field)
            }
            (Self::DimensionAdd, Some(NodeKind::Cube)) => Some(NodeKind::Dimension),
            (Self::ResourceAdd, Some(NodeKind::Cube)) => Some(NodeKind::Resource),
            _ => None,
        }
    }

    /// Inline member arguments use the staged member reader. Templates and
    /// predefined items keep their own resource parsers and diagnostic order.
    pub const fn member_collection(self) -> Option<MetaCollection> {
        match self {
            Self::AttributeAdd | Self::AttributeSet | Self::AttributeRemove => {
                Some(MetaCollection::Attributes)
            }
            Self::TabularSectionAdd | Self::TabularSectionSet | Self::TabularSectionRemove => {
                Some(MetaCollection::TabularSections)
            }
            Self::DimensionAdd | Self::DimensionSet | Self::DimensionRemove => {
                Some(MetaCollection::Dimensions)
            }
            Self::ResourceAdd | Self::ResourceSet | Self::ResourceRemove => {
                Some(MetaCollection::Resources)
            }
            Self::EnumValueAdd | Self::EnumValueSet | Self::EnumValueRemove => {
                Some(MetaCollection::EnumValues)
            }
            Self::ColumnAdd | Self::ColumnSet | Self::ColumnRemove => Some(MetaCollection::Columns),
            Self::CommandAdd | Self::CommandSet | Self::CommandRemove => {
                Some(MetaCollection::Commands)
            }
            Self::ExternalTableAdd
            | Self::ExternalCubeAdd
            | Self::ExternalFunctionAdd
            | Self::ExternalDimensionTableAdd
            | Self::ExternalFieldAdd
            | Self::ConfigurationCreate
            | Self::ExtensionCreate
            | Self::ExtensionImport
            | Self::ExtensionUpdate
            | Self::ExternalCreate
            | Self::ObjectBorrow
            | Self::ObjectCreate
            | Self::ObjectCopy
            | Self::ObjectRename
            | Self::ObjectRemove
            | Self::RelationAdd
            | Self::RelationRemove
            | Self::RelationReplace
            | Self::HelpCreate
            | Self::TemplateAdd
            | Self::TemplateSet
            | Self::TemplateRemove
            | Self::PredefinedItemAdd
            | Self::PredefinedItemSet
            | Self::PredefinedItemRemove
            | Self::ContentSet
            | Self::AttributeCopy => None,
        }
    }

    pub fn edits_external_members(self) -> bool {
        matches!(
            self.member_collection(),
            Some(MetaCollection::Attributes | MetaCollection::TabularSections)
        )
    }

    fn external_member_contract(self, site: MetadataSite) -> OperationContract {
        let mut contract = self.contract_at(Some(site));
        // Neither the external object's attributes nor its columns have Indexing.
        let fields = match self {
            Self::AttributeAdd => {
                if !site.in_section {
                    contract.target = "A named ExternalDataProcessor or ExternalReport root in a Designer XML 2.20 source set.";
                }
                Some(&mut contract.schema["properties"]["items"]["items"]["properties"])
            }
            Self::AttributeSet => Some(&mut contract.schema["properties"]["values"]["properties"]),
            Self::TabularSectionAdd => Some(
                &mut contract.schema["properties"]["items"]["items"]["properties"]["attributes"]
                    ["items"]["properties"],
            ),
            _ => None,
        };
        if let Some(fields) = fields {
            fields
                .as_object_mut()
                .expect("external attribute field schema")
                .remove("indexing");
        }
        contract
    }

    pub const fn relation_mode(self) -> Option<RelationEditMode> {
        match self {
            Self::RelationAdd => Some(RelationEditMode::Add),
            Self::RelationRemove => Some(RelationEditMode::Remove),
            Self::RelationReplace => Some(RelationEditMode::Replace),
            _ => None,
        }
    }

    pub fn contract_at(self, site: Option<MetadataSite>) -> OperationContract {
        let owner = site.map(|site| site.owner);
        match self {
            Self::ConfigurationCreate
            | Self::ExtensionCreate
            | Self::ExtensionImport
            | Self::ExternalCreate => crate::source_creation::contract(self),
            Self::AttributeAdd
            | Self::TabularSectionAdd
            | Self::DimensionAdd
            | Self::ResourceAdd
            | Self::EnumValueAdd
            | Self::ColumnAdd
            | Self::CommandAdd => crate::contracts::metadata_member_add(
                self.member_collection().expect("inline member collection"),
                site,
            ),
            Self::AttributeSet
            | Self::TabularSectionSet
            | Self::DimensionSet
            | Self::ResourceSet
            | Self::EnumValueSet
            | Self::ColumnSet
            | Self::CommandSet => crate::contracts::metadata_member_set(
                self.member_collection().expect("inline member collection"),
                site,
            ),
            Self::AttributeRemove
            | Self::TabularSectionRemove
            | Self::DimensionRemove
            | Self::ResourceRemove
            | Self::EnumValueRemove
            | Self::ColumnRemove
            | Self::CommandRemove => crate::contracts::metadata_member_remove(),
            Self::AttributeCopy => crate::contracts::metadata_attribute_copy(),
            Self::ExtensionUpdate => crate::contracts::metadata_extension_update(),
            Self::ObjectBorrow => crate::contracts::metadata_object_borrow(),
            Self::ObjectCreate => crate::contracts::metadata_object_create(),
            Self::ObjectCopy => crate::contracts::metadata_object_copy(None),
            Self::ObjectRename => crate::contracts::metadata_object_rename(),
            Self::ExternalTableAdd
            | Self::ExternalCubeAdd
            | Self::ExternalFunctionAdd
            | Self::ExternalDimensionTableAdd
            | Self::ExternalFieldAdd => crate::external_data_source::add_contract(
                self.external_child(None)
                    .expect("declared external child kind"),
            ),
            Self::ObjectRemove => crate::contracts::metadata_object_remove(),
            Self::TemplateAdd => crate::contracts::metadata_template_add(),
            Self::TemplateSet => crate::contracts::metadata_template_set(),
            Self::TemplateRemove => crate::contracts::metadata_template_remove(),
            Self::HelpCreate => crate::contracts::metadata_help_create(),
            Self::PredefinedItemRemove => crate::contracts::metadata_predefined_remove(),
            Self::PredefinedItemAdd => crate::contracts::metadata_predefined_add(owner),
            Self::PredefinedItemSet => crate::contracts::metadata_predefined_set(owner),
            Self::ContentSet => crate::contracts::metadata_exchange_content_set(),
            Self::RelationAdd | Self::RelationRemove | Self::RelationReplace => {
                crate::contracts::metadata_relation(
                    self.relation_mode().expect("relation operation"),
                    owner,
                )
            }
        }
    }
}

impl unica_operations::FamilyOperation for MetadataOperation {
    type Observation = ();
    fn family(self) -> unica_operations::OperationFamily {
        unica_operations::OperationFamily::Metadata
    }
    fn name(self) -> &'static str {
        self.name()
    }
    fn skeleton(self) -> unica_operation_contract::OperationSkeleton {
        self.skeleton()
    }
    fn address_shape(self) -> &'static str {
        self.applicability().shape()
    }
    fn matches(self, site: &unica_source_contract::context::OperationSite<'_>) -> bool {
        if self.edits_external_members() && site.source().kind().is_external() {
            return crate::site::external_member_site(self, site.source().kind(), site.segments())
                .is_some();
        }
        if site.source().kind().is_external()
            && matches!(
                self,
                Self::TemplateAdd | Self::TemplateSet | Self::TemplateRemove
            )
        {
            return crate::site::external_template_owner(
                self,
                site.source().kind(),
                site.segments(),
            )
            .is_some();
        }
        self.applicability().matches(site)
    }
    fn accepts_source(self, source: unica_source_contract::context::SourceSetTraits) -> bool {
        if self.creates_source_root() {
            source.is_declared_platform_xml()
        } else if source.kind().is_external()
            && (self.edits_external_members()
                || matches!(
                    self,
                    Self::TemplateAdd | Self::TemplateSet | Self::TemplateRemove
                ))
        {
            source.exact_writable_profile()
                == Some(unica_source_contract::format_identity::INITIAL_DESIGNER_PROFILE)
        } else {
            source.is_writable()
        }
    }
    fn contract(self) -> Option<unica_operation_contract::OperationContract> {
        Some(self.contract_at(None))
    }
    fn content_resource(self) -> Option<&'static str> {
        None
    }

    fn contract_at(
        self,
        site: &unica_source_contract::context::OperationSite<'_>,
    ) -> Option<unica_operation_contract::OperationContract> {
        if self == Self::TemplateAdd && site.source().kind().is_external() {
            let mut contract = crate::contracts::metadata_template_add();
            contract.target = "A named ExternalDataProcessor or ExternalReport in a Designer XML 2.20 source set.";
            contract.notes = "Each item names a new template and its type. The initial synonym is derived from the name. Use template.set to change it after execution.";
            return Some(contract);
        }
        if self == Self::TemplateSet && site.source().kind().is_external() {
            let mut contract = crate::contracts::metadata_template_set();
            contract.notes = "Changing the template type requires a template without resource files. Existing resources keep their type.";
            return Some(contract);
        }
        if self == Self::ExternalCreate
            && site.source().kind() == unica_source_contract::SourceSetKind::ExternalReport
        {
            let mut contract = self.contract_at(None);
            contract.help = "skills/erf-init/SKILL.md";
            contract.target = "The ExternalReport branch of an empty declared Designer report set.";
            return Some(contract);
        }
        if let Some(kind) = crate::external_data_source::kind(site.segments())
            .and_then(|owner| self.external_child(Some(owner)))
        {
            return Some(crate::external_data_source::add_contract(kind));
        }
        if self == Self::ObjectCopy {
            let kind = crate::applicability::object_copy_collection(site.segments());
            let mut contract = crate::contracts::metadata_object_copy(kind);
            if let Some(kind) = kind {
                contract.example_args["values"]["from"] = serde_json::json!(format!(
                    "{}:{kind}.Source",
                    site.at().source_set(),
                    kind = kind.as_str()
                ));
            }
            return Some(contract);
        }
        if let Some(member) =
            crate::site::external_member_site(self, site.source().kind(), site.segments())
        {
            return Some(self.external_member_contract(member));
        }
        let owner = site
            .segments()
            .first()
            .and_then(|segment| crate::MetadataKind::parse(segment.kind().as_str()).ok());
        let in_section = site
            .segments()
            .iter()
            .any(|segment| segment.kind() == unica_address::address::NodeKind::TabularSection);
        let mut contract = self.contract_at(owner.map(|owner| crate::contracts::MetadataSite {
            owner,
            in_section,
            tabular_section_properties: crate::tabular_section_properties_supported(
                site.source().kind(),
                site.source().exact_writable_profile(),
            ),
        }));
        if self == Self::AttributeSet
            && !OperationApplicability::CatalogTabularAttribute.matches(site)
        {
            contract.schema["properties"]["values"]["properties"]
                .as_object_mut()
                .expect("attribute.set values schema")
                .remove("toolTip");
        }
        if self == Self::EnumValueSet {
            let line = site.source().classification_profile().semantic_line();
            offer_enum_value_color(&mut contract.schema["properties"]["values"], line);
        }
        if self == Self::ObjectCreate {
            let line = site.source().classification_profile().semantic_line();
            let extension = site.source().kind() == unica_source_contract::SourceSetKind::Extension;
            offer_creatable_kinds(
                &mut contract.schema["properties"]["values"],
                line,
                extension,
            );
        }
        Some(contract)
    }
}

/// A kind exists from the line that adds it: `can` offers its creation in
/// a set of that line or later and otherwise names the line it exists from
/// (INV.SOURCE.PROFILE-CAPABILITIES). An extension is not offered the kinds
/// it borrows instead of creating.
fn offer_creatable_kinds(
    values: &mut serde_json::Value,
    line: Option<unica_source_contract::format_identity::PlatformLine>,
    extension: bool,
) {
    use unica_source_contract::format_identity::{metadata_kind_exists, metadata_kind_since};
    let (offered, later): (Vec<_>, Vec<_>) = crate::CreatableKind::all()
        .filter(|kind| !extension || kind.created_in_extension())
        .map(crate::CreatableKind::as_str)
        .partition(|kind| metadata_kind_exists(line, kind));
    let description = [
        (
            "CommonTemplate",
            "CommonTemplate creates an empty BinaryData template without a content file.",
        ),
        (
            "CommonPicture",
            "CommonPicture creates an empty picture without an image.",
        ),
    ]
    .into_iter()
    .filter_map(|(kind, description)| offered.contains(&kind).then_some(description))
    .collect::<Vec<_>>()
    .join(" ");
    if !description.is_empty() {
        values["properties"]["kind"]["description"] = serde_json::json!(description);
    }
    values["properties"]["kind"]["enum"] = serde_json::json!(offered);
    if later.is_empty() {
        return;
    }
    values["x-unica-later-lines"] = serde_json::json!({
        "line": line.map(|line| line.to_string()),
        "format": line.map(crate::descriptor_operations::line_format),
        "items": later
            .into_iter()
            .map(|kind| {
                let since = metadata_kind_since(kind).expect("a later line adds the kind");
                serde_json::json!({
                    "kind": kind,
                    "since": since.to_string(),
                    "format": crate::descriptor_operations::line_format(since),
                })
            })
            .collect::<Vec<_>>(),
    });
}

/// `color` of an enumeration value exists from the line that adds it: `can`
/// offers it in a set of that line or later and otherwise names the line it
/// exists from (INV.SOURCE.PROFILE-CAPABILITIES).
fn offer_enum_value_color(
    values: &mut serde_json::Value,
    line: Option<unica_source_contract::format_identity::PlatformLine>,
) {
    use unica_source_contract::format_identity::{member_property_exists, member_property_since};
    if member_property_exists(line, "EnumValue", "Color") {
        values["properties"]["color"] = crate::contracts::enum_value_color_schema();
    } else if let Some(since) = member_property_since("EnumValue", "Color") {
        values["x-unica-later-lines"] = serde_json::json!({
            "line": line.map(|line| line.to_string()),
            "format": line.map(crate::descriptor_operations::line_format),
            "items": [{
                "property": "Color",
                "since": since.to_string(),
                "format": crate::descriptor_operations::line_format(since),
            }],
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MetadataKind;
    use serde_json::json;

    /// rule: INV.WIRE.V13-CAN-DICTIONARY
    #[test]
    fn document_copy_is_offered_only_on_the_configuration_document_collection() {
        use unica_address::address::QualifiedAddress;
        use unica_operations::FamilyOperation;
        use unica_source_contract::context::{OperationSite, SourceSetTraits};
        use unica_source_contract::route::RouteClass;
        use unica_source_contract::{SourceProfile, SourceSetKind};
        let op = MetadataOperation::ObjectCopy;
        let profile = SourceProfile::platform_xml_8_3_27_format_2_20();
        for (at, kind, expected) in [
            ("data:Document", SourceSetKind::Configuration, true),
            ("data:Document.Source", SourceSetKind::Configuration, false),
            ("data:Enum", SourceSetKind::Configuration, false),
            (
                "data:Document.Source.Attribute",
                SourceSetKind::Configuration,
                false,
            ),
            ("data:Document", SourceSetKind::Extension, false),
            ("data:Document", SourceSetKind::ExternalProcessor, false),
        ] {
            let at = QualifiedAddress::parse(at).unwrap();
            let source = SourceSetTraits::from_profiles(kind, Some(profile), profile);
            let site = OperationSite::from_route(&at, source, RouteClass::Metadata);
            assert_eq!(op.applicability().matches(&site), expected, "{at} {kind:?}");
            if expected {
                let contract = FamilyOperation::contract_at(op, &site).unwrap();
                assert_eq!(
                    contract.example_args["values"]["from"],
                    "data:Document.Source"
                );
                let validator = jsonschema::validator_for(&contract.schema).unwrap();
                assert!(validator.is_valid(&contract.example_args));
                for args in [
                    serde_json::json!({"from":"data:Document.Source","name":"Copy"}),
                    serde_json::json!({"values":{"from":"data:Document.Source"}}),
                    serde_json::json!({"values":{"from":"data:Catalog.Source","name":"Copy"}}),
                    serde_json::json!({"values":{"from":"data:Document.Source","name":"Bad.Name"}}),
                    serde_json::json!({"values":{"from":"data:Document.Source","name":"Copy","force":true}}),
                ] {
                    assert!(!validator.is_valid(&args), "{args}");
                }
            }
        }
    }

    /// rule: INV.WIRE.V13-CAN-DICTIONARY
    #[test]
    fn catalog_copy_contract_names_the_catalog_collection_and_uses_its_source_set() {
        use unica_address::address::QualifiedAddress;
        use unica_operations::FamilyOperation;
        use unica_source_contract::context::{OperationSite, SourceSetTraits};
        use unica_source_contract::route::RouteClass;
        use unica_source_contract::{SourceProfile, SourceSetKind};

        let profile = SourceProfile::platform_xml_8_3_27_format_2_20();
        let op = MetadataOperation::ObjectCopy;
        for (at, kind, expected) in [
            ("cf:Catalog", SourceSetKind::Configuration, true),
            ("cf:Catalog.Source", SourceSetKind::Configuration, false),
            ("cf:Catalog", SourceSetKind::Extension, false),
        ] {
            let at = QualifiedAddress::parse(at).unwrap();
            let source = SourceSetTraits::from_profiles(kind, Some(profile), profile);
            let site = OperationSite::from_route(&at, source, RouteClass::Metadata);
            assert_eq!(op.applicability().matches(&site), expected, "{at} {kind:?}");
            if expected {
                let contract = FamilyOperation::contract_at(op, &site).unwrap();
                assert_eq!(contract.example_args["values"]["from"], "cf:Catalog.Source");
                let validator = jsonschema::validator_for(&contract.schema).unwrap();
                assert!(validator.is_valid(&contract.example_args));
                assert!(!validator
                    .is_valid(&json!({"values":{"from":"cf:Document.Source","name":"A"}})));
            }
        }
    }

    /// #2243: a relation operation has at least one owner-specific value.
    /// rule: INV.WIRE.V13-CAN-DICTIONARY
    #[test]
    fn relation_operations_require_a_relation_domain_for_every_metadata_kind() {
        use unica_address::address::QualifiedAddress;
        use unica_source_contract::context::{OperationSite, SourceSetTraits};
        use unica_source_contract::route::RouteClass;
        use unica_source_contract::{SourceProfile, SourceSetKind};
        let profile = SourceProfile::platform_xml_8_3_27_format_2_20();
        let source =
            SourceSetTraits::from_profiles(SourceSetKind::Configuration, Some(profile), profile);
        for &kind in MetadataKind::ALL {
            let at = QualifiedAddress::parse(&format!("main:{}.Probe", kind.as_str())).unwrap();
            let site = OperationSite::from_route(&at, source, RouteClass::Metadata);
            let expected = !crate::metadata_relation_specs(kind).is_empty();
            for op in [
                MetadataOperation::RelationAdd,
                MetadataOperation::RelationRemove,
                MetadataOperation::RelationReplace,
            ] {
                assert_eq!(
                    op.applicability().matches(&site),
                    expected,
                    "{} {}",
                    kind.as_str(),
                    op.name()
                );
                if expected {
                    let contract = op.contract_at(Some(crate::contracts::MetadataSite {
                        owner: kind,
                        in_section: false,
                        tabular_section_properties: false,
                    }));
                    let validator = jsonschema::validator_for(&contract.schema).unwrap();
                    assert!(
                        validator.is_valid(&contract.example_args),
                        "{} {}: {}",
                        kind.as_str(),
                        op.name(),
                        contract.example_args
                    );
                }
            }
        }
    }
    /// `can` offers the creation of a kind only in a set of the line that
    /// has it and names the line a later kind exists from.
    /// rule: INV.SOURCE.PROFILE-CAPABILITIES
    #[test]
    fn can_offers_the_creation_of_the_kinds_of_the_set_line() {
        use unica_operations::FamilyOperation;
        use unica_source_contract::context::{OperationSite, SourceSetTraits};
        use unica_source_contract::format_identity::PlatformLine;
        use unica_source_contract::route::RouteClass;
        use unica_source_contract::{SourceProfile, SourceSetKind};
        let at = unica_address::address::QualifiedAddress::parse("main:Configuration").unwrap();
        let values = |line: PlatformLine| {
            let profile = SourceProfile::platform_xml_of_line(line).unwrap();
            let source = SourceSetTraits::from_profiles(
                SourceSetKind::Configuration,
                Some(profile),
                profile,
            );
            let site = OperationSite::from_route(&at, source, RouteClass::Metadata);
            FamilyOperation::contract_at(MetadataOperation::ObjectCreate, &site)
                .unwrap()
                .schema["properties"]["values"]
                .clone()
        };
        let offers = |values: &serde_json::Value, kind: &str| {
            values["properties"]["kind"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!(kind))
        };
        let queue = json!({"kind":"Queue","since":"8.5.4","format":"2.22"});
        let palette = json!({"kind":"PaletteColor","since":"8.5.1","format":"2.21"});
        for (line, later) in [
            (PlatformLine::new(8, 3, 27), json!([palette, queue])),
            (PlatformLine::new(8, 5, 1), json!([queue])),
        ] {
            let old = values(line);
            assert!(offers(&old, "Catalog"), "{line}");
            assert!(!offers(&old, "Queue"), "{line}");
            assert_eq!(
                offers(&old, "PaletteColor"),
                line == PlatformLine::new(8, 5, 1),
                "{line}"
            );
            assert_eq!(old["x-unica-later-lines"]["items"], later, "{line}");
        }
        let new = values(PlatformLine::new(8, 5, 4));
        assert!(offers(&new, "Queue"));
        assert!(offers(&new, "PaletteColor"));
        assert!(new.get("x-unica-later-lines").is_none());
    }

    /// rule: INV.SOURCE.PROFILE-CAPABILITIES
    #[test]
    fn can_offers_the_color_of_an_enumeration_value_in_the_lines_that_have_it() {
        use unica_operations::FamilyOperation;
        use unica_source_contract::context::{OperationSite, SourceSetTraits};
        use unica_source_contract::format_identity::PlatformLine;
        use unica_source_contract::route::RouteClass;
        use unica_source_contract::{SourceProfile, SourceSetKind};
        let at = unica_address::address::QualifiedAddress::parse("main:Enum.Kinds.EnumValue.First")
            .unwrap();
        let values = |line: PlatformLine| {
            let profile = SourceProfile::platform_xml_of_line(line).unwrap();
            let source = SourceSetTraits::from_profiles(
                SourceSetKind::Configuration,
                Some(profile),
                profile,
            );
            let site = OperationSite::from_route(&at, source, RouteClass::Metadata);
            FamilyOperation::contract_at(MetadataOperation::EnumValueSet, &site)
                .unwrap()
                .schema["properties"]["values"]
                .clone()
        };
        let old = values(PlatformLine::new(8, 3, 27));
        assert!(old["properties"].get("color").is_none());
        assert_eq!(
            old["x-unica-later-lines"],
            json!({"line":"8.3.27","format":"2.20",
                "items":[{"property":"Color","since":"8.5.1","format":"2.21"}]})
        );
        for line in [PlatformLine::new(8, 5, 1), PlatformLine::new(8, 5, 4)] {
            let new = values(line);
            assert!(new.get("x-unica-later-lines").is_none());
            let schema = json!({"type":"object","properties":{"color":new["properties"]["color"]}});
            let oracle = jsonschema::validator_for(&schema).unwrap();
            for color in ["auto", "#FF00aa", "web:Red", "style:ButtonBackColor"] {
                assert!(oracle.is_valid(&json!({"color":color})), "{color}");
            }
            for color in [
                "",
                "Red",
                "#FF00",
                "web:",
                "web:Unknown",
                "win:WindowColor",
                "AUTO",
            ] {
                assert!(!oracle.is_valid(&json!({"color":color})), "{color}");
            }
        }
    }

    #[test]
    fn registration_metadata_preserves_all_typed_member_operations() {
        for (operation, name, applicability, skeleton) in [
            (
                MetadataOperation::AttributeAdd,
                "attribute.add",
                OperationApplicability::MetadataAttributeContainer,
                OperationSkeleton::Items,
            ),
            (
                MetadataOperation::AttributeSet,
                "attribute.set",
                OperationApplicability::MetadataAttribute,
                OperationSkeleton::Values,
            ),
            (
                MetadataOperation::AttributeRemove,
                "attribute.remove",
                OperationApplicability::MetadataAttribute,
                OperationSkeleton::Target,
            ),
            (
                MetadataOperation::TabularSectionAdd,
                "tabularSection.add",
                OperationApplicability::MetadataTabularSections,
                OperationSkeleton::Items,
            ),
            (
                MetadataOperation::TabularSectionSet,
                "tabularSection.set",
                OperationApplicability::MetadataTabularSection,
                OperationSkeleton::Values,
            ),
            (
                MetadataOperation::TabularSectionRemove,
                "tabularSection.remove",
                OperationApplicability::MetadataTabularSection,
                OperationSkeleton::Target,
            ),
            (
                MetadataOperation::DimensionAdd,
                "dimension.add",
                OperationApplicability::MetadataDimensionsOrExternalCube,
                OperationSkeleton::Items,
            ),
            (
                MetadataOperation::DimensionSet,
                "dimension.set",
                OperationApplicability::MetadataDimension,
                OperationSkeleton::Values,
            ),
            (
                MetadataOperation::DimensionRemove,
                "dimension.remove",
                OperationApplicability::MetadataDimension,
                OperationSkeleton::Target,
            ),
            (
                MetadataOperation::ResourceAdd,
                "resource.add",
                OperationApplicability::MetadataResourcesOrExternalCube,
                OperationSkeleton::Items,
            ),
            (
                MetadataOperation::ResourceSet,
                "resource.set",
                OperationApplicability::MetadataResource,
                OperationSkeleton::Values,
            ),
            (
                MetadataOperation::ResourceRemove,
                "resource.remove",
                OperationApplicability::MetadataResource,
                OperationSkeleton::Target,
            ),
            (
                MetadataOperation::EnumValueAdd,
                "enumValue.add",
                OperationApplicability::MetadataEnumValues,
                OperationSkeleton::Items,
            ),
            (
                MetadataOperation::EnumValueSet,
                "enumValue.set",
                OperationApplicability::MetadataEnumValue,
                OperationSkeleton::Values,
            ),
            (
                MetadataOperation::EnumValueRemove,
                "enumValue.remove",
                OperationApplicability::MetadataEnumValue,
                OperationSkeleton::Target,
            ),
            (
                MetadataOperation::ColumnAdd,
                "column.add",
                OperationApplicability::MetadataColumns,
                OperationSkeleton::Items,
            ),
            (
                MetadataOperation::ColumnSet,
                "column.set",
                OperationApplicability::MetadataColumn,
                OperationSkeleton::Values,
            ),
            (
                MetadataOperation::ColumnRemove,
                "column.remove",
                OperationApplicability::MetadataColumn,
                OperationSkeleton::Target,
            ),
            (
                MetadataOperation::CommandAdd,
                "command.add",
                OperationApplicability::MetadataCommands,
                OperationSkeleton::Items,
            ),
            (
                MetadataOperation::CommandSet,
                "command.set",
                OperationApplicability::MetadataCommand,
                OperationSkeleton::Values,
            ),
            (
                MetadataOperation::CommandRemove,
                "command.remove",
                OperationApplicability::MetadataCommand,
                OperationSkeleton::Target,
            ),
        ] {
            assert_eq!(operation.name(), name);
            assert_eq!(operation.applicability(), applicability);
            assert_eq!(operation.skeleton(), skeleton);
            assert!(MetadataOperation::is_named(name));
        }
        for name in [
            "attribute.rename",
            "command.rename",
            "attribute.add.extra",
            "ATTRIBUTE.ADD",
            "",
        ] {
            assert!(!MetadataOperation::is_named(name), "{name}");
        }
    }

    #[test]
    fn tabular_section_add_contract_keeps_owner_context_for_nested_attributes() {
        for (owner, allows_fill) in [
            (MetadataKind::Document, false),
            (MetadataKind::Report, true),
        ] {
            let contract = MetadataOperation::TabularSectionAdd.contract_at(Some(MetadataSite {
                tabular_section_properties: false,
                owner,
                in_section: false,
            }));
            let fields = &contract.schema["properties"]["items"]["items"]["properties"];
            let attributes = &fields["attributes"]["items"]["properties"];
            assert!(attributes.get("type").is_some(), "{owner:?}");
            assert_eq!(
                attributes.get("fillValue").is_some(),
                allows_fill,
                "{owner:?}"
            );
            assert!(contract
                .normalize(
                    &json!({"items":[{"name":"Lines","attributes":[{"name":"Value"}]}]}),
                    "args",
                )
                .is_ok());
            assert_eq!(
                contract
                    .normalize(
                        &json!({"items":[{"name":"Lines","attributes":[{
                            "name":"Value",
                            "type":{"variants":[{"kind":"boolean"}]},
                            "fillValue":{"kind":"boolean","value":true}
                        }]}]}),
                        "args",
                    )
                    .is_ok(),
                allows_fill,
                "{owner:?}"
            );
            let set = MetadataOperation::TabularSectionSet.contract_at(Some(MetadataSite {
                tabular_section_properties: false,
                owner,
                in_section: true,
            }));
            assert!(set.schema["properties"]["values"]["properties"]
                .get("attributes")
                .is_none());
        }
    }

    #[test]
    fn command_set_contract_keeps_metadata_fields_and_refuses_form_fields() {
        let contract = MetadataOperation::CommandSet.contract_at(None);
        assert_eq!(contract.help, "skills/meta-edit/SKILL.md");
        assert!(contract.normalize(&contract.example_args, "args").is_ok());
        for values in [
            json!({"newName":"PrintCopy"}),
            json!({"synonym":"ru = 'Print'","comment":"kept"}),
            json!({"position":{"before":"Other"}}),
        ] {
            assert!(
                contract
                    .normalize(&json!({"values":values}), "args")
                    .is_ok(),
                "{values}"
            );
        }
        for args in [
            json!({}),
            json!({"values":{}}),
            json!({"values":{"newName":"1Print"}}),
            json!({"values":{"name":"Print"}}),
            json!({"values":{"title":"Form-only"}}),
            json!({"values":{"action":"Print"}}),
            json!({"values":{"type":{"variants":[{"kind":"boolean"}]}}}),
            json!({"values":{"fillValue":{"kind":"boolean","value":true}}}),
            json!({"values":{"required":true}}),
            json!({"values":{"indexing":"Index"}}),
            json!({"values":{"comment":"kept"},"items":[]}),
            json!({"values":{"comment":"kept"},"scope":{"tabularSection":"Lines"}}),
        ] {
            assert!(contract.normalize(&args, "args").is_err(), "{args}");
        }
        for owner in [MetadataKind::Document, MetadataKind::Report] {
            for in_section in [false, true] {
                assert_eq!(
                    MetadataOperation::CommandSet
                        .contract_at(Some(MetadataSite {
                            owner,
                            in_section,
                            tabular_section_properties: false
                        }))
                        .details(),
                    contract.details(),
                );
            }
        }
    }

    #[test]
    fn command_remove_contract_takes_only_the_address() {
        let contract = MetadataOperation::CommandRemove.contract_at(None);
        assert_eq!(contract.example_args, json!({}));
        assert_eq!(contract.help, "skills/meta-edit/SKILL.md");
        for args in [json!({}), json!({"at":"Document.Order.Command.Print"})] {
            assert!(contract.normalize(&args, "args").is_ok(), "{args}");
        }
        for args in [
            json!({"name":"Print"}),
            json!({"values":{}}),
            json!({"items":["Print"]}),
            json!({"scope":{"tabularSection":"Lines"}}),
        ] {
            assert!(contract.normalize(&args, "args").is_err(), "{args}");
        }
    }

    #[test]
    fn attribute_set_contract_keeps_owner_and_section_fields_without_selectors() {
        let string_type = json!({"variants":[{
            "kind":"string","length":10,"allowedLength":"variable"
        }]});
        for (owner, in_section, allows_fill) in [
            (MetadataKind::Document, false, true),
            (MetadataKind::Document, true, false),
            (MetadataKind::Report, false, false),
            (MetadataKind::Report, true, true),
        ] {
            let contract = MetadataOperation::AttributeSet.contract_at(Some(MetadataSite {
                owner,
                in_section,
                tabular_section_properties: false,
            }));
            let fields = &contract.schema["properties"]["values"]["properties"];
            assert_eq!(
                fields.get("fillValue").is_some(),
                allows_fill,
                "{owner:?}, section={in_section}"
            );
            assert_eq!(
                contract
                    .normalize(
                        &json!({"values":{
                            "type":string_type,"fillValue":{"kind":"string","value":"x"}
                        }}),
                        "args",
                    )
                    .is_ok(),
                allows_fill,
                "{owner:?}, section={in_section}"
            );
            assert!(fields.get("newName").is_some());
            assert!(fields.get("name").is_none());
            assert!(fields.get("attributes").is_none());
            assert_eq!(contract.help, "skills/meta-edit/SKILL.md");
            assert!(contract.normalize(&contract.example_args, "args").is_ok());
            for args in [
                json!({}),
                json!({"values":{}}),
                json!({"values":{"name":"Total"}}),
                json!({"values":{"synonym":"Sample"},"scope":{"tabularSection":"Lines"}}),
            ] {
                assert!(contract.normalize(&args, "args").is_err(), "{args}");
            }
        }
    }

    #[test]
    fn tool_tip_has_an_nstr_setter_only_on_catalog_tabular_attributes() {
        for (owner, in_section, allowed) in [
            (MetadataKind::Catalog, true, true),
            (MetadataKind::Catalog, false, false),
            (MetadataKind::Document, true, false),
        ] {
            let contract = MetadataOperation::AttributeSet.contract_at(Some(MetadataSite {
                owner,
                in_section,
                tabular_section_properties: false,
            }));
            let args = json!({"values":{"toolTip":"ru = 'Подсказка'; en = 'Tip'"}});
            assert_eq!(contract.normalize(&args, "args").is_ok(), allowed);
            assert!(contract
                .normalize(
                    &json!({"values":{"toolTip":[{"language":"ru","content":"Подсказка"}]}}),
                    "args"
                )
                .is_err());
        }
    }

    #[test]
    fn attribute_remove_contract_is_closed_and_independent_of_metadata_site() {
        let contract = MetadataOperation::AttributeRemove.contract_at(None);
        assert_eq!(contract.example_args, json!({}));
        assert!(contract
            .normalize(&json!({"at":"Document.Order.Attribute.Total"}), "args")
            .is_ok());
        for args in [
            json!({"values":{}}),
            json!({"items":["Total"]}),
            json!({"name":"Total"}),
        ] {
            assert!(contract.normalize(&args, "args").is_err(), "{args}");
        }
        for owner in [MetadataKind::Document, MetadataKind::Report] {
            for in_section in [false, true] {
                assert_eq!(
                    MetadataOperation::AttributeRemove
                        .contract_at(Some(MetadataSite {
                            owner,
                            in_section,
                            tabular_section_properties: false
                        }))
                        .details(),
                    contract.details(),
                );
            }
        }
    }

    #[test]
    fn attribute_contract_keeps_owner_and_tabular_section_fill_value_rules() {
        for (owner, in_section, allows_fill) in [
            (MetadataKind::Document, false, true),
            (MetadataKind::Document, true, false),
            (MetadataKind::Report, false, false),
            (MetadataKind::Report, true, true),
        ] {
            let contract = MetadataOperation::AttributeAdd.contract_at(Some(MetadataSite {
                owner,
                in_section,
                tabular_section_properties: false,
            }));
            let fields = &contract.schema["properties"]["items"]["items"]["properties"];
            assert_eq!(
                fields.get("fillValue").is_some(),
                allows_fill,
                "{owner:?}, section={in_section}"
            );
            assert!(fields.get("type").is_some());
            assert!(fields.get("action").is_none());
            assert_eq!(contract.help, "skills/meta-edit/SKILL.md");
            assert!(contract.normalize(&contract.example_args, "args").is_ok());
        }
        let command = MetadataOperation::CommandAdd.contract_at(None);
        assert_eq!(command.example_args, json!({"items":[{"name":"Sample"}]}));
        assert!(command.schema["properties"]["items"]["items"]["properties"]
            .get("type")
            .is_none());
        assert!(command
            .normalize(
                &json!({"items":[{"name":"Sample","title":"Form-only"}]}),
                "args"
            )
            .is_err());
    }

    #[test]
    fn dimension_flag_contracts_match_owner_and_operation() {
        for operation in [
            MetadataOperation::DimensionAdd,
            MetadataOperation::DimensionSet,
        ] {
            for site in [
                None,
                Some(MetadataSite {
                    tabular_section_properties: false,
                    owner: MetadataKind::InformationRegister,
                    in_section: true,
                }),
            ] {
                let contract = operation.contract_at(site);
                let fields = if operation == MetadataOperation::DimensionSet {
                    &contract.schema["properties"]["values"]["properties"]
                } else {
                    &contract.schema["properties"]["items"]["items"]["properties"]
                };
                for key in ["master", "mainFilter", "denyIncompleteValues"] {
                    assert!(fields.get(key).is_none());
                }
            }
        }
        for owner in [
            MetadataKind::InformationRegister,
            MetadataKind::AccumulationRegister,
            MetadataKind::AccountingRegister,
            MetadataKind::CalculationRegister,
            MetadataKind::Catalog,
        ] {
            for (operation, update) in [
                (MetadataOperation::DimensionAdd, false),
                (MetadataOperation::DimensionSet, true),
                (MetadataOperation::ResourceSet, true),
            ] {
                let contract = operation.contract_at(Some(MetadataSite {
                    tabular_section_properties: false,
                    owner,
                    in_section: false,
                }));
                let fields = if update {
                    &contract.schema["properties"]["values"]["properties"]
                } else {
                    &contract.schema["properties"]["items"]["items"]["properties"]
                };
                for key in ["master", "mainFilter", "denyIncompleteValues"] {
                    let allowed = operation != MetadataOperation::ResourceSet
                        && (owner == MetadataKind::InformationRegister
                            || (update
                                && key == "denyIncompleteValues"
                                && crate::metadata_deny_incomplete_values_is_allowed(owner)));
                    assert_eq!(
                        fields.get(key).is_some(),
                        allowed,
                        "{operation:?} {owner:?} {key}: {}",
                        contract.schema
                    );
                }
            }
        }
    }

    #[test]
    fn deny_incomplete_values_is_published_only_for_dimensions_of_its_register_kinds() {
        use crate::contracts::MetadataSite;
        let field = |operation: MetadataOperation, owner| {
            operation
                .contract_at(Some(MetadataSite {
                    tabular_section_properties: false,
                    owner,
                    in_section: false,
                }))
                .schema["properties"]["values"]["properties"]
                .get("denyIncompleteValues")
                .cloned()
        };
        for owner in [
            MetadataKind::InformationRegister,
            MetadataKind::AccumulationRegister,
            MetadataKind::AccountingRegister,
            MetadataKind::CalculationRegister,
        ] {
            assert_eq!(
                field(MetadataOperation::DimensionSet, owner),
                Some(json!({"type": "boolean"})),
                "{owner:?}"
            );
            assert_eq!(
                field(MetadataOperation::ResourceSet, owner),
                None,
                "{owner:?}"
            );
        }
        let update = |owner| {
            crate::validate_metadata_operation_capabilities(
                owner,
                &unica_address::source_target::MetadataAddress::parse_logical(
                    "InformationRegister.Prices",
                )
                .unwrap(),
                &crate::MetaEditOperation::Update {
                    collection: crate::MetaCollection::Dimensions,
                    scope: None,
                    elements: vec![crate::MetaElementUpdate {
                        tool_tip: None,
                        name: "Item".into(),
                        new_name: None,
                        synonym: None,
                        comment: None,
                        r#type: None,
                        required: None,
                        fill_value: None,
                        position: None,
                        indexing: None,
                        deny_incomplete_values: Some(true),
                        tabular_section_use: None,
                        master: None,
                        main_filter: None,
                        type_reduction_mode: None,
                        color: None,
                    }],
                },
            )
        };
        update(MetadataKind::InformationRegister).unwrap();
        update(MetadataKind::AccumulationRegister).unwrap();
    }
}
