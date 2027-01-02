//! Existing configuration semantic values and closed capabilities.
mod panel_layout;
use crate::support_state::ConfigurationSupportData;
pub use panel_layout::{CfPanelArea, CfPanelDefinition, CfPanelItem, CfPanelLayoutData};
use unica_source_contract::format_identity::{configuration_root_additions_after, PlatformLine};

/// Typed answer of `unica.cf.info` (ADR-0023). Every declared property is
/// present: an absent value is `null`, never a missing key, so "not set" and
/// "not reported" stay different facts.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CfInfoData {
    pub format: String,
    pub name: String,
    pub synonym: Option<String>,
    /// From 8.5.1; `null` in a set of an earlier line.
    pub caption: Option<String>,
    pub short_caption: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub property_limits: Vec<String>,
    pub version: Option<String>,
    pub vendor: Option<String>,
    pub extension_purpose: Option<String>,
    pub support: ConfigurationSupportData,
    pub properties: CfInfoProperties,
    pub child_objects: Vec<CfChildObjectCount>,
    pub total_objects: usize,
    pub home_page: Option<CfHomePageData>,
    pub interface: Option<CfInterfaceData>,
    /// Раскладка панелей `Ext/ClientApplicationInterface.xml`: области с
    /// панелями, группа — массив имён. Без документа ключа нет.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panels: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel_layout: Option<CfPanelLayoutData>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CfInfoProperties {
    #[serde(flatten)]
    pub purpose: CfPurposeProperties,
    pub compatibility_mode: Option<String>,
    pub default_run_mode: Option<String>,
    pub script_variant: Option<String>,
    pub default_language: Option<String>,
    pub data_lock_control_mode: Option<String>,
    pub modality_use_mode: Option<String>,
    pub interface_compatibility_mode: Option<String>,
    pub extension_compatibility_mode: Option<String>,
    pub object_autonumeration_mode: Option<String>,
    pub synchronous_call_use_mode: Option<String>,
    pub database_tablespaces_use_mode: Option<String>,
    pub main_window_mode: Option<String>,
    /// The 8.5 interface properties, from 8.5.1; `null` in a set of an
    /// earlier line (INV.SOURCE.PROFILE-CAPABILITIES).
    pub main_window_interface_variant: Option<String>,
    pub client_application_theme: Option<String>,
    pub windows_open_variant: Option<String>,
    pub version85_interface_migration_mode: Option<String>,
    /// The extension root actions, from 8.5.4; `null` in a set of an
    /// earlier line and in a configuration. The composite one is an object
    /// of its parts.
    pub action_on_configuration_object_missing: Option<String>,
    pub default_extension_property_check_action: Option<String>,
    pub type_reduction_by_configuration_extension_mode: Option<String>,
    pub action_on_extended_configuration_objects_missing: Option<serde_json::Value>,
    pub comment: Option<String>,
    pub name_prefix: Option<String>,
    pub update_catalog_address: Option<String>,
    #[serde(flatten)]
    pub localized_properties: serde_json::Map<String, serde_json::Value>,
    /// The form slots of the root its line has, by camel-case name: the
    /// common form each names, `null` when empty (`ROOT_FORM_SLOTS`).
    pub forms: serde_json::Map<String, serde_json::Value>,
}

/// Ordered root lists preserve absence separately from an explicitly empty section.
#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CfPurposeProperties {
    pub use_purposes: Option<Vec<String>>,
    pub default_roles: Option<Vec<String>>,
    pub additional_full_text_search_dictionaries: Option<Vec<String>>,
    pub standalone_configuration_restriction_roles: Option<Vec<String>>,
    #[serde(skip)]
    pub reference_list_limits: Vec<String>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub reference_targets: std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reference_limits: Vec<String>,
    pub used_mobile_application_functionalities: Option<Vec<CfMobileFunctionality>>,
    pub mobile_application_permission_messages: Option<Vec<MobilePermissionMessage>>,
    pub include_help_in_contents: Option<bool>,
    #[serde(rename = "mobileApplicationURLs")]
    pub mobile_application_urls: Option<Vec<String>>,
    pub allowed_incoming_share_request_types: Option<Vec<IncomingShareRequestType>>,
    #[serde(skip)]
    pub mobile_list_limits: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IncomingShareRequestType {
    pub mime: String,
    pub uti: String,
    pub ext: String,
    pub processing_variant: u8,
    pub is_custom: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigurationMobileList {
    Urls(Vec<String>),
    ShareTypes(Vec<IncomingShareRequestType>),
}

/// Each permission has one localized description. Read and wire values use NStr.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MobilePermissionMessage<T = String> {
    pub permission: String,
    pub description: T,
}

/// RequiredMobileApplicationPermissionMessages in the managed application XDTO.
pub const MOBILE_PERMISSION_CODES: &[&str] = &[
    "Biometrics",
    "Location",
    "BackgroundLocation",
    "BluetoothPrinters",
    "Contacts",
    "Calendars",
    "NumberDialing",
    "CallProcessing",
    "CallLog",
    "AutoSendSMS",
    "ReceiveSMS",
    "SMSLog",
    "Camera",
    "Microphone",
    "MusicLibrary",
    "PictureAndVideoLibraries",
    "AudioPlaybackAndVibration",
    "PermissionGroupPhone",
    "PermissionGroupCallLog",
    "PermissionGroupSMS",
    "PostNotifications",
];

#[derive(serde::Serialize)]
pub struct CfMobileFunctionality {
    pub functionality: String,
    pub r#use: bool,
}

/// Native Designer export order. TextToSpeech first occurs in the 2.18
/// fixtures (8.3.25). The exported managed-application XSD omits both speech
/// capabilities even where the platform accepts and exports their flags.
pub const MOBILE_FUNCTIONALITIES: &[&str] = &[
    "Biometrics",
    "Location",
    "BackgroundLocation",
    "BluetoothPrinters",
    "WiFiPrinters",
    "Contacts",
    "Calendars",
    "PushNotifications",
    "LocalNotifications",
    "InAppPurchases",
    "PersonalComputerFileExchange",
    "Ads",
    "NumberDialing",
    "CallProcessing",
    "CallLog",
    "AutoSendSMS",
    "ReceiveSMS",
    "SMSLog",
    "Camera",
    "Microphone",
    "MusicLibrary",
    "PictureAndVideoLibraries",
    "AudioPlaybackAndVibration",
    "BackgroundAudioPlaybackAndVibration",
    "InstallPackages",
    "OSBackup",
    "ApplicationUsageStatistics",
    "BarcodeScanning",
    "BackgroundAudioRecording",
    "AllFilesAccess",
    "Videoconferences",
    "NFC",
    "DocumentScanning",
    "SpeechToText",
    "Geofences",
    "IncomingShareRequests",
    "AllIncomingShareRequestsTypesProcessing",
    "TextToSpeech",
];

pub fn mobile_functionalities_in(line: Option<PlatformLine>) -> Vec<&'static str> {
    let later = configuration_root_additions_after(line);
    MOBILE_FUNCTIONALITIES
        .iter()
        .copied()
        .filter(|name| {
            !later.iter().any(|addition| {
                addition.property == "UsedMobileApplicationFunctionalities"
                    && addition.value == Some(*name)
            })
        })
        .collect()
}

pub fn mobile_functionality_default(name: &str) -> bool {
    matches!(name, "Biometrics" | "OSBackup")
}

/// Every form slot `form.set` writes: the contract key and its Platform XML
/// element.
pub const FORM_SLOTS: [(&str, &str); 40] = [
    ("defaultObjectForm", "DefaultObjectForm"),
    ("defaultFolderForm", "DefaultFolderForm"),
    ("defaultListForm", "DefaultListForm"),
    ("defaultChoiceForm", "DefaultChoiceForm"),
    ("defaultFolderChoiceForm", "DefaultFolderChoiceForm"),
    ("defaultRecordForm", "DefaultRecordForm"),
    ("defaultForm", "DefaultForm"),
    ("defaultSettingsForm", "DefaultSettingsForm"),
    ("defaultVariantForm", "DefaultVariantForm"),
    ("defaultSaveForm", "DefaultSaveForm"),
    ("defaultLoadForm", "DefaultLoadForm"),
    ("auxiliaryObjectForm", "AuxiliaryObjectForm"),
    ("auxiliaryFolderForm", "AuxiliaryFolderForm"),
    ("auxiliaryListForm", "AuxiliaryListForm"),
    ("auxiliaryChoiceForm", "AuxiliaryChoiceForm"),
    ("auxiliaryFolderChoiceForm", "AuxiliaryFolderChoiceForm"),
    ("auxiliaryRecordForm", "AuxiliaryRecordForm"),
    ("auxiliaryForm", "AuxiliaryForm"),
    ("auxiliarySettingsForm", "AuxiliarySettingsForm"),
    ("auxiliarySaveForm", "AuxiliarySaveForm"),
    ("auxiliaryLoadForm", "AuxiliaryLoadForm"),
    // From 8.5.1 (format 2.21): the slot of a report kind a later line adds.
    ("auxiliaryVariantForm", "AuxiliaryVariantForm"),
    // The configuration root: its default forms, and from 8.5.1 its
    // auxiliary ones, name forms of the set.
    ("defaultReportForm", "DefaultReportForm"),
    ("defaultReportVariantForm", "DefaultReportVariantForm"),
    ("defaultReportSettingsForm", "DefaultReportSettingsForm"),
    (
        "defaultDynamicListSettingsForm",
        "DefaultDynamicListSettingsForm",
    ),
    ("defaultSearchForm", "DefaultSearchForm"),
    (
        "defaultDataHistoryChangeHistoryForm",
        "DefaultDataHistoryChangeHistoryForm",
    ),
    (
        "defaultDataHistoryVersionDataForm",
        "DefaultDataHistoryVersionDataForm",
    ),
    (
        "defaultDataHistoryVersionDifferencesForm",
        "DefaultDataHistoryVersionDifferencesForm",
    ),
    (
        "defaultCollaborationSystemUsersChoiceForm",
        "DefaultCollaborationSystemUsersChoiceForm",
    ),
    ("defaultConstantsForm", "DefaultConstantsForm"),
    ("auxiliaryReportForm", "AuxiliaryReportForm"),
    ("auxiliaryReportVariantForm", "AuxiliaryReportVariantForm"),
    ("auxiliaryReportSettingsForm", "AuxiliaryReportSettingsForm"),
    (
        "auxiliaryDynamicListSettingsForm",
        "AuxiliaryDynamicListSettingsForm",
    ),
    (
        "auxiliaryDataHistoryChangeHistoryForm",
        "AuxiliaryDataHistoryChangeHistoryForm",
    ),
    (
        "auxiliaryDataHistoryVersionDataForm",
        "AuxiliaryDataHistoryVersionDataForm",
    ),
    (
        "auxiliaryDataHistoryVersionDifferencesForm",
        "AuxiliaryDataHistoryVersionDifferencesForm",
    ),
    (
        "auxiliaryCollaborationSystemUsersChoiceForm",
        "AuxiliaryCollaborationSystemUsersChoiceForm",
    ),
];

/// The form slots of a configuration root in the order the platform writes
/// them; the auxiliary ones exist from 8.5.1.
pub const ROOT_FORM_SLOTS: &[&str] = &[
    "DefaultReportForm",
    "DefaultReportVariantForm",
    "DefaultReportSettingsForm",
    "DefaultDynamicListSettingsForm",
    "DefaultSearchForm",
    "DefaultDataHistoryChangeHistoryForm",
    "DefaultDataHistoryVersionDataForm",
    "DefaultDataHistoryVersionDifferencesForm",
    "DefaultCollaborationSystemUsersChoiceForm",
    "AuxiliaryReportForm",
    "AuxiliaryReportVariantForm",
    "AuxiliaryReportSettingsForm",
    "AuxiliaryDynamicListSettingsForm",
    "AuxiliaryDataHistoryChangeHistoryForm",
    "AuxiliaryDataHistoryVersionDataForm",
    "AuxiliaryDataHistoryVersionDifferencesForm",
    "AuxiliaryCollaborationSystemUsersChoiceForm",
    "DefaultConstantsForm",
];

/// The form slots of a configuration root by camel-case name, from the
/// first text of each `slot` the root has.
pub fn root_form_slots<'a>(
    slot: impl Fn(&str) -> Option<&'a str>,
) -> serde_json::Map<String, serde_json::Value> {
    ROOT_FORM_SLOTS
        .iter()
        .filter_map(|name| {
            let value = slot(name)?;
            let key = format!("{}{}", name[..1].to_lowercase(), &name[1..]);
            Some((
                key,
                if value.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::Value::String(value.to_string())
                },
            ))
        })
        .collect()
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CfChildObjectCount {
    pub kind: String,
    pub count: usize,
}

/// Командный интерфейс конфигурации.
///
/// В корневом `Ext/CommandInterface.xml` лежит только порядок подсистем
/// верхнего уровня — команд там нет, они у подсистем. Поэтому интерфейс
/// конфигурации это свойство корня, рядом с `homePage`, а не отдельный узел:
/// листать и адресовать поштучно тут нечего.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CfInterfaceData {
    /// Ссылки на подсистемы в объявленном порядке, как их пишет платформа:
    /// `Subsystem.Планирование`. Набором исходников их дополняет проекция.
    pub subsystem_order: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum MainSectionCommandInterface {
    #[default]
    DontUse,
    Top,
    Bottom,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CfHomePageData {
    pub main_section_command_interface: MainSectionCommandInterface,
    pub template: String,
    pub left: Vec<CfHomePageItemData>,
    pub right: Vec<CfHomePageItemData>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CfHomePageItemData {
    pub form: String,
    pub height: i64,
    pub common: bool,
    pub roles: Vec<CfHomePageRoleData>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CfHomePageRoleData {
    pub role: String,
    pub visible: bool,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CfRegisteredObject {
    pub kind: String,
    pub name: String,
}

/// Typed answer of `unica.cf.edit` (ADR-0023). Every requested operation is
/// reported, including the ones that changed nothing: `[WARN] Already exists`
/// becomes `applied: false` with a reason instead of a line to grep for.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CfEditData {
    pub configuration: String,
    pub operations: Vec<CfEditOperationData>,
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    /// True when `Configuration.xml` itself was rewritten.
    pub config_updated: bool,
    /// The edit commits only through post-validation; this records that the
    /// validator actually ran over the written configuration.
    pub validated: bool,
    pub mutation: unica_execution_contract::mutation::MutationData,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CfEditOperationData {
    pub operation: String,
    /// What the operation acted on: an object reference, a role, or a path.
    pub target: Option<String>,
    pub applied: bool,
    /// Why nothing changed; `null` when the operation applied.
    pub reason: Option<String>,
}

/// Typed answer of `unica.cf.init` (ADR-0023): the scaffold that was written.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CfInitData {
    pub name: String,
    pub root: String,
    pub mutation: unica_execution_contract::mutation::MutationData,
}

impl CfEditOperationData {
    pub fn applied(operation: &str, target: impl Into<Option<String>>) -> Self {
        Self {
            operation: operation.to_string(),
            target: target.into(),
            applied: true,
            reason: None,
        }
    }

    pub fn skipped(operation: &str, target: impl Into<Option<String>>, reason: &str) -> Self {
        Self {
            operation: operation.to_string(),
            target: target.into(),
            applied: false,
            reason: Some(reason.to_string()),
        }
    }
}

pub fn cf_validate_guid(value: &str) -> bool {
    let parts = value.split('-').collect::<Vec<_>>();
    let lengths = [8, 4, 4, 4, 12];
    parts.len() == lengths.len()
        && parts
            .iter()
            .zip(lengths)
            .all(|(part, len)| part.len() == len && part.chars().all(|ch| ch.is_ascii_hexdigit()))
}

pub fn cf_validate_class_ids() -> &'static [&'static str] {
    &[
        "9cd510cd-abfc-11d4-9434-004095e12fc7",
        "9fcd25a0-4822-11d4-9414-008048da11f9",
        "e3687481-0a87-462c-a166-9f34594f9bba",
        "9de14907-ec23-4a07-96f0-85521cb6b53b",
        "51f2d5d8-ea4d-4064-8892-82951750031e",
        "e68182ea-4237-4383-967f-90c1e3370bc7",
        "fb282519-d103-4dd3-bc12-cb271d631dfc",
    ]
}

pub fn cf_validate_enum_properties() -> &'static [&'static str] {
    &[
        "ConfigurationExtensionCompatibilityMode",
        "DefaultRunMode",
        "ScriptVariant",
        "DataLockControlMode",
        "ObjectAutonumerationMode",
        "ModalityUseMode",
        "SynchronousPlatformExtensionAndAddInCallUseMode",
        "InterfaceCompatibilityMode",
        "DatabaseTablespacesUseMode",
        "MainClientApplicationWindowMode",
        "CompatibilityMode",
    ]
}

pub fn cf_validate_boolean_properties() -> &'static [&'static str] {
    &[
        "IncludeHelpInContents",
        "UseManagedFormInOrdinaryApplication",
        "UseOrdinaryFormInManagedApplication",
    ]
}

pub fn cf_validate_enum_allowed(property: &str) -> &'static [&'static str] {
    const COMPAT: &[&str] = &[
        "DontUse",
        "Version8_1",
        "Version8_2_13",
        "Version8_2_16",
        "Version8_3_1",
        "Version8_3_2",
        "Version8_3_3",
        "Version8_3_4",
        "Version8_3_5",
        "Version8_3_6",
        "Version8_3_7",
        "Version8_3_8",
        "Version8_3_9",
        "Version8_3_10",
        "Version8_3_11",
        "Version8_3_12",
        "Version8_3_13",
        "Version8_3_14",
        "Version8_3_15",
        "Version8_3_16",
        "Version8_3_17",
        "Version8_3_18",
        "Version8_3_19",
        "Version8_3_20",
        "Version8_3_21",
        "Version8_3_22",
        "Version8_3_23",
        "Version8_3_24",
        "Version8_3_25",
        "Version8_3_26",
        "Version8_3_27",
    ];
    match property {
        "ConfigurationExtensionCompatibilityMode" | "CompatibilityMode" => COMPAT,
        "DefaultRunMode" => &["ManagedApplication", "OrdinaryApplication", "Auto"],
        "ScriptVariant" => &["Russian", "English"],
        "DataLockControlMode" => &["Automatic", "Managed", "AutomaticAndManaged"],
        "ObjectAutonumerationMode" => &["NotAutoFree", "AutoFree"],
        "ModalityUseMode" | "SynchronousPlatformExtensionAndAddInCallUseMode" => {
            &["DontUse", "Use", "UseWithWarnings"]
        }
        "InterfaceCompatibilityMode" => &[
            "Version8_2",
            "Version8_2EnableTaxi",
            "Taxi",
            "TaxiEnableVersion8_2",
        ],
        "DatabaseTablespacesUseMode" => &["DontUse", "Use"],
        // The 8.3.27 XDTO type rejects `Fullscreen`; these are the values it reads.
        "MainClientApplicationWindowMode" => &[
            "Normal",
            "Workplace",
            "EmbeddedWorkplace",
            "FullscreenWorkplace",
            "Kiosk",
        ],
        _ => &[],
    }
}

pub fn cf_validate_form_properties() -> &'static [&'static str] {
    &[
        "DefaultReportForm",
        "DefaultReportVariantForm",
        "DefaultReportSettingsForm",
        "DefaultDynamicListSettingsForm",
        "DefaultSearchForm",
        "DefaultDataHistoryChangeHistoryForm",
        "DefaultDataHistoryVersionDataForm",
        "DefaultDataHistoryVersionDifferencesForm",
        "DefaultCollaborationSystemUsersChoiceForm",
        "DefaultConstantsForm",
    ]
}

pub fn cf_edit_validate_property_value(prop_name: &str, value: &str) -> Result<(), String> {
    let allowed: &[&str] = if cf_validate_boolean_properties().contains(&prop_name) {
        &["true", "false"]
    } else if cf_validate_enum_properties().contains(&prop_name) {
        cf_validate_enum_allowed(prop_name)
    } else {
        return Ok(());
    };
    if allowed.contains(&value) {
        Ok(())
    } else {
        Err(format!(
            "Property '{prop_name}' value '{value}' is not valid for 8.3.27; expected one of: {}",
            allowed.join(", ")
        ))
    }
}

pub fn cf_edit_ml_properties() -> &'static [&'static str] {
    &[
        "Synonym",
        "BriefInformation",
        "DetailedInformation",
        "Copyright",
        "VendorInformationAddress",
        "ConfigurationInformationAddress",
    ]
}

pub fn cf_edit_panel_alias(alias: &str) -> &str {
    match alias.to_lowercase().as_str() {
        "разделов" | "разделы" => "sections",
        "открытых" | "открытые" => "open",
        "избранного" | "избранное" => "favorites",
        "истории" | "история" => "history",
        "функций" | "функции" => "functions",
        _ => alias,
    }
}

pub fn cf_edit_panel_uuid(alias: &str) -> Option<&'static str> {
    match alias {
        "sections" => Some("b553047f-c9aa-4157-978d-448ecad24248"),
        "open" => Some("cbab57f2-a0f3-4f0a-89ea-4cb19570ab75"),
        "favorites" => Some("13322b22-3960-4d68-93a6-fe2dd7f28ca3"),
        "history" => Some("c933ac92-92cd-459d-81cc-e0c8a83ced99"),
        "functions" => Some("b2735bd3-d822-4430-ba59-c9e869693b24"),
        _ => None,
    }
}

pub fn cf_edit_uuid_like(value: &str) -> bool {
    let parts = value.split('-').collect::<Vec<_>>();
    [8usize, 4, 4, 4, 12].iter().zip(parts.iter()).count() == 5
        && parts.len() == 5
        && parts
            .iter()
            .zip([8usize, 4, 4, 4, 12])
            .all(|(part, len)| part.len() == len && part.chars().all(|ch| ch.is_ascii_hexdigit()))
}

/// The order of a compatibility mode `VersionA_B[_C]`. `DontUse` — the mode
/// of the running platform — and unknown values have none and are not
/// compared.
pub fn compatibility_mode_order(mode: &str) -> Option<[u32; 3]> {
    let mut parts = mode.strip_prefix("Version")?.split('_');
    let mut order = [0; 3];
    for slot in &mut order {
        match parts.next() {
            Some(part) => *slot = part.parse().ok()?,
            None => break,
        }
    }
    parts.next().is_none().then_some(order)
}

/// Whether an extension of `extension_mode` is above a configuration of
/// `base_mode`: the platform does not apply such an extension.
pub fn extension_mode_is_above_base(extension_mode: &str, base_mode: &str) -> bool {
    match (
        compatibility_mode_order(extension_mode),
        compatibility_mode_order(base_mode),
    ) {
        (Some(extension), Some(base)) => extension > base,
        _ => false,
    }
}

/// The warning of an edit after which the extension, named unless it is the
/// edited set, has a mode above its configuration's.
pub fn extension_mode_above_base_warning(
    extension_mode: &str,
    extension: Option<&str>,
    base_mode: &str,
    configuration: &str,
) -> String {
    let of_extension = extension
        .map(|name| format!(" of extension `{name}`"))
        .unwrap_or_default();
    format!(
        "Extension compatibility mode `{extension_mode}`{of_extension} is above compatibility mode `{base_mode}` of configuration `{configuration}`; the platform does not apply such an extension."
    )
}

#[cfg(test)]
mod compatibility_order_tests {
    use super::*;

    #[test]
    fn modes_compare_by_their_numbers_and_dont_use_is_not_compared() {
        assert_eq!(compatibility_mode_order("Version8_3_27"), Some([8, 3, 27]));
        assert_eq!(compatibility_mode_order("Version8_1"), Some([8, 1, 0]));
        assert_eq!(compatibility_mode_order("DontUse"), None);
        assert!(extension_mode_is_above_base(
            "Version8_5_1",
            "Version8_3_27"
        ));
        assert!(extension_mode_is_above_base(
            "Version8_3_27",
            "Version8_3_24"
        ));
        assert!(!extension_mode_is_above_base(
            "Version8_3_24",
            "Version8_3_27"
        ));
        assert!(!extension_mode_is_above_base(
            "Version8_3_27",
            "Version8_3_27"
        ));
        assert!(!extension_mode_is_above_base("Version8_5_1", "DontUse"));
        assert!(!extension_mode_is_above_base("DontUse", "Version8_3_24"));
        assert_eq!(
            extension_mode_above_base_warning("Version8_5_1", None, "Version8_3_27", "main"),
            "Extension compatibility mode `Version8_5_1` is above compatibility mode `Version8_3_27` of configuration `main`; the platform does not apply such an extension."
        );
        assert_eq!(
            extension_mode_above_base_warning("Version8_3_27", Some("ext"), "Version8_3_24", "main"),
            "Extension compatibility mode `Version8_3_27` of extension `ext` is above compatibility mode `Version8_3_24` of configuration `main`; the platform does not apply such an extension."
        );
    }
}
