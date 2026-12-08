//! The addressed descriptor owns its property vocabulary and argument shape.

use crate::applicability::OperationApplicability;
use crate::property_input::SequenceBoundaryMode;
use crate::{metadata_property_schemas, MetadataKind};
use serde_json::{json, Map, Value};
use unica_address::address::{NodeKind, QualifiedAddress};
use unica_operation_contract::OperationSkeleton;
use unica_operation_contract::{object, OperationContract};
use unica_source_contract::format_identity::{
    configuration_root_additions_after, member_property_exists, member_property_since,
    PlatformLine, EXPORT_FORMAT_PLATFORM_LINES,
};
use unica_source_contract::SourceSetKind;

macro_rules! properties_operations {
    ($($variant:ident => ($name:literal, $applicability:ident, $skeleton:ident)),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum PropertiesOperation { $($variant),+ }

        impl PropertiesOperation {
            pub const fn descriptor(self) -> unica_operations::OperationDescriptor {
                match self { $(Self::$variant => {
                    static BUNDLE: unica_operations::TypedOperationBundle<PropertiesOperation> = unica_operations::TypedOperationBundle::new(PropertiesOperation::$variant);
                    unica_operations::OperationDescriptor::bind(&BUNDLE)
                }),+ }
            }

            #[cfg(any(test, feature = "test-support"))]
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }

            pub const fn applicability(self) -> OperationApplicability {
                match self { $(Self::$variant => OperationApplicability::$applicability),+ }
            }

            pub const fn skeleton(self) -> OperationSkeleton {
                match self { $(Self::$variant => OperationSkeleton::$skeleton),+ }
            }
        }
    };
}

properties_operations!(
    Set => ("props.set", MetadataOrRoleOrSubsystem, Values),
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertiesSite {
    Metadata {
        kind: MetadataKind,
        source_kind: SourceSetKind,
    },
    CommentOnly(NodeKind),
    ExternalDataSource(NodeKind),
    CatalogOwner,
    DocumentNumerator,
    FunctionalOption,
    CommonCommand,
    Role,
    WSReference,
    CommonPicture,
    Subsystem,
    Sequence,
    Language,
    StyleItem,
    /// A palette colour (8.5.1 and later): its `#RRGGBB` Color and Comment.
    PaletteColor,
    /// A queue (8.5.4 and later): its processing properties and Comment.
    Queue,
    /// The root of a source set: the configuration's own `Configuration.xml`,
    /// or an extension's, which may change only its identity properties.
    /// `line` is the platform line of the set's format; it decides which
    /// root properties and values exist. A set without a known line has only
    /// those every described line has.
    Configuration {
        extension: bool,
        line: Option<PlatformLine>,
    },
    /// The descriptor of a form: a common form (`common`) or a form of a
    /// metadata object of a configuration or extension. An extension writes
    /// only Comment of its forms. `line` is the platform line of the set's
    /// format; it decides whether the form has an interface compatibility
    /// mode (INV.SOURCE.PROFILE-CAPABILITIES).
    FormDescriptor {
        common: bool,
        extension: bool,
        line: Option<PlatformLine>,
    },
}

/// The descriptor property a form type change would need: it changes
/// together with the form content, so `props.set` only reads it.
pub const FORM_TYPE_NAMES: [&str; 2] = ["FormType", "formType"];

/// A root property, or a value of one, that a later platform line than the
/// set's adds: `can` leaves it out and an edit is refused with this reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaterLineCapability {
    pub property: &'static str,
    pub value: Option<&'static str>,
    pub since: PlatformLine,
}

impl LaterLineCapability {
    /// The reason `can` and the refusal give, naming the set's format and line.
    pub fn reason(self, source_set: &str, line: Option<PlatformLine>) -> String {
        let subject = match self.value {
            Some(value) => format!("Value `{value}` of `{}`", self.property),
            None => format!("Property `{}`", self.property),
        };
        later_line_reason(&subject, self.since, source_set, line)
    }

    /// The `can` mark: what is missing, from which line and format.
    fn mark(self) -> Value {
        let mut mark = json!({
            "property": self.property,
            "since": self.since.to_string(),
            "format": line_format(self.since),
        });
        if let Some(value) = self.value {
            mark["value"] = json!(value);
        }
        mark
    }
}

/// Whether the profile of platform `line` lacks a configuration root
/// `property`, or its `value`: a later line adds it.
fn line_lacks(line: Option<PlatformLine>, property: &str, value: Option<&str>) -> bool {
    configuration_root_additions_after(line)
        .iter()
        .any(|addition| addition.property == property && addition.value == value)
}

/// Why `subject` is missing in a set of platform `line`: it exists from
/// line `since`. `can` and the refusal of an edit give this one reason.
pub fn later_line_reason(
    subject: &str,
    since: PlatformLine,
    source_set: &str,
    line: Option<PlatformLine>,
) -> String {
    let set = match line {
        Some(line) => format!(
            "source set `{source_set}` is in format {} (platform {line})",
            line_format(line)
        ),
        None => format!("source set `{source_set}` names no platform line"),
    };
    format!(
        "{subject} exists from platform {since} (format {}); {set}.",
        line_format(since)
    )
}

/// The Designer export format platform `line` writes.
pub fn line_format(line: PlatformLine) -> &'static str {
    let line = line.to_string();
    EXPORT_FORMAT_PLATFORM_LINES
        .iter()
        .find_map(|&(format, measured)| (line == measured).then_some(format))
        .unwrap_or("unknown")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescriptorPropertyKind {
    String,
    Boolean,
    /// A closed platform enumeration; its values are the 8.3.27 set of
    /// `crate::configuration::cf_validate_enum_allowed`.
    Enum,
    /// Named parts of one element, each a value of the property's closed
    /// enumeration (`DescriptorProperty::parts`).
    Parts,
    /// A set of distinct values of the property's closed enumeration.
    List,
    MobileList,
    PermissionMessages,
    /// Ordered references to registered objects of the property's target kinds.
    ReferenceList,
    /// A single reference to a registered configuration object.
    Reference,
}

macro_rules! descriptor_properties {
    ($($field:ident => ($name:literal, $alias:literal, $kind:ident, $subsystem:literal, $role:literal, $configuration:literal, $extension:literal)),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum DescriptorProperty {
            $($field),+
        }

        impl DescriptorProperty {
            const ALL: &'static [Self] = &[$(Self::$field),+];

            pub const fn names(self) -> &'static [&'static str] {
                match self { $(Self::$field => &[$name, $alias]),+ }
            }

            /// Whether a configuration root of some line has the property.
            const fn on_configuration_root(self) -> bool {
                match self { $(Self::$field => $configuration),+ }
            }

            /// Whether a root of the given kind, of some line, has the property.
            const fn on_root(self, extension: bool) -> bool {
                if extension {
                    match self { $(Self::$field => $extension),+ }
                } else {
                    self.on_configuration_root()
                }
            }

            pub const fn kind(self) -> DescriptorPropertyKind {
                match self { $(Self::$field => DescriptorPropertyKind::$kind),+ }
            }

            fn applies(self, site: PropertiesSite) -> bool {
                match site {
                    PropertiesSite::Subsystem => match self { $(Self::$field => $subsystem),+ },
                    PropertiesSite::Role => match self { $(Self::$field => $role),+ },
                    PropertiesSite::Configuration { extension, line } => {
                        self.on_root(extension) && !line_lacks(line, self.names()[0], None)
                    }
                    PropertiesSite::Metadata { .. } | PropertiesSite::CatalogOwner | PropertiesSite::ExternalDataSource(_) => false,
                    PropertiesSite::FormDescriptor { common, extension, line } => {
                        if extension {
                            self == Self::Comment
                        } else {
                            matches!(self, Self::Comment | Self::IncludeHelpInContents | Self::UsePurposes)
                                || (self == Self::UseInInterfaceCompatibilityMode
                                    && member_property_exists(line, form_member(common), self.names()[0]))
                        }
                    }
                    PropertiesSite::DocumentNumerator | PropertiesSite::Sequence => self == Self::Comment,
                    PropertiesSite::CommentOnly(_) | PropertiesSite::Language | PropertiesSite::CommonCommand | PropertiesSite::CommonPicture => self == Self::Comment,
                    PropertiesSite::FunctionalOption => matches!(self, Self::Location | Self::PrivilegedGetMode | Self::Comment),
                    PropertiesSite::StyleItem | PropertiesSite::PaletteColor | PropertiesSite::Queue => self == Self::Comment,
                    PropertiesSite::WSReference => matches!(self, Self::LocationUrl | Self::Comment),
                }
            }
        }
    };
}

// Columns: subsystem, role, configuration root, extension root. The root
// profile names scalar properties, and the parts of one composite property,
// with a published value set.
// Each extension root uses its own property profile. The platform
// re-export of 8.3.27 resets a configuration's own
// `ConfigurationExtensionCompatibilityMode`, so only an extension sets it.
descriptor_properties!(
    Name => ("Name", "name", String, false, false, true, false),
    LocationUrl => ("LocationURL", "locationURL", String, false, false, false, false),
    Location => ("Location", "location", String, false, false, false, false),
    PrivilegedGetMode => ("PrivilegedGetMode", "privilegedGetMode", Boolean, false, false, false, false),
    Synonym => ("Synonym", "synonym", String, true, true, true, true),
    Comment => ("Comment", "comment", String, true, true, true, true),
    Explanation => ("Explanation", "explanation", String, true, false, false, false),
    IncludeHelpInContents => ("IncludeHelpInContents", "includeHelpInContents", Boolean, true, false, true, false),
    IncludeInCommandInterface => ("IncludeInCommandInterface", "includeInCommandInterface", Boolean, true, false, false, false),
    UseOneCommand => ("UseOneCommand", "useOneCommand", Boolean, true, false, false, false),
    Vendor => ("Vendor", "vendor", String, false, false, true, true),
    Version => ("Version", "version", String, false, false, true, true),
    UpdateCatalogAddress => ("UpdateCatalogAddress", "updateCatalogAddress", String, false, false, true, false),
    BriefInformation => ("BriefInformation", "briefInformation", String, false, false, true, true),
    DetailedInformation => ("DetailedInformation", "detailedInformation", String, false, false, true, true),
    Copyright => ("Copyright", "copyright", String, false, false, true, true),
    VendorInformationAddress => ("VendorInformationAddress", "vendorInformationAddress", String, false, false, true, true),
    ConfigurationInformationAddress => ("ConfigurationInformationAddress", "configurationInformationAddress", String, false, false, true, true),
    UseManagedFormInOrdinaryApplication => ("UseManagedFormInOrdinaryApplication", "useManagedFormInOrdinaryApplication", Boolean, false, false, true, false),
    UseOrdinaryFormInManagedApplication => ("UseOrdinaryFormInManagedApplication", "useOrdinaryFormInManagedApplication", Boolean, false, false, true, false),
    CompatibilityMode => ("CompatibilityMode", "compatibilityMode", Enum, false, false, true, false),
    ConfigurationExtensionCompatibilityMode => ("ConfigurationExtensionCompatibilityMode", "configurationExtensionCompatibilityMode", Enum, false, false, false, true),
    InterfaceCompatibilityMode => ("InterfaceCompatibilityMode", "interfaceCompatibilityMode", Enum, false, false, true, false),
    DefaultRunMode => ("DefaultRunMode", "defaultRunMode", Enum, false, false, true, false),
    ScriptVariant => ("ScriptVariant", "scriptVariant", Enum, false, false, true, true),
    DataLockControlMode => ("DataLockControlMode", "dataLockControlMode", Enum, false, false, true, false),
    ObjectAutonumerationMode => ("ObjectAutonumerationMode", "objectAutonumerationMode", Enum, false, false, true, false),
    ModalityUseMode => ("ModalityUseMode", "modalityUseMode", Enum, false, false, true, false),
    SynchronousPlatformExtensionAndAddInCallUseMode => ("SynchronousPlatformExtensionAndAddInCallUseMode", "synchronousPlatformExtensionAndAddInCallUseMode", Enum, false, false, true, false),
    MainClientApplicationWindowMode => ("MainClientApplicationWindowMode", "mainClientApplicationWindowMode", Enum, false, false, true, false),
    Caption => ("Caption", "caption", String, false, false, true, true),
    ShortCaption => ("ShortCaption", "shortCaption", String, false, false, true, true),
    MainClientApplicationWindowInterfaceVariant => ("MainClientApplicationWindowInterfaceVariant", "mainClientApplicationWindowInterfaceVariant", Enum, false, false, true, false),
    ClientApplicationTheme => ("ClientApplicationTheme", "clientApplicationTheme", Enum, false, false, true, false),
    ClientApplicationWindowsOpenVariant => ("ClientApplicationWindowsOpenVariant", "clientApplicationWindowsOpenVariant", Enum, false, false, true, false),
    Version85InterfaceMigrationMode => ("Version85InterfaceMigrationMode", "version85InterfaceMigrationMode", Enum, false, false, true, false),
    ActionOnConfigurationObjectMissing => ("ActionOnConfigurationObjectMissing", "actionOnConfigurationObjectMissing", Enum, false, false, false, true),
    DefaultExtensionPropertyCheckAction => ("DefaultExtensionPropertyCheckAction", "defaultExtensionPropertyCheckAction", Enum, false, false, false, true),
    TypeReductionByConfigurationExtensionMode => ("TypeReductionByConfigurationExtensionMode", "typeReductionByConfigurationExtensionMode", Enum, false, false, false, true),
    ActionOnExtendedConfigurationObjectsMissing => ("ActionOnExtendedConfigurationObjectsMissing", "actionOnExtendedConfigurationObjectsMissing", Parts, false, false, false, true),
    UsedMobileApplicationFunctionalities => ("UsedMobileApplicationFunctionalities", "usedMobileApplicationFunctionalities", List, false, false, true, false),
    MobileApplicationPermissionMessages => ("MobileApplicationPermissionMessages", "mobileApplicationPermissionMessages", PermissionMessages, false, false, true, false),
    DefaultStyle => ("DefaultStyle", "defaultStyle", Reference, false, false, true, false),
    DefaultInterface => ("DefaultInterface", "defaultInterface", Reference, false, false, true, false),
    DefaultReportAppearanceTemplate => ("DefaultReportAppearanceTemplate", "defaultReportAppearanceTemplate", Reference, false, false, true, false),
    DefaultLanguage => ("DefaultLanguage", "defaultLanguage", Reference, false, false, true, false),
    CommonSettingsStorage => ("CommonSettingsStorage", "commonSettingsStorage", Reference, false, false, true, false),
    ReportsUserSettingsStorage => ("ReportsUserSettingsStorage", "reportsUserSettingsStorage", Reference, false, false, true, false),
    ReportsVariantsStorage => ("ReportsVariantsStorage", "reportsVariantsStorage", Reference, false, false, true, false),
    FormDataSettingsStorage => ("FormDataSettingsStorage", "formDataSettingsStorage", Reference, false, false, true, false),
    DynamicListsUserSettingsStorage => ("DynamicListsUserSettingsStorage", "dynamicListsUserSettingsStorage", Reference, false, false, true, false),
    UrlExternalDataStorage => ("URLExternalDataStorage", "urlExternalDataStorage", Reference, false, false, true, false),
    DefaultRoles => ("DefaultRoles", "defaultRoles", ReferenceList, false, false, true, false),
    MobileApplicationUrls => ("MobileApplicationURLs", "mobileApplicationURLs", MobileList, false, false, true, false),
    AllowedIncomingShareRequestTypes => ("AllowedIncomingShareRequestTypes", "allowedIncomingShareRequestTypes", MobileList, false, false, true, false),
    AdditionalFullTextSearchDictionaries => ("AdditionalFullTextSearchDictionaries", "additionalFullTextSearchDictionaries", ReferenceList, false, false, true, false),
    StandaloneConfigurationRestrictionRoles => ("StandaloneConfigurationRestrictionRoles", "standaloneConfigurationRestrictionRoles", ReferenceList, false, false, true, false),
    UsePurposes => ("UsePurposes", "usePurposes", List, false, false, true, false),
    // Form descriptor properties (`PropertiesSite::FormDescriptor`).
    UseInInterfaceCompatibilityMode => ("UseInInterfaceCompatibilityMode", "useInInterfaceCompatibilityMode", Enum, false, false, false, false),
);

pub const CONFIGURATION_REFERENCES: &[DescriptorProperty] = &[
    DescriptorProperty::DefaultStyle,
    DescriptorProperty::DefaultInterface,
    DescriptorProperty::DefaultReportAppearanceTemplate,
    DescriptorProperty::CommonSettingsStorage,
    DescriptorProperty::ReportsUserSettingsStorage,
    DescriptorProperty::ReportsVariantsStorage,
    DescriptorProperty::FormDataSettingsStorage,
    DescriptorProperty::DynamicListsUserSettingsStorage,
    DescriptorProperty::UrlExternalDataStorage,
];

pub const CONFIGURATION_REFERENCE_LISTS: &[DescriptorProperty] = &[
    DescriptorProperty::AdditionalFullTextSearchDictionaries,
    DescriptorProperty::StandaloneConfigurationRestrictionRoles,
];

/// The member kind of a form descriptor in the line tables.
const fn form_member(common: bool) -> &'static str {
    if common {
        "CommonForm"
    } else {
        "Form"
    }
}

/// Localized properties read and written on a configuration descriptor.
pub const CONFIGURATION_LOCALIZED_PROPERTIES: &[(&str, &str)] = &[
    ("Synonym", "synonym"),
    ("Caption", "caption"),
    ("ShortCaption", "shortCaption"),
    ("BriefInformation", "briefInformation"),
    ("DetailedInformation", "detailedInformation"),
    ("Copyright", "copyright"),
    ("VendorInformationAddress", "vendorInformationAddress"),
    (
        "ConfigurationInformationAddress",
        "configurationInformationAddress",
    ),
];

impl DescriptorProperty {
    pub const fn reference_kinds(self) -> &'static [NodeKind] {
        match self {
            Self::AdditionalFullTextSearchDictionaries => {
                &[NodeKind::CommonTemplate, NodeKind::Constant]
            }
            Self::DefaultRoles | Self::StandaloneConfigurationRestrictionRoles => &[NodeKind::Role],
            Self::DefaultStyle => &[NodeKind::Style],
            Self::DefaultInterface => &[NodeKind::OrdinaryInterface],
            Self::DefaultReportAppearanceTemplate => &[NodeKind::CommonTemplate],
            Self::DefaultLanguage => &[NodeKind::Language],
            Self::CommonSettingsStorage
            | Self::ReportsUserSettingsStorage
            | Self::ReportsVariantsStorage
            | Self::FormDataSettingsStorage
            | Self::DynamicListsUserSettingsStorage
            | Self::UrlExternalDataStorage => &[NodeKind::SettingsStorage],
            _ => &[],
        }
    }

    /// Localized properties keep one value per language; the others are
    /// plain element text.
    pub const fn localized(self) -> bool {
        matches!(
            self,
            Self::Synonym
                | Self::Explanation
                | Self::BriefInformation
                | Self::DetailedInformation
                | Self::Copyright
                | Self::VendorInformationAddress
                | Self::ConfigurationInformationAddress
                | Self::Caption
                | Self::ShortCaption
        )
    }

    /// The closed value set of an enumerated property in the line it first
    /// exists in. A compatibility mode leaves out `DontUse`: the platform
    /// reads it back as another mode.
    pub fn allowed_values(self) -> &'static [&'static str] {
        let values = match self {
            Self::MainClientApplicationWindowInterfaceVariant => {
                &["NavigationLeft", "NavigationTop"][..]
            }
            Self::ClientApplicationTheme => &["Auto", "Light", "Dark"],
            Self::ClientApplicationWindowsOpenVariant => &["OpenDataInTabs", "OpenDataInDialogs"],
            Self::Version85InterfaceMigrationMode => &["Use", "DontUse"],
            // The 8.5.4 extension root: the values 8.5.4 loads and exports
            // back unchanged (`ActionOnExtensionCheckFailure` and
            // `TypeReductionMode` of its XDTO).
            Self::ActionOnConfigurationObjectMissing
            | Self::DefaultExtensionPropertyCheckAction
            | Self::ActionOnExtendedConfigurationObjectsMissing => {
                &["Error", "Warning", "Ignore", "Auto"]
            }
            Self::TypeReductionByConfigurationExtensionMode => {
                &["TransformValues", "DeleteData", "Deny"]
            }
            Self::UsedMobileApplicationFunctionalities => {
                crate::configuration::MOBILE_FUNCTIONALITIES
            }
            // `ApplicationUsePurpose` and `UseInInterfaceCompatibilityMode`
            // of the platform XDTO.
            Self::UsePurposes => &["PlatformApplication", "MobilePlatformApplication"],
            Self::UseInInterfaceCompatibilityMode => &["Any", "Taxi", "Version85"],
            _ => crate::configuration::cf_validate_enum_allowed(self.names()[0]),
        };
        match (self, values.split_first()) {
            (
                Self::CompatibilityMode | Self::ConfigurationExtensionCompatibilityMode,
                Some((&"DontUse", modes)),
            ) => modes,
            _ => values,
        }
    }

    /// The parts of a composite property, each with its two spellings, in
    /// the order the platform writes them; every part takes the values of
    /// the property.
    pub const fn parts(self) -> &'static [[&'static str; 2]] {
        match self {
            Self::ActionOnExtendedConfigurationObjectsMissing => &[
                ["AdoptedObject", "adoptedObject"],
                ["NotifiedObject", "notifiedObject"],
                ["CheckedObject", "checkedObject"],
                ["ExtendedObject", "extendedObject"],
            ],
            _ => &[],
        }
    }

    /// The values of an enumerated property in a set of platform `line`.
    pub fn allowed_values_in(self, line: Option<PlatformLine>) -> Vec<&'static str> {
        if self == Self::UsedMobileApplicationFunctionalities {
            return crate::configuration::mobile_functionalities_in(line);
        }
        let mut values = self.allowed_values().to_vec();
        let property = self.names()[0];
        values.extend(
            configuration_root_additions_after(None)
                .into_iter()
                .filter(|addition| addition.property == property)
                .filter_map(|addition| addition.value)
                .filter(|value| !line_lacks(line, property, Some(value))),
        );
        values
    }
}

impl PropertiesSite {
    /// The profile of an operation site: a source-set root selects the root
    /// profile of its kind, any other address its descriptor owner.
    pub fn from_site(site: &unica_source_contract::context::OperationSite<'_>) -> Option<Self> {
        if site.route() == unica_source_contract::route::RouteClass::Configuration {
            let source = site.source();
            return Self::root_of(
                source.kind(),
                source.classification_profile().semantic_line(),
            );
        }
        let profile = Self::from_address(site.at(), site.source().kind())?
            .at_line(site.source().classification_profile().semantic_line());
        if site.source().kind() != unica_source_contract::SourceSetKind::Configuration {
            // An extension adopts WS references and languages; only their own
            // Comment belongs to the extension.
            match profile {
                Self::WSReference => return Some(Self::CommentOnly(NodeKind::WsReference)),
                Self::Language => return Some(Self::CommentOnly(NodeKind::Language)),
                _ => {}
            }
        }
        Some(profile)
    }

    /// The root profile of a source set of platform `line`; external
    /// processors and reports have none.
    pub fn root_of(
        kind: unica_source_contract::SourceSetKind,
        line: Option<PlatformLine>,
    ) -> Option<Self> {
        match kind {
            unica_source_contract::SourceSetKind::Configuration => Some(Self::Configuration {
                extension: false,
                line,
            }),
            unica_source_contract::SourceSetKind::Extension => Some(Self::Configuration {
                extension: true,
                line,
            }),
            _ => None,
        }
    }

    /// The properties and values of a configuration root that the line of
    /// its set does not have, each with the line it exists from
    /// (INV.SOURCE.PROFILE-CAPABILITIES).
    pub fn later_line_capabilities(self) -> Vec<LaterLineCapability> {
        if let Self::FormDescriptor {
            common,
            extension: false,
            line,
        } = self
        {
            let property = DescriptorProperty::UseInInterfaceCompatibilityMode.names()[0];
            return member_property_since(form_member(common), property)
                .filter(|_| !member_property_exists(line, form_member(common), property))
                .map(|since| LaterLineCapability {
                    property,
                    value: None,
                    since,
                })
                .into_iter()
                .collect();
        }
        let Self::Configuration { extension, line } = self else {
            return Vec::new();
        };
        configuration_root_additions_after(line)
            .into_iter()
            .filter(|addition| {
                DescriptorProperty::ALL
                    .iter()
                    .any(|field| field.on_root(extension) && field.names()[0] == addition.property)
            })
            .map(|addition| LaterLineCapability {
                property: addition.property,
                value: addition.value,
                since: addition.since,
            })
            .collect()
    }

    /// Read routing is deliberately irrelevant here: CommonModule is read as
    /// a module and still owns a metadata descriptor. Members do not acquire
    /// the owner's write profile; a nested subsystem owns a descriptor of its
    /// own and the subsystem profile with it.
    pub fn from_address(at: &QualifiedAddress, source_kind: SourceSetKind) -> Option<Self> {
        if let Some(kind) = crate::external_data_source::kind(at.segments()) {
            return (source_kind == SourceSetKind::Configuration)
                .then_some(Self::ExternalDataSource(kind));
        }
        if let Some(owner) = at.form_metadata_owner() {
            // The workspace plans no metadata write in an external processor
            // or report, so their forms offer no property edit.
            if !matches!(
                source_kind,
                SourceSetKind::Configuration | SourceSetKind::Extension
            ) {
                return None;
            }
            return Some(Self::FormDescriptor {
                common: owner.segments().len() == 1,
                extension: source_kind == SourceSetKind::Extension,
                line: None,
            });
        }
        if at.segments().len() > 1
            && at
                .segments()
                .iter()
                .all(|segment| segment.kind() == NodeKind::Subsystem && segment.name().is_some())
        {
            return Some(Self::Subsystem);
        }
        // The standard Owner attribute of a configuration's catalog.
        if matches!(at.segments(), [owner, member]
            if owner.kind() == NodeKind::Catalog && owner.name().is_some()
            && member.kind() == NodeKind::StandardAttribute && member.name() == Some("Owner"))
        {
            return (source_kind == SourceSetKind::Configuration).then_some(Self::CatalogOwner);
        }
        let [owner] = at.segments() else {
            return None;
        };
        owner.name()?;
        match owner.kind() {
            NodeKind::DocumentNumerator => Some(Self::DocumentNumerator),
            NodeKind::StyleItem => Some(Self::StyleItem),
            NodeKind::PaletteColor => Some(Self::PaletteColor),
            NodeKind::Queue => Some(Self::Queue),
            NodeKind::FunctionalOption => Some(Self::FunctionalOption),
            NodeKind::CommonCommand if source_kind == SourceSetKind::Configuration => {
                Some(Self::CommonCommand)
            }
            NodeKind::Role => Some(Self::Role),
            NodeKind::Language => Some(Self::Language),
            NodeKind::WsReference => Some(Self::WSReference),
            NodeKind::CommonPicture if source_kind == SourceSetKind::Configuration => {
                Some(Self::CommonPicture)
            }
            NodeKind::Subsystem => Some(Self::Subsystem),
            NodeKind::Sequence if source_kind == SourceSetKind::Configuration => {
                Some(Self::Sequence)
            }
            NodeKind::CommonAttribute
            | NodeKind::FunctionalOptionsParameter
            | NodeKind::SessionParameter
            | NodeKind::FilterCriterion
            | NodeKind::SettingsStorage
            | NodeKind::CommonCommand
            | NodeKind::CommonTemplate
            | NodeKind::CommonPicture
            | NodeKind::IntegrationService
            | NodeKind::XdtoPackage
            | NodeKind::Sequence
            | NodeKind::Style => Some(Self::CommentOnly(owner.kind())),
            kind => MetadataKind::parse(kind.as_str())
                .ok()
                .map(|kind| Self::Metadata { kind, source_kind }),
        }
    }

    /// The profile in a set of platform `line`: a form descriptor takes the
    /// line of its set; other address profiles do not depend on it.
    pub fn at_line(self, line: Option<PlatformLine>) -> Self {
        match self {
            Self::FormDescriptor {
                common, extension, ..
            } => Self::FormDescriptor {
                common,
                extension,
                line,
            },
            site => site,
        }
    }

    pub fn descriptor_fields(self) -> impl Iterator<Item = DescriptorProperty> {
        DescriptorProperty::ALL
            .iter()
            .copied()
            .filter(move |field| field.applies(self))
    }

    fn values_schema(self) -> Value {
        self.values_schema_with_style_capabilities(true, true)
    }

    fn values_schema_with_style_capabilities(self, comment: bool, color: bool) -> Value {
        let mut properties = Map::new();
        let mut groups = Vec::new();
        if self == Self::StyleItem && color {
            properties.insert(
                "Value".into(),
                crate::style_color::StyleItemColor::argument_schema(),
            );
        }
        if self == Self::PaletteColor {
            properties.insert(
                "Color".into(),
                json!({"type":"string", "pattern":crate::property_input::PALETTE_COLOR_PATTERN}),
            );
        }
        if self == Self::CommonPicture {
            use crate::property_input::{AVAILABILITY_FOR_APPEARANCE, AVAILABILITY_FOR_CHOICE};
            for name in [AVAILABILITY_FOR_CHOICE, AVAILABILITY_FOR_APPEARANCE] {
                properties.insert(name.into(), json!({"type":"boolean"}));
            }
        }
        if self == Self::Queue {
            properties.insert("Transactioned".into(), json!({"type":"boolean"}));
            properties.insert("AutoProcessing".into(), json!({"type":"boolean"}));
            properties.insert(
                "ProcessingPortionSize".into(),
                json!({"type":"integer", "minimum":1}),
            );
        }
        if self == Self::CommonCommand {
            properties.insert(
                "Group".into(),
                json!({
                    "type":"string",
                    "anyOf":[
                        {"enum":crate::member_read_profile::STANDARD_COMMAND_GROUPS},
                        {"pattern":r"^CommandGroup\.[^.]+$"}
                    ],
                    "description":"A standard command group or the logical address of a registered CommandGroup in this configuration."
                }),
            );
        }
        match self {
            Self::ExternalDataSource(kind) => {
                return crate::external_data_source::values_schema(kind)
            }
            Self::DocumentNumerator => {
                // The numerator's closed scalar profile plus the descriptor
                // Comment that the Designer property palette also edits.
                let mut values = crate::document_numerator::values_schema();
                let names = DescriptorProperty::Comment.names();
                for name in names {
                    values["properties"][*name] = json!({"type":"string"});
                }
                values["not"] = json!({"anyOf":[{"required":names}]});
                values["x-unica-alias-groups"] = json!([names]);
                return values;
            }
            Self::CatalogOwner => {
                properties.insert("FillFromFillingValue".into(), json!({"type":"boolean"}));
            }
            Self::Metadata { kind, source_kind } => {
                properties = metadata_property_schemas(Some(kind));
                if kind == MetadataKind::EventSubscription {
                    properties["Handler"]["pattern"] = json!(
                        r"^(?:[^:]+:CommonModule\.[^.]+\.Method\.[^.]+|CommonModule\.[^.]+\.[^.]+)$"
                    );
                    properties["Handler"]["description"] = json!(
                        "Copy the Handler address from view. Use <set>:CommonModule.<module>.Method.<method> in the subscription's source set."
                    );
                }
                // EditType is written only in a configuration's own objects.
                if source_kind != SourceSetKind::Configuration {
                    properties.remove("EditType");
                }
            }
            Self::StyleItem
            | Self::PaletteColor
            | Self::Queue
            | Self::WSReference
            | Self::CommonPicture
            | Self::FunctionalOption
            | Self::CommonCommand
            | Self::Language
            | Self::Role
            | Self::Subsystem
            | Self::Sequence
            | Self::Configuration { .. }
            | Self::FormDescriptor { .. }
            | Self::CommentOnly(_) => {
                for field in self.descriptor_fields() {
                    if self == Self::StyleItem && field == DescriptorProperty::Comment && !comment {
                        continue;
                    }
                    let schema = match field.kind() {
                        DescriptorPropertyKind::String if field == DescriptorProperty::Name => {
                            json!({
                                "type": "string",
                                "pattern": r"^[^\u0000-\u0008\u000B\u000C\u000E-\u001F\uFFFE\uFFFF]*$",
                                "description": "Configuration name as XML 1.0 text. Changing it preserves the root address and UUID."
                            })
                        }
                        DescriptorPropertyKind::String if field.localized() => {
                            crate::localized_value_schema()
                        }
                        DescriptorPropertyKind::String => json!({"type":"string"}),
                        DescriptorPropertyKind::Boolean => json!({"type":"boolean"}),
                        DescriptorPropertyKind::Enum => {
                            json!({"type":"string", "enum":self.enum_values(field)})
                        }
                        DescriptorPropertyKind::Parts => {
                            let part = json!({"type":"string", "enum":self.enum_values(field)});
                            let parts = field
                                .parts()
                                .iter()
                                .flatten()
                                .map(|name| ((*name).to_string(), part.clone()))
                                .collect::<Map<_, _>>();
                            json!({"type":"object", "additionalProperties":false,
                                "minProperties":1, "properties":parts})
                        }
                        DescriptorPropertyKind::List => json!({"type":"array", "uniqueItems":true,
                            "items":{"type":"string", "enum":self.enum_values(field)}}),
                        DescriptorPropertyKind::Reference
                            if field == DescriptorProperty::DefaultLanguage =>
                        {
                            json!({
                                "type":"string",
                                "minLength":1,
                                "description":"Address of a registered Language in this source set.",
                            })
                        }
                        DescriptorPropertyKind::Reference => json!({
                            "type":"string",
                            "description": format!(
                                "Address of a named {} in this source set. An empty string clears the reference.",
                                field.reference_kinds()[0].as_str()
                            ),
                        }),
                        DescriptorPropertyKind::PermissionMessages => json!({
                            "type":"array", "uniqueItems":true,
                            "description":"Supply each permission once to replace its translations. Omitted permissions keep their messages.",
                            "items":{
                                "type":"object", "required":["permission","description"], "additionalProperties":false,
                                "properties":{
                                    "permission":{"type":"string","enum":crate::configuration::MOBILE_PERMISSION_CODES},
                                    "description":crate::localized_value_schema()
                                }
                            }
                        }),
                        DescriptorPropertyKind::MobileList => {
                            let item = match field {
                                DescriptorProperty::MobileApplicationUrls => {
                                    json!({"type":"string"})
                                }
                                _ => json!({
                                    "type": "object",
                                    "properties": {
                                        "mime": {"type":"string"},
                                        "uti": {"type":"string"},
                                        "ext": {"type":"string"},
                                        "processingVariant": {"type":"integer", "enum":[0, 1]},
                                        "isCustom": {"type":"boolean"},
                                    },
                                    "required": ["mime", "uti", "ext", "processingVariant", "isCustom"],
                                    "additionalProperties": false,
                                }),
                            };
                            json!({"type":"array", "items":item, "description":"Ordered list. An empty array clears the property."})
                        }
                        DescriptorPropertyKind::ReferenceList => {
                            let kinds = field
                                .reference_kinds()
                                .iter()
                                .map(|kind| kind.as_str())
                                .collect::<Vec<_>>();
                            json!({
                                "type":"array",
                                "uniqueItems":true,
                                "items":{"type":"string", "minLength":1},
                                "description": format!("Ordered addresses in this source set. Allowed kinds: {}. An empty array clears the list.", kinds.join(", ")),
                            })
                        }
                    };
                    let schema = if field
                        == DescriptorProperty::UsedMobileApplicationFunctionalities
                    {
                        let mut schema = schema;
                        schema["description"] = json!("Complete set of enabled mobile capabilities. Omitted codes are disabled. An empty array disables all capabilities. Existing permission messages are preserved.");
                        schema
                    } else if field == DescriptorProperty::Location {
                        let mut schema = schema;
                        schema["description"] = json!("Existing Constant.Name, Kind.Name.Attribute.Name, Kind.Name.Resource.Name or Kind.Name.TabularSection.Name.Attribute.Name in this source set, where the owner supports that collection. Empty storage is invalid.");
                        schema
                    } else {
                        schema
                    };
                    for name in field.names() {
                        properties.insert((*name).to_string(), schema.clone());
                    }
                    groups.push(field.names());
                }
            }
        }
        if self == Self::Language {
            properties.insert(
                "LanguageCode".to_string(),
                json!({
                    "type":"string", "minLength":1,
                    "pattern":crate::language_code::LANGUAGE_CODE_PATTERN
                }),
            );
        }
        if self == Self::Sequence {
            properties.insert(
                SequenceBoundaryMode::PROPERTY.into(),
                json!({"type":"string","enum":SequenceBoundaryMode::ALL.map(SequenceBoundaryMode::as_str)}),
            );
        }
        let mut values = json!({"type":"object", "additionalProperties":false,
            "minProperties":1, "properties":properties});
        if !groups.is_empty() {
            values["not"] = json!({"anyOf":groups.iter()
                .map(|names| json!({"required":names})).collect::<Vec<_>>()});
            // Each property is a separate group. The boundary reads original
            // spellings before conversion; generic alias normalization must
            // neither merge these groups nor erase diagnostic provenance.
            values["x-unica-alias-groups"] = json!(groups);
        }
        let later = self.later_line_capabilities();
        if let (Self::Configuration { line, .. } | Self::FormDescriptor { line, .. }, false) =
            (self, later.is_empty())
        {
            // `can` names what a later line adds, with the reason the edit
            // is refused for (INV.SOURCE.PROFILE-CAPABILITIES).
            values["x-unica-later-lines"] = json!({
                "line": line.map(|line| line.to_string()),
                "format": line.map(line_format),
                "items": later.iter().map(|item| item.mark()).collect::<Vec<_>>(),
            });
        }
        values
    }

    /// The values of an enumerated `field` this site offers.
    fn enum_values(self, field: DescriptorProperty) -> Vec<&'static str> {
        match self {
            Self::Configuration { line, .. } => field.allowed_values_in(line),
            _ => field.allowed_values().to_vec(),
        }
    }

    /// The refusal of a form descriptor edit that names a property this site
    /// reads but does not write: the form type, which changes together with
    /// the form content, or any property but Comment of a form of an
    /// extension. It precedes the argument schema, which leaves them out.
    pub fn unwritten_refusal(self, values: &Map<String, Value>) -> Option<(String, String)> {
        let Self::FormDescriptor { extension, .. } = self else {
            return None;
        };
        if let Some(name) = values
            .keys()
            .find(|name| FORM_TYPE_NAMES.contains(&name.as_str()))
        {
            return Some((
                name.clone(),
                "property `FormType` is read only here: a form's type changes together with its content".into(),
            ));
        }
        // A property of a configuration's form; another name is an unknown
        // field of the argument schema.
        let name = values.keys().find(|name| {
            extension
                && [
                    DescriptorProperty::IncludeHelpInContents,
                    DescriptorProperty::UsePurposes,
                    DescriptorProperty::UseInInterfaceCompatibilityMode,
                ]
                .iter()
                .any(|field| field.names().contains(&name.as_str()))
        })?;
        Some((
            name.clone(),
            format!(
                "property `{name}` is not written for a form of an extension; only `Comment` is"
            ),
        ))
    }

    /// The refusal of a configuration root edit that names a property or
    /// value the line of `source_set` does not have; it is the reason `can`
    /// marks the same property or value with.
    pub fn later_line_refusal(
        self,
        source_set: &str,
        values: &Map<String, Value>,
    ) -> Option<(String, String)> {
        if let Self::FormDescriptor { line, .. } = self {
            let item = self.later_line_capabilities().into_iter().next()?;
            let name = values.keys().find(|name| {
                DescriptorProperty::UseInInterfaceCompatibilityMode
                    .names()
                    .contains(&name.as_str())
            })?;
            return Some((name.clone(), item.reason(source_set, line)));
        }
        let Self::Configuration { extension, line } = self else {
            return None;
        };
        let later = self.later_line_capabilities();
        for (name, value) in values {
            let Some(field) = DescriptorProperty::ALL
                .iter()
                .copied()
                .find(|field| field.on_root(extension) && field.names().contains(&name.as_str()))
            else {
                continue;
            };
            let canonical = field.names()[0];
            let missing = later.iter().find(|item| {
                item.property == canonical
                    && item.value.is_none_or(|later| {
                        value.as_str() == Some(later)
                            || (field.kind() == DescriptorPropertyKind::List
                                && value.as_array().is_some_and(|values| {
                                    values.iter().any(|value| value.as_str() == Some(later))
                                }))
                    })
            });
            if let Some(item) = missing {
                return Some((name.clone(), item.reason(source_set, line)));
            }
        }
        None
    }
}

impl PropertiesOperation {
    pub fn contract(self, site: PropertiesSite) -> OperationContract {
        match self {
            Self::Set => OperationContract {
                schema: object(&[("values", site.values_schema())], &["values"]),
                target: match site {
                    PropertiesSite::Language => "An existing registered Language of an ordinary configuration. Its Comment can change; LanguageCode changes only for an unused additional language.",
                    PropertiesSite::WSReference => "An existing registered WSReference in a configuration source set, platform XML 2.20. Its Comment and existing LocationURL properties can change.",
                    PropertiesSite::CommonPicture => "The existing registered common picture of an ordinary configuration at `<set>:CommonPicture.<name>`.",
                    PropertiesSite::PaletteColor => "The existing named PaletteColor of a configuration, platform 8.5.1 and later: `<set>:PaletteColor.<name>`.",
                    PropertiesSite::Sequence => "The existing Sequence registered in an ordinary configuration: `<set>:Sequence.<name>`.",
                    PropertiesSite::Queue => "The existing named Queue of a configuration, platform 8.5.4 and later: `<set>:Queue.<name>`.",
                    PropertiesSite::StyleItem => "The existing named StyleItem with observed Type=Color and a supported explicit Value: `<set>:StyleItem.<name>`.",
                    PropertiesSite::Configuration { extension: false, .. } => "The configuration root `<set>:Configuration`. The address selects the root property profile.",
                    PropertiesSite::Configuration { extension: true, .. } => "The extension root `<set>:Configuration`. The address selects the extension's own property profile.",
                    PropertiesSite::FormDescriptor { extension: true, .. } => "The existing descriptor of a form in an extension: `<set>:CommonForm.Name.Metadata` or `<set>:Kind.Name.Form.Name.Metadata`. An extension changes only Comment of its forms.",
                    PropertiesSite::FormDescriptor { common: true, .. } => "The existing common form descriptor at `<set>:CommonForm.Name.Metadata`.",
                    PropertiesSite::FormDescriptor { .. } => "The existing descriptor of a form of a metadata object at `<set>:Kind.Name.Form.Name.Metadata`.",
                    PropertiesSite::CatalogOwner => "The standard Owner attribute at `<set>:Catalog.Name.StandardAttribute.Owner` in a configuration source.",
                    PropertiesSite::ExternalDataSource(_) => "The registered external data source object or member at its full logical address in an ordinary configuration.",
                    PropertiesSite::CommentOnly(_) => "The existing named root metadata descriptor at `<set>:Kind.Name`. This profile changes only Comment.",
                    PropertiesSite::CommonCommand => "The named CommonCommand registered in a configuration source set. It may be created by an earlier operation in the same apply.",
                    _ => "The existing named top-level metadata object, role or subsystem, or a nested subsystem, at its full address. The address selects the property profile.",
                },
                effect: "Change the supplied descriptor properties, preserving identity, other properties, translations and companion files.",
                notes: match site {
                    PropertiesSite::Language => "Comment/comment is an exact string; an empty string clears it. LanguageCode is a nonempty string without the platform's reserved characters; custom codes are allowed. A LanguageCode change requires an unused additional language, no code collision, and no texts or embedded help bound to either the old or new code. XML and literal NStr/НСтр dependencies are checked in original and final sources; an unprovable dependency refuses the change. No translation migration is performed. An equivalent value preserves bytes. In an extension a language is adopted: its code is set in the main configuration and only Comment changes. Preview writes nothing; execute only the saved execution token.",
                    PropertiesSite::WSReference => "LocationURL and optional Comment/comment are exact strings; an empty string clears the supplied field. Comment-only edits do not validate LocationURL; mixed edits validate both fields before publication. Missing or damaged fields are refused. Editing preserves identity, registration and the local WSDL; it does not download WSDL/imports or generate a client. Preview writes nothing; publish only its execution token. Changes to the descriptor or configuration registration invalidate the saved plan.",
                    PropertiesSite::Sequence => "MoveBoundaryOnPosting is DontMove or Move. Changing the mode requires an existing valid XML property and preserves the sequence's identity, documents, dimensions and module. Comment/comment is independently editable. Preview writes nothing; publish only its execution token.",
                    PropertiesSite::CommonPicture => "AvailabilityForChoice and AvailabilityForAppearance take JSON booleans. Each supplied flag requires an existing readable XML property. Omitted flags keep their values; an unchanged value preserves bytes. Comment/comment accepts an exact string, including empty. Preview writes nothing; execute only its saved execution token.",
                    PropertiesSite::Queue => "Transactioned, AutoProcessing, ProcessingPortionSize and Comment/comment are accepted, at least one of them. Transactioned and AutoProcessing are JSON booleans; ProcessingPortionSize is a whole number above zero. An empty Comment clears the comment, and simultaneous Comment/comment aliases are refused. Name, synonym, dimensions, attributes, identity and bytes outside the supplied properties stay. The same value is a byte-preserving no-op. Arguments are checked before descriptor state. Preview writes nothing; execute only its saved executionToken.",
                    PropertiesSite::PaletteColor => "Color and Comment/comment are accepted, at least one of them. Color is #RRGGBB; other color forms, an empty string and null are refused. An empty Comment clears the comment, and simultaneous Comment/comment aliases are refused. Name, synonym, identity and bytes outside the supplied Color/Comment stay. The same color in another letter case is a byte-preserving no-op. Arguments are checked before descriptor state. Preview writes nothing; execute only its saved executionToken.",
                    PropertiesSite::StyleItem => "Color Value and optional string Comment/comment are accepted: #RRGGBB or an enumerated web/builtin style color. Empty Value, null and arbitrary XML are refused; empty Comment clears the comment, and simultaneous Comment/comment aliases are refused. Type, identity and bytes outside supplied Value/Comment stay. Font/Border, missing/damaged Value and unmodelled colors have no color write capability. The same semantic color is a byte-preserving no-op, including prefix aliases and RGB case. Arguments are checked before descriptor state. Preview writes nothing; execute only its saved executionToken.",
                    PropertiesSite::FormDescriptor { extension: false, .. } => "values is a nonempty object of Comment, IncludeHelpInContents, UsePurposes and, from platform 8.5.1, UseInInterfaceCompatibilityMode; use one spelling of each. Comment is an exact string, an empty one clears it. IncludeHelpInContents is a JSON boolean. UsePurposes is the whole set of distinct application purposes; an empty array clears it. FormType is read only: a form's type changes together with its content. An absent property is written in the place the platform writes it. The same value is a byte-preserving no-op. Name, synonym, identity, content and module stay. Preview writes nothing; execute only its saved executionToken.",
                    PropertiesSite::FormDescriptor { extension: true, .. } => "Comment/comment is an exact string; an empty string clears it. An extension changes no other property of its forms. Preview writes nothing; execute only its saved executionToken.",
                    PropertiesSite::CommonCommand => "Group is a standard group or a reference written CommandGroup.Name, registered in this configuration. An empty Group is invalid. Comment/comment uses one spelling and an empty string clears it. Preview writes nothing; execute only its saved executionToken.",
                    _ => "values is a nonempty object. Use JSON booleans for flags. An empty string clears text where the property allows it; Location requires a nonempty storage reference. null is not omission. Use one spelling of each property, never both aliases. Argument errors are checked before descriptor state; valid arguments still require an existing readable descriptor. Preview writes nothing; execute only the saved execution token.",
                },
                example_args: match site {
                    PropertiesSite::CatalogOwner => json!({"values":{"FillFromFillingValue":true}}),
                    PropertiesSite::DocumentNumerator => json!({"values":{"NumberLength":12,"CheckUnique":true}}),
                    PropertiesSite::WSReference => json!({"values":{"LocationURL":"https://example.invalid/service?wsdl"}}),
                    PropertiesSite::FunctionalOption => json!({"values":{"Location":"Constant.UseGoods","PrivilegedGetMode":true}}),
                    PropertiesSite::CommonCommand => json!({"values":{"Group":"NavigationPanelOrdinary"}}),
                    PropertiesSite::Configuration { .. } => json!({"values":{"Version":"1.0.0.2"}}),
                    PropertiesSite::StyleItem => json!({"values":{"Value":"#F0F0F0"}}),
                    PropertiesSite::PaletteColor => json!({"values":{"Color":"#1A2B3C"}}),
                    PropertiesSite::Sequence => json!({"values":{SequenceBoundaryMode::PROPERTY:SequenceBoundaryMode::Move.as_str()}}),
                    PropertiesSite::Queue => json!({"values":{"ProcessingPortionSize":500}}),
                    PropertiesSite::Language => json!({"values":{"LanguageCode":"de"}}),
                    PropertiesSite::FormDescriptor { extension: false, .. } => json!({"values":{"IncludeHelpInContents":true,"UsePurposes":["PlatformApplication"]}}),
                    _ => json!({"values":{"Comment":"Updated comment"}}),
                },
                help: match site {
                    PropertiesSite::ExternalDataSource(_) | PropertiesSite::WSReference | PropertiesSite::CommonPicture | PropertiesSite::Metadata { .. } | PropertiesSite::DocumentNumerator | PropertiesSite::CommentOnly(_) | PropertiesSite::FormDescriptor { .. } | PropertiesSite::FunctionalOption | PropertiesSite::CommonCommand | PropertiesSite::StyleItem | PropertiesSite::PaletteColor | PropertiesSite::Queue | PropertiesSite::Sequence | PropertiesSite::Language | PropertiesSite::CatalogOwner => "skills/meta-edit/SKILL.md",
                    PropertiesSite::Role => "skills/role-edit/SKILL.md",
                    PropertiesSite::Subsystem => "skills/subsystem-edit/SKILL.md",
                    PropertiesSite::Configuration { .. } => "skills/cf-edit/SKILL.md",
                },
                format_validators: &[],
            },
        }
    }
}

impl unica_operations::FamilyOperation for PropertiesOperation {
    type Observation = crate::style_color::StyleItemPropertiesObservation;
    fn needs_observation(
        self,
        site: Option<&unica_source_contract::context::OperationSite<'_>>,
    ) -> bool {
        site.and_then(PropertiesSite::from_site) == Some(PropertiesSite::StyleItem)
    }
    fn admits_observation(self, observation: Option<&Self::Observation>) -> bool {
        observation.is_some_and(|observed| observed.comment || observed.color.is_some())
    }
    fn family(self) -> unica_operations::OperationFamily {
        unica_operations::OperationFamily::Properties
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
        self.applicability().matches(site)
    }
    fn contract(self) -> Option<unica_operation_contract::OperationContract> {
        None
    }
    fn content_resource(self) -> Option<&'static str> {
        None
    }

    fn contract_at(
        self,
        site: &unica_source_contract::context::OperationSite<'_>,
    ) -> Option<unica_operation_contract::OperationContract> {
        PropertiesSite::from_site(site).map(|profile| self.contract(profile))
    }

    fn contract_at_with_observation(
        self,
        site: &unica_source_contract::context::OperationSite<'_>,
        observation: Option<&Self::Observation>,
    ) -> Option<OperationContract> {
        let profile = PropertiesSite::from_site(site)?;
        if profile != PropertiesSite::StyleItem {
            return Some(self.contract(profile));
        }
        let observed = observation?;
        if !observed.comment && observed.color.is_none() {
            return None;
        }
        if observed.color.is_none() {
            return Some(self.contract(PropertiesSite::CommentOnly(NodeKind::StyleItem)));
        }
        let mut contract = self.contract(profile);
        contract.schema = object(
            &[(
                "values",
                profile.values_schema_with_style_capabilities(observed.comment, true),
            )],
            &["values"],
        );
        if !observed.comment {
            contract.notes = "Only Value is writable on this descriptor: #RRGGBB or an enumerated web/builtin style color. Comment has no confirmed write capability. Type, identity and bytes outside Value stay. The same semantic color is a byte-preserving no-op. Preview writes nothing; execute only its saved executionToken.";
        }
        Some(contract)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rule: INV.WIRE.V13-CAN-DICTIONARY
    #[test]
    fn configuration_purposes_and_default_roles_share_the_closed_root_contract() {
        let schema_for = |extension| {
            PropertiesOperation::Set
                .contract(PropertiesSite::Configuration {
                    extension,
                    line: Some(PlatformLine::new(8, 3, 27)),
                })
                .schema
        };
        let schema = schema_for(false);
        let oracle = jsonschema::validator_for(&schema).unwrap();
        for values in [
            json!({"usePurposes": [], "defaultRoles": []}),
            json!({"UsePurposes": ["MobilePlatformApplication", "PlatformApplication"],
                "DefaultRoles": ["main:Role.Reader"]}),
        ] {
            assert!(oracle.is_valid(&json!({"values":values})), "{values}");
        }
        for values in [
            json!({"usePurposes": null}),
            json!({"usePurposes": ["Unknown"]}),
            json!({"usePurposes": ["PlatformApplication", "PlatformApplication"]}),
            json!({"defaultRoles": "main:Role.Reader"}),
            json!({"defaultRoles": ["main:Role.Reader", "main:Role.Reader"]}),
        ] {
            assert!(!oracle.is_valid(&json!({"values":values})), "{values}");
        }
        let extension = schema_for(true);
        let extension = jsonschema::validator_for(&extension).unwrap();
        assert!(!extension.is_valid(&json!({"values":{"usePurposes":["PlatformApplication"]}})));
        assert!(!extension.is_valid(&json!({"values":{"defaultRoles":[]}})));
    }

    /// rule: INV.SOURCE.PROFILE-CAPABILITIES
    #[test]
    fn can_offers_the_root_properties_and_values_of_the_set_line() {
        use unica_source_contract::context::{OperationSite, SourceSetTraits};
        use unica_source_contract::route::RouteClass;
        use unica_source_contract::SourceProfile;
        let at = QualifiedAddress::parse("main:Configuration").unwrap();
        let contract = |line: PlatformLine| {
            let profile = SourceProfile::platform_xml_of_line(line).unwrap();
            let source = SourceSetTraits::from_profiles(
                SourceSetKind::Configuration,
                Some(profile),
                profile,
            );
            let site = OperationSite::from_route(&at, source, RouteClass::Configuration);
            PropertiesOperation::Set
                .descriptor()
                .argument_contract_at(&site)
                .unwrap()
        };

        let old = contract(PlatformLine::new(8, 3, 27));
        let values = &old.schema["properties"]["values"];
        for name in [
            "ClientApplicationTheme",
            "clientApplicationTheme",
            "Caption",
            "Version85InterfaceMigrationMode",
        ] {
            assert!(values["properties"].get(name).is_none(), "{name}");
        }
        assert!(!values["properties"]["InterfaceCompatibilityMode"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("Version8_5")));
        let later = &values["x-unica-later-lines"];
        assert_eq!(later["line"], "8.3.27");
        assert_eq!(later["format"], "2.20");
        let items = later["items"].as_array().unwrap();
        assert!(items.contains(&json!({
            "property":"ClientApplicationTheme","since":"8.5.1","format":"2.21"
        })));
        assert!(items.contains(&json!({
            "property":"InterfaceCompatibilityMode","value":"Version8_5",
            "since":"8.5.1","format":"2.21"
        })));
        let oracle = jsonschema::validator_for(&old.schema).unwrap();
        assert!(!oracle.is_valid(&json!({"values":{"ClientApplicationTheme":"Dark"}})));

        for line in [PlatformLine::new(8, 5, 1), PlatformLine::new(8, 5, 4)] {
            let new = contract(line);
            let values = &new.schema["properties"]["values"];
            assert_eq!(
                values["properties"]["ClientApplicationTheme"]["enum"],
                json!(["Auto", "Light", "Dark"])
            );
            assert!(values["properties"]["InterfaceCompatibilityMode"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("Version8_5")));
            // 8.5.1 lacks only the modes of 8.5.4; 8.5.4 lacks nothing.
            let later = values["x-unica-later-lines"]["items"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .map(|item| item["value"].as_str().unwrap_or_default())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let expected: &[&str] = if line == PlatformLine::new(8, 5, 1) {
                &["Version8_5_4"]
            } else {
                &[]
            };
            assert_eq!(later, expected, "{line}");
            let oracle = jsonschema::validator_for(&new.schema).unwrap();
            assert!(oracle.is_valid(&json!({"values":{
                "ClientApplicationTheme":"Dark","InterfaceCompatibilityMode":"Version8_5",
                "caption":"ru = 'Учёт'"
            }})));
        }

        // The refusal of an edit gives the reason `can` marks it with.
        let site = PropertiesSite::root_of(
            SourceSetKind::Configuration,
            Some(PlatformLine::new(8, 3, 27)),
        )
        .unwrap();
        let values = json!({"Comment":"x","clientApplicationTheme":"Dark"});
        assert_eq!(
            site.later_line_refusal("main", values.as_object().unwrap()),
            Some((
                "clientApplicationTheme".to_string(),
                "Property `ClientApplicationTheme` exists from platform 8.5.1 (format 2.21); source set `main` is in format 2.20 (platform 8.3.27).".to_string()
            ))
        );
        let values = json!({"InterfaceCompatibilityMode":"Taxi"});
        assert_eq!(
            site.later_line_refusal("main", values.as_object().unwrap()),
            None
        );
        // An extension root has of the later lines its captions (the
        // empty_extension export of 2.21), the actions of 8.5.4 and its own
        // compatibility modes, none of the 8.5 interface properties.
        let extension =
            PropertiesSite::root_of(SourceSetKind::Extension, Some(PlatformLine::new(8, 3, 27)))
                .unwrap();
        assert_eq!(
            extension
                .later_line_capabilities()
                .iter()
                .map(|item| (item.property, item.value))
                .collect::<Vec<_>>(),
            vec![
                ("Caption", None),
                ("ShortCaption", None),
                ("ActionOnConfigurationObjectMissing", None),
                ("DefaultExtensionPropertyCheckAction", None),
                ("TypeReductionByConfigurationExtensionMode", None),
                ("ActionOnExtendedConfigurationObjectsMissing", None),
                (
                    "ConfigurationExtensionCompatibilityMode",
                    Some("Version8_5_1")
                ),
                (
                    "ConfigurationExtensionCompatibilityMode",
                    Some("Version8_5_4")
                ),
            ]
        );
    }

    /// rule: INV.SOURCE.PROFILE-CAPABILITIES
    #[test]
    fn mobile_functionality_contract_and_refusal_use_the_same_line() {
        let older = PropertiesSite::root_of(
            SourceSetKind::Configuration,
            Some(PlatformLine::new(8, 3, 24)),
        )
        .unwrap();
        let newer = PropertiesSite::root_of(
            SourceSetKind::Configuration,
            Some(PlatformLine::new(8, 3, 25)),
        )
        .unwrap();
        let values = json!({"UsedMobileApplicationFunctionalities":["TextToSpeech"]});
        let args = json!({"values":values});
        let older_contract = PropertiesOperation::Set.contract(older);
        let newer_contract = PropertiesOperation::Set.contract(newer);
        let older_validator = jsonschema::validator_for(&older_contract.schema).unwrap();
        let newer_validator = jsonschema::validator_for(&newer_contract.schema).unwrap();
        assert!(!older_validator.is_valid(&args));
        assert!(newer_validator.is_valid(&args));
        for name in DescriptorProperty::UsedMobileApplicationFunctionalities.names() {
            assert!(older_validator.is_valid(&json!({"values":{(*name):[]}})));
            assert!(newer_validator.is_valid(&json!({"values":{(*name):["Camera","Biometrics"]}})));
            for invalid in [
                json!(["Camera", "Camera"]),
                json!(["UnknownCapability"]),
                json!([{"functionality":"Camera","use":true}]),
            ] {
                assert!(!newer_validator.is_valid(&json!({"values":{(*name):invalid}})));
            }
        }
        let extension =
            PropertiesSite::root_of(SourceSetKind::Extension, Some(PlatformLine::new(8, 3, 25)))
                .unwrap();
        let extension_contract = PropertiesOperation::Set.contract(extension);
        assert!(!jsonschema::validator_for(&extension_contract.schema)
            .unwrap()
            .is_valid(&args));
        let refusal = older
            .later_line_refusal("main", values.as_object().unwrap())
            .unwrap();
        assert_eq!(refusal.1, "Value `TextToSpeech` of `UsedMobileApplicationFunctionalities` exists from platform 8.3.25 (format 2.18); source set `main` is in format 2.17 (platform 8.3.24).");
        let later = &older_contract.schema["properties"]["values"]["x-unica-later-lines"];
        assert_eq!(later["format"], "2.17");
        assert!(later["items"].as_array().unwrap().contains(&json!({
            "property":"UsedMobileApplicationFunctionalities","value":"TextToSpeech",
            "since":"8.3.25","format":"2.18"
        })));
        assert_eq!(
            newer.later_line_refusal("main", values.as_object().unwrap()),
            None
        );
    }

    /// `can` of an extension root of 8.5.4 offers its actions; the composite
    /// one takes the named parts, each a value of the property.
    /// rule: INV.SOURCE.PROFILE-CAPABILITIES
    #[test]
    fn can_offers_the_extension_root_actions_of_8_5_4() {
        let site =
            PropertiesSite::root_of(SourceSetKind::Extension, Some(PlatformLine::new(8, 5, 4)))
                .unwrap();
        assert!(site.later_line_capabilities().is_empty());
        let contract = PropertiesOperation::Set.contract(site);
        let oracle = jsonschema::validator_for(&contract.schema).unwrap();
        assert!(oracle.is_valid(&json!({"values":{
            "TypeReductionByConfigurationExtensionMode":"DeleteData",
            "ScriptVariant":"English",
            "actionOnExtendedConfigurationObjectsMissing":{"AdoptedObject":"Ignore","checkedObject":"Auto"}
        }})));
        for values in [
            json!({"ActionOnExtendedConfigurationObjectsMissing":{"ExtendDataObject":"Error"}}),
            json!({"ActionOnExtendedConfigurationObjectsMissing":{"AdoptedObject":"Deny"}}),
            json!({"ActionOnExtendedConfigurationObjectsMissing":{}}),
            json!({"ActionOnConfigurationObjectMissing":"DeleteData"}),
            json!({"DefaultLanguage":"ext:Language.English"}),
        ] {
            assert!(!oracle.is_valid(&json!({"values":values})), "{values}");
        }
        let configuration = PropertiesSite::root_of(
            SourceSetKind::Configuration,
            Some(PlatformLine::new(8, 5, 4)),
        )
        .unwrap();
        assert!(configuration
            .descriptor_fields()
            .all(|field| field.names()[0] != "ActionOnConfigurationObjectMissing"));
    }

    /// rule: INV.SOURCE.PROFILE-CAPABILITIES
    #[test]
    fn compatibility_modes_of_a_line_exist_from_that_line() {
        for (extension, property) in [
            (false, "CompatibilityMode"),
            (true, "ConfigurationExtensionCompatibilityMode"),
        ] {
            let kind = if extension {
                SourceSetKind::Extension
            } else {
                SourceSetKind::Configuration
            };
            let field = PropertiesSite::root_of(kind, None)
                .unwrap()
                .descriptor_fields()
                .find(|field| field.names()[0] == property)
                .unwrap();
            for (line, offered) in [
                (PlatformLine::new(8, 3, 27), &[][..]),
                (PlatformLine::new(8, 5, 1), &["Version8_5_1"][..]),
                (
                    PlatformLine::new(8, 5, 4),
                    &["Version8_5_1", "Version8_5_4"][..],
                ),
            ] {
                let values = field.allowed_values_in(Some(line));
                for mode in ["Version8_5_1", "Version8_5_4"] {
                    assert_eq!(
                        values.contains(&mode),
                        offered.contains(&mode),
                        "{property} {line} {mode}"
                    );
                }
                assert!(values.contains(&"Version8_3_27"));
                assert!(!values.contains(&"DontUse"));
            }
            let site = PropertiesSite::root_of(kind, Some(PlatformLine::new(8, 5, 1))).unwrap();
            let values = json!({ property: "Version8_5_4" });
            assert_eq!(
                site.later_line_refusal("main", values.as_object().unwrap()),
                Some((
                    property.to_string(),
                    format!("Value `Version8_5_4` of `{property}` exists from platform 8.5.4 (format 2.22); source set `main` is in format 2.21 (platform 8.5.1).")
                ))
            );
        }
    }

    #[test]
    fn edit_type_profile_uses_the_actual_source_kind() {
        for source_kind in [
            SourceSetKind::Configuration,
            SourceSetKind::Extension,
            SourceSetKind::ExternalReport,
        ] {
            let site = PropertiesSite::from_address(
                &QualifiedAddress::parse("main:Catalog.Probe").unwrap(),
                source_kind,
            )
            .unwrap();
            let contract = PropertiesOperation::Set.contract(site);
            let fields = &contract.schema["properties"]["values"]["properties"];
            assert_eq!(
                fields.get("EditType").is_some(),
                source_kind == SourceSetKind::Configuration
            );
            let oracle = jsonschema::validator_for(&contract.schema).unwrap();
            assert!(oracle.is_valid(&json!({"values":{"Comment":"independent"}})));
            assert_eq!(
                oracle.is_valid(&json!({"values":{"EditType":"InList"}})),
                source_kind == SourceSetKind::Configuration
            );
        }
    }

    #[test]
    fn catalog_owner_exposes_only_the_filling_flag() {
        use super::*;
        let at = QualifiedAddress::parse("main:Catalog.Items.StandardAttribute.Owner").unwrap();
        let site = PropertiesSite::from_address(&at, SourceSetKind::Configuration)
            .expect("Owner is writable");
        let contract = PropertiesOperation::Set.contract(site);
        let oracle = jsonschema::validator_for(&contract.schema).unwrap();
        for enabled in [false, true] {
            assert!(oracle.is_valid(&json!({"values":{"FillFromFillingValue":enabled}})));
        }
        for values in [
            json!({}),
            json!({"FillFromFillingValue":"true"}),
            json!({"FillFromFillingValue":true,"FillChecking":"ShowError"}),
        ] {
            assert!(!oracle.is_valid(&json!({"values":values})));
        }
        assert!(PropertiesSite::from_address(&at, SourceSetKind::Extension).is_none());
        for other in [
            "main:Catalog.Items.StandardAttribute.Code",
            "main:Catalog.Items.StandardAttribute",
            "main:Document.Order.StandardAttribute.Owner",
            "main:Catalog.Items.Attribute.Owner",
            "main:Catalog.Items.TabularSection.Lines.StandardAttribute.Owner",
        ] {
            assert!(
                PropertiesSite::from_address(
                    &QualifiedAddress::parse(other).unwrap(),
                    SourceSetKind::Configuration
                )
                .is_none(),
                "{other}"
            );
        }
    }

    #[test]
    fn ws_reference_location_url_has_a_closed_existing_descriptor_contract() {
        let address = QualifiedAddress::parse("main:WSReference.Probe").unwrap();
        let site = PropertiesSite::from_address(&address, SourceSetKind::Configuration)
            .expect("an existing WSReference owns its LocationURL property profile");
        let contract = PropertiesOperation::Set.contract(site);
        let oracle = jsonschema::validator_for(&contract.schema).unwrap();
        assert!(oracle
            .is_valid(&json!({"values":{"LocationURL":"https://example.invalid/?a=1&b=тест"}})));
        for values in [
            json!({"LocationURL":false}),
            json!({"LocationURL":null}),
            json!({"Name":"Other"}),
            json!({"LocationURL":"one","locationURL":"two"}),
        ] {
            assert!(!oracle.is_valid(&json!({"values":values})), "{values}");
        }
        for values in [
            json!({"Comment":"only"}),
            json!({"LocationURL":"", "comment":"mixed"}),
        ] {
            assert!(oracle.is_valid(&json!({"values":values})));
            assert!(crate::property_input::decode_properties(
                PropertiesOperation::Set,
                site,
                &json!({"values":values}),
                "args"
            )
            .is_ok());
        }
        for values in [
            json!({}),
            json!({"Unknown":"x"}),
            json!({"Comment":null}),
            json!({"Comment":"x","comment":"x"}),
        ] {
            assert!(crate::property_input::decode_properties(
                PropertiesOperation::Set,
                site,
                &json!({"values":values}),
                "args"
            )
            .is_err());
        }
        use unica_source_contract::context::{OperationSite, SourceSetTraits};
        use unica_source_contract::{SourceProfile, SourceSetKind};
        let profile = SourceProfile::platform_xml_8_3_27_format_2_20();
        let source =
            SourceSetTraits::from_profiles(SourceSetKind::Extension, Some(profile), profile);
        let operation_site = OperationSite::from_route(
            &address,
            source,
            unica_source_contract::route::RouteClass::Metadata,
        );
        let extension = PropertiesSite::from_site(&operation_site).unwrap();
        assert_eq!(
            extension,
            PropertiesSite::CommentOnly(NodeKind::WsReference)
        );
        let schema = PropertiesOperation::Set.contract(extension).schema;
        assert_eq!(
            schema["properties"]["values"]["properties"]
                .as_object()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn style_item_contract_uses_only_typed_color_evidence() {
        use crate::style_color::{StyleItemColor, StyleItemPropertiesObservation};
        use unica_operations::FamilyOperation;
        use unica_source_contract::context::{OperationSite, SourceSetTraits};
        use unica_source_contract::route::RouteClass;
        use unica_source_contract::{SourceProfile, SourceSetKind};
        let at = QualifiedAddress::parse("main:StyleItem.Accent").unwrap();
        let profile = SourceProfile::platform_xml_8_3_27_format_2_20();
        let source =
            SourceSetTraits::from_profiles(SourceSetKind::Configuration, Some(profile), profile);
        let site = OperationSite::from_route(&at, source, RouteClass::Metadata);
        let descriptor = PropertiesOperation::Set.descriptor();
        let plain = descriptor.argument_contract_at(&site).unwrap();
        assert!(plain.schema["properties"]["values"]["properties"]
            .get("Value")
            .is_some());
        assert!(descriptor
            .argument_contract_at_with_observations(&site, &|_, _| None)
            .is_none());
        assert!(!descriptor.admits_node(&site, &|_, _| None));
        assert!(descriptor
            .argument_contract_at_with_observations(&site, &|_, _| Some(Box::new(String::new())))
            .is_none());
        let color = StyleItemColor::parse_argument("#123456").unwrap();
        for observed in [
            StyleItemPropertiesObservation {
                comment: true,
                color: None,
            },
            StyleItemPropertiesObservation {
                comment: false,
                color: Some(color),
            },
            StyleItemPropertiesObservation {
                comment: true,
                color: Some(color),
            },
        ] {
            let lookup = |_: &QualifiedAddress, requested: unica_operations::ObservationType| {
                assert!(requested.is::<StyleItemPropertiesObservation>());
                Some(Box::new(observed) as Box<dyn std::any::Any>)
            };
            assert!(descriptor.admits_node(&site, &lookup));
            let contract = descriptor
                .argument_contract_at_with_observations(&site, &lookup)
                .unwrap();
            let fields = &contract.schema["properties"]["values"]["properties"];
            assert_eq!(fields.get("Comment").is_some(), observed.comment);
            assert_eq!(fields.get("comment").is_some(), observed.comment);
            assert_eq!(fields.get("Value").is_some(), observed.color.is_some());
            assert!(contract.normalize(&contract.example_args, "args").is_ok());
            for values in [
                json!({"Comment":""}),
                json!({"comment":"text"}),
                json!({"Value":"#123456"}),
                json!({"Value":"#123456", "Comment":""}),
            ] {
                let args = json!({"values":values});
                let expected = (!values.as_object().unwrap().keys().any(|key| key == "Value")
                    || observed.color.is_some())
                    && (!values.as_object().unwrap().keys().any(|key| key != "Value")
                        || observed.comment);
                assert_eq!(contract.normalize(&args, "args").is_ok(), expected);
                assert!(crate::property_input::decode_properties(
                    PropertiesOperation::Set,
                    PropertiesSite::StyleItem,
                    &args,
                    "args"
                )
                .is_ok());
            }
        }
        let empty = StyleItemPropertiesObservation {
            comment: false,
            color: None,
        };
        assert!(!descriptor.admits_node(&site, &|_, _| Some(Box::new(empty))));
        assert!(descriptor
            .argument_contract_at_with_observations(&site, &|_, _| Some(Box::new(empty)))
            .is_none());
        let at = QualifiedAddress::parse("main:Role.Reader").unwrap();
        let site = OperationSite::from_route(&at, source, RouteClass::Metadata);
        assert_eq!(
            PropertiesOperation::Set.contract_at(&site).unwrap().schema,
            descriptor
                .argument_contract_at_with_observations(&site, &|_, _| Some(Box::new(empty)))
                .unwrap()
                .schema
        );
    }

    /// rule: INV.SOURCE.PROFILE-CAPABILITIES
    #[test]
    fn can_offers_the_form_descriptor_properties_of_the_set_line() {
        use unica_source_contract::context::{OperationSite, SourceSetTraits};
        use unica_source_contract::route::RouteClass;
        use unica_source_contract::SourceProfile;
        let contract = |at: &str, kind: SourceSetKind, line: PlatformLine| {
            let at = QualifiedAddress::parse(at).unwrap();
            let profile = SourceProfile::platform_xml_of_line(line).unwrap();
            let source = SourceSetTraits::from_profiles(kind, Some(profile), profile);
            let site = OperationSite::from_route(&at, source, RouteClass::Metadata);
            PropertiesOperation::Set
                .descriptor()
                .argument_contract_at(&site)
                .unwrap()
        };
        let mode = [
            "UseInInterfaceCompatibilityMode",
            "useInInterfaceCompatibilityMode",
        ];
        for at in [
            "main:CommonForm.MainA.Metadata",
            "main:Catalog.Валюты.Form.ФормаСписка.Metadata",
        ] {
            let old = contract(
                at,
                SourceSetKind::Configuration,
                PlatformLine::new(8, 3, 27),
            );
            let values = &old.schema["properties"]["values"];
            for name in mode.iter().chain(FORM_TYPE_NAMES.iter()) {
                assert!(values["properties"].get(*name).is_none(), "{at}: {name}");
            }
            assert_eq!(
                values["properties"]["UsePurposes"],
                json!({"type":"array", "uniqueItems":true, "items":{"type":"string",
                    "enum":["PlatformApplication", "MobilePlatformApplication"]}})
            );
            assert_eq!(
                values["properties"]["IncludeHelpInContents"],
                json!({"type":"boolean"})
            );
            assert_eq!(
                values["x-unica-later-lines"],
                json!({"line":"8.3.27", "format":"2.20", "items":[
                    {"property":"UseInInterfaceCompatibilityMode", "since":"8.5.1", "format":"2.21"}
                ]})
            );
            let oracle = jsonschema::validator_for(&old.schema).unwrap();
            assert!(oracle.is_valid(&json!({"values":{"UsePurposes":[]}})));
            assert!(!oracle.is_valid(&json!({"values":{"UsePurposes":
                ["PlatformApplication", "PlatformApplication"]}})));
            assert!(!oracle.is_valid(&json!({"values":{"UseInInterfaceCompatibilityMode":"Any"}})));

            for line in [PlatformLine::new(8, 5, 1), PlatformLine::new(8, 5, 4)] {
                let new = contract(at, SourceSetKind::Configuration, line);
                let values = &new.schema["properties"]["values"];
                for name in mode {
                    assert_eq!(
                        values["properties"][name],
                        json!({"type":"string", "enum":["Any", "Taxi", "Version85"]}),
                        "{at} {line}: {name}"
                    );
                }
                assert!(values.get("x-unica-later-lines").is_none(), "{at} {line}");
            }

            // An extension writes only Comment of its forms, in every line.
            let extension = contract(at, SourceSetKind::Extension, PlatformLine::new(8, 5, 1));
            let names = extension.schema["properties"]["values"]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>();
            assert_eq!(names, ["Comment", "comment"], "{at}");
        }
    }

    #[test]
    fn a_form_of_an_external_processor_or_report_offers_no_property_edit() {
        for (kind, at) in [
            (
                SourceSetKind::ExternalProcessor,
                "epf:ExternalDataProcessor.Probe.Form.Main.Metadata",
            ),
            (
                SourceSetKind::ExternalReport,
                "erf:ExternalReport.Probe.Form.Main.Metadata",
            ),
        ] {
            let at = QualifiedAddress::parse(at).unwrap();
            assert!(at.form_metadata_owner().is_some(), "{at}");
            assert_eq!(PropertiesSite::from_address(&at, kind), None, "{at}");
        }
    }

    /// rule: INV.SOURCE.PROFILE-CAPABILITIES
    #[test]
    fn a_form_descriptor_refuses_its_type_a_later_line_mode_and_extension_properties() {
        let values = |value: Value| value.as_object().unwrap().clone();
        let site = |extension: bool, line: Option<PlatformLine>| PropertiesSite::FormDescriptor {
            common: false,
            extension,
            line,
        };
        let old = Some(PlatformLine::new(8, 3, 27));
        let new = Some(PlatformLine::new(8, 5, 1));
        for name in FORM_TYPE_NAMES {
            for extension in [false, true] {
                assert_eq!(
                    site(extension, new).unwritten_refusal(&values(json!({name:"Ordinary"}))),
                    Some((
                        name.to_string(),
                        "property `FormType` is read only here: a form's type changes together with its content".to_string()
                    ))
                );
            }
        }
        assert_eq!(
            site(true, new).unwritten_refusal(&values(json!({"usePurposes":[]}))),
            Some((
                "usePurposes".to_string(),
                "property `usePurposes` is not written for a form of an extension; only `Comment` is".to_string()
            ))
        );
        for name in ["comment", "Foo"] {
            assert_eq!(
                site(true, new).unwritten_refusal(&values(json!({name:""}))),
                None,
                "{name}"
            );
        }
        assert_eq!(
            site(false, new).unwritten_refusal(&values(json!({"UsePurposes":[]}))),
            None
        );
        for name in [
            "UseInInterfaceCompatibilityMode",
            "useInInterfaceCompatibilityMode",
        ] {
            assert_eq!(
                site(false, old).later_line_refusal("main", &values(json!({name:"Any"}))),
                Some((
                    name.to_string(),
                    "Property `UseInInterfaceCompatibilityMode` exists from platform 8.5.1 (format 2.21); source set `main` is in format 2.20 (platform 8.3.27).".to_string()
                ))
            );
            assert_eq!(
                site(false, new).later_line_refusal("main", &values(json!({name:"Any"}))),
                None
            );
        }
    }

    #[test]
    fn sequence_boundary_mode_is_exact_and_configuration_only() {
        let at = QualifiedAddress::parse("main:Sequence.Probe").unwrap();
        let profile = PropertiesSite::from_address(&at, SourceSetKind::Configuration).unwrap();
        let op = PropertiesOperation::Set;
        let contract = op.contract(profile);
        let schema = &contract.schema["properties"]["values"]["properties"];
        assert_eq!(
            schema,
            &json!({
                "MoveBoundaryOnPosting": {"type":"string","enum":["DontMove","Move"]},
                "Comment": {"type":"string"}, "comment": {"type":"string"},
            })
        );
        let parse = |values| {
            crate::property_input::decode_properties(op, profile, &json!({"values":values}), "args")
        };
        assert_eq!(
            parse(json!({"MoveBoundaryOnPosting":"Move","comment":"updated"})).unwrap(),
            crate::property_input::PropertiesIntent::SequenceBoundary {
                mode: SequenceBoundaryMode::Move,
                comment: Some("updated".to_string()),
            }
        );
        assert_eq!(
            parse(json!({"Comment":"independent"})).unwrap(),
            crate::property_input::PropertiesIntent::CommentOnly {
                kind: NodeKind::Sequence,
                comment: "independent".to_string(),
            }
        );
        for contents in [json!("move"), json!(false), json!(null), json!("")] {
            let error = parse(json!({"MoveBoundaryOnPosting":contents})).unwrap_err();
            assert_eq!(error.path, "args.values.MoveBoundaryOnPosting");
        }
        let extension = PropertiesSite::from_address(&at, SourceSetKind::Extension).unwrap();
        let contract = op.contract(extension);
        assert!(contract.schema["properties"]["values"]["properties"]
            .get(SequenceBoundaryMode::PROPERTY)
            .is_none());
    }

    #[test]
    fn common_picture_flags_and_comment_have_independent_argument_shapes() {
        use crate::property_input::{
            decode_properties, CommonPicturePropertyChanges, PropertiesIntent,
            AVAILABILITY_FOR_APPEARANCE, AVAILABILITY_FOR_CHOICE,
        };

        let at = QualifiedAddress::parse("main:CommonPicture.Probe").unwrap();
        let site = PropertiesSite::from_address(&at, SourceSetKind::Configuration).unwrap();
        let operation = PropertiesOperation::Set;
        let contract = operation.contract(site);
        assert_eq!(
            contract.schema["properties"]["values"]["properties"],
            json!({
                AVAILABILITY_FOR_CHOICE: {"type":"boolean"},
                AVAILABILITY_FOR_APPEARANCE: {"type":"boolean"},
                "Comment": {"type":"string"}, "comment": {"type":"string"},
            }),
        );
        let decode =
            |values| decode_properties(operation, site, &json!({"values": values}), "args");
        assert_eq!(
            decode(json!({AVAILABILITY_FOR_APPEARANCE: false})).unwrap(),
            PropertiesIntent::CommonPicture(CommonPicturePropertyChanges {
                choice: None,
                appearance: Some(false),
                comment: None,
            })
        );
        assert_eq!(
            decode(json!({"comment": ""})).unwrap(),
            PropertiesIntent::CommentOnly {
                kind: NodeKind::CommonPicture,
                comment: String::new()
            }
        );
        let error = decode(json!({AVAILABILITY_FOR_CHOICE: "false"})).unwrap_err();
        assert_eq!(error.path, "args.values.AvailabilityForChoice");
    }

    #[test]
    fn additional_root_comments_have_a_closed_string_only_profile() {
        for kind in [
            "CommonAttribute",
            "FunctionalOptionsParameter",
            "SessionParameter",
            "FilterCriterion",
            "SettingsStorage",
            "CommonCommand",
            "CommonForm",
            "CommonTemplate",
            "CommonPicture",
            "Language",
            "IntegrationService",
            "XDTOPackage",
            "Sequence",
            "Style",
        ] {
            let at = if kind == "CommonForm" {
                format!("main:{kind}.Probe.Metadata")
            } else {
                format!("main:{kind}.Probe")
            };
            // These kinds keep the Comment-only profile in an extension.
            let source = if matches!(
                kind,
                "CommonForm" | "CommonCommand" | "Sequence" | "CommonPicture"
            ) {
                SourceSetKind::Extension
            } else {
                SourceSetKind::Configuration
            };
            let site = PropertiesSite::from_address(&QualifiedAddress::parse(&at).unwrap(), source)
                .unwrap_or_else(|| panic!("missing comment profile for {at}"));
            // A configuration's own language also changes LanguageCode; an
            // extension's adopted language keeps the Comment-only profile.
            let site = if site == PropertiesSite::Language {
                PropertiesSite::CommentOnly(NodeKind::Language)
            } else {
                site
            };
            let schema = PropertiesOperation::Set.contract(site).schema;
            let properties = schema["properties"]["values"]["properties"]
                .as_object()
                .unwrap();
            assert_eq!(properties.len(), 2, "{at}: {properties:?}");
            for alias in ["Comment", "comment"] {
                assert_eq!(properties[alias], json!({"type":"string"}));
                assert!(
                    crate::property_input::decode_properties(
                        PropertiesOperation::Set,
                        site,
                        &json!({"values":{alias:"Текст & < >\n"}}),
                        "args"
                    )
                    .is_ok(),
                    "{at}"
                );
            }
            for values in [
                json!({"Name":"Renamed"}),
                json!({"Synonym":"Label"}),
                json!({"Comment":null}),
                json!({"Comment":1}),
                json!({"Comment":"A","comment":"A"}),
                json!({"Unknown":"x"}),
                json!({}),
            ] {
                assert!(
                    crate::property_input::decode_properties(
                        PropertiesOperation::Set,
                        site,
                        &json!({"values":values}),
                        "args"
                    )
                    .is_err(),
                    "{at}: {values}"
                );
            }
        }
        for at in [
            "main:Interface.Probe",
            "main:CommonForm.Probe",
            "main:CommonForm.Probe.Metadata.Body",
            "main:CommonAttribute",
            "main:CommonAttribute.Probe.Attribute.Child",
        ] {
            assert!(
                QualifiedAddress::parse(at)
                    .ok()
                    .and_then(|at| PropertiesSite::from_address(&at, SourceSetKind::Configuration))
                    .is_none(),
                "{at}"
            );
        }
    }

    #[test]
    fn functional_option_storage_properties_have_an_addressed_contract() {
        let at = QualifiedAddress::parse("main:FunctionalOption.UseGoods").unwrap();
        let site = PropertiesSite::from_address(&at, SourceSetKind::Configuration)
            .expect("FunctionalOption property profile");
        let contract = PropertiesOperation::Set.contract(site);
        let oracle = jsonschema::validator_for(&contract.schema).unwrap();
        assert!(oracle.is_valid(
            &json!({"values":{"Location":"Constant.UseGoods","PrivilegedGetMode":true}})
        ));
        assert_eq!(
            contract.schema["properties"]["values"]["properties"]
                .as_object()
                .unwrap()
                .len(),
            6
        );
        for values in [
            json!({"Comment":"Текст"}),
            json!({"comment":"Текст", "Location":"Constant.UseGoods", "privilegedGetMode":false}),
        ] {
            assert!(oracle.is_valid(&json!({"values":values})), "{values}");
            assert!(crate::property_input::decode_properties(
                PropertiesOperation::Set,
                site,
                &json!({"values":values}),
                "args"
            )
            .is_ok());
        }
        for values in [
            json!({"Comment":false}),
            json!({"Unknown":"x"}),
            json!({"Synonym":"x"}),
            json!({"Name":"x"}),
            json!({"Comment":"A", "comment":"B", "Location":"Constant.UseGoods"}),
        ] {
            assert!(crate::property_input::decode_properties(
                PropertiesOperation::Set,
                site,
                &json!({"values":values}),
                "args"
            )
            .is_err());
        }
        assert!(!oracle.is_valid(&json!({"values":{"PrivilegedGetMode":"true"}})));
        assert!(!oracle.is_valid(&json!({"values":{"Content":[]}})));
    }

    #[test]
    fn registration_and_context_cover_only_current_descriptor_owners() {
        let operation = PropertiesOperation::Set;
        assert_eq!(PropertiesOperation::ALL, &[operation]);
        assert_eq!(operation.name(), "props.set");
        assert_eq!(
            operation.applicability(),
            OperationApplicability::MetadataOrRoleOrSubsystem
        );
        assert_eq!(operation.skeleton(), OperationSkeleton::Values);
        for kind in MetadataKind::ALL {
            let at = QualifiedAddress::parse(&format!("main:{}.Example", kind.as_str())).unwrap();
            assert_eq!(
                PropertiesSite::from_address(&at, SourceSetKind::Configuration),
                Some(PropertiesSite::Metadata {
                    kind: *kind,
                    source_kind: SourceSetKind::Configuration
                })
            );
        }
        assert_eq!(
            PropertiesSite::root_of(unica_source_contract::SourceSetKind::ExternalReport, None),
            None
        );
        for property in [
            DescriptorProperty::CompatibilityMode,
            DescriptorProperty::ConfigurationExtensionCompatibilityMode,
        ] {
            assert!(!property.allowed_values().contains(&"DontUse"));
            assert!(property.allowed_values().contains(&"Version8_3_27"));
        }
        for (at, expected) in [
            ("main:Role.Reader", Some(PropertiesSite::Role)),
            ("main:Subsystem.Sales", Some(PropertiesSite::Subsystem)),
            ("main:Configuration", None),
            ("main:Catalog", None),
            (
                "main:CommonForm.Card.Metadata",
                Some(PropertiesSite::FormDescriptor {
                    common: true,
                    extension: false,
                    line: None,
                }),
            ),
            (
                "main:Catalog.Items.Form.List.Metadata",
                Some(PropertiesSite::FormDescriptor {
                    common: false,
                    extension: false,
                    line: None,
                }),
            ),
            ("main:Catalog.Items.Attribute.Code", None),
            (
                "main:Subsystem.Sales.Subsystem.Child",
                Some(PropertiesSite::Subsystem),
            ),
            ("main:Subsystem.Sales.Interface", None),
        ] {
            assert_eq!(
                PropertiesSite::from_address(
                    &QualifiedAddress::parse(at).unwrap(),
                    SourceSetKind::Configuration
                ),
                expected,
                "{at}"
            );
        }
    }

    #[test]
    fn contextual_schema_preserves_metadata_types_and_owner_specific_enums() {
        for (kind, values, expected) in [
            (
                MetadataKind::Task,
                json!({"DefaultPresentation":"AsNumber"}),
                false,
            ),
            (
                MetadataKind::Task,
                json!({"DefaultPresentation":"AsCode"}),
                false,
            ),
            (
                MetadataKind::Catalog,
                json!({"DefaultPresentation":"AsCode"}),
                true,
            ),
            (
                MetadataKind::Catalog,
                json!({"DefaultPresentation":"AsNumber"}),
                false,
            ),
            (
                MetadataKind::InformationRegister,
                json!({"Periodicity":"Second"}),
                true,
            ),
            (
                MetadataKind::CalculationRegister,
                json!({"Periodicity":"Second"}),
                false,
            ),
            (
                MetadataKind::CalculationRegister,
                json!({"Periodicity":"Day"}),
                true,
            ),
            (
                MetadataKind::Constant,
                json!({"Type":{"variants":[{"kind":"boolean"}]}}),
                true,
            ),
            (
                MetadataKind::DefinedType,
                json!({"Type":{"variants":[{"kind":"boolean"}]}}),
                false,
            ),
            (
                MetadataKind::CommonModule,
                json!({"ClientOrdinaryApplication":false}),
                true,
            ),
            (
                MetadataKind::Document,
                json!({"ClientOrdinaryApplication":false}),
                false,
            ),
        ] {
            let contract = PropertiesOperation::Set.contract(PropertiesSite::Metadata {
                kind,
                source_kind: SourceSetKind::Configuration,
            });
            let oracle = jsonschema::validator_for(&contract.schema).unwrap();
            assert_eq!(
                oracle.is_valid(&json!({"values":values})),
                expected,
                "{kind:?}: {values}"
            );
        }
    }

    #[test]
    fn normalization_keeps_independent_alias_groups_and_rejects_collisions() {
        for site in [PropertiesSite::Role, PropertiesSite::Subsystem] {
            let contract = PropertiesOperation::Set.contract(site);
            let args = json!({"values":{"synonym":"ru = 'S'","Comment":"C"}});
            assert_eq!(contract.normalize(&args, "args").unwrap(), args);
            for values in [
                json!({"Synonym":"ru = 'S'","synonym":"ru = 'S'"}),
                json!({"Comment":"C","comment":"different"}),
                json!({}),
            ] {
                assert!(contract
                    .normalize(&json!({"values":values}), "args")
                    .is_err());
            }
        }
    }
}
