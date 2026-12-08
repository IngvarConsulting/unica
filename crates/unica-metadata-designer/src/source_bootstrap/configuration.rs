//! Empty configuration, in the order of the platform's empty_configuration dump.
use super::{configuration_objects, descriptor, Files};
use crate::client_interface::{render_initial_panels, CLIENT_INTERFACE_RELATIVE};
use crate::dialect::root_version;
use unica_metadata::configuration::{mobile_functionalities_in, mobile_functionality_default};
use unica_source_contract::format_identity::export_format_line;
use uuid::Uuid;

pub(super) fn emit(name: &str, next_id: &mut impl FnMut() -> Uuid) -> Files {
    let id = next_id();
    let language_id = next_id();
    let contained = configuration_objects(next_id);
    let line = export_format_line(root_version::writable());
    let flags = mobile_functionalities_in(line).into_iter().map(|flag| {
        let enabled = mobile_functionality_default(flag);
        format!("\t\t\t\t<app:functionality>\n\t\t\t\t\t<app:functionality>{flag}</app:functionality>\n\t\t\t\t\t<app:use>{enabled}</app:use>\n\t\t\t\t</app:functionality>")
    }).collect::<Vec<_>>().join("\n");
    let compatibility = format!(
        "Version{}",
        root_version::writable_platform_line_const().replace('.', "_")
    );
    let body = format!(
        r#"	<Configuration uuid="{id}">
		<InternalInfo>
{contained}
		</InternalInfo>
		<Properties>
			<Name>{name}</Name>
			<Synonym>
				<v8:item>
					<v8:lang>ru</v8:lang>
					<v8:content>{name}</v8:content>
				</v8:item>
			</Synonym>
			<Comment/>
			<NamePrefix/>
			<ConfigurationExtensionCompatibilityMode>{compatibility}</ConfigurationExtensionCompatibilityMode>
			<DefaultRunMode>ManagedApplication</DefaultRunMode>
			<UsePurposes>
				<v8:Value xsi:type="app:ApplicationUsePurpose">PlatformApplication</v8:Value>
			</UsePurposes>
			<ScriptVariant>Russian</ScriptVariant>
			<DefaultRoles/>
			<Vendor/>
			<Version/>
			<UpdateCatalogAddress/>
			<IncludeHelpInContents>false</IncludeHelpInContents>
			<UseManagedFormInOrdinaryApplication>false</UseManagedFormInOrdinaryApplication>
			<UseOrdinaryFormInManagedApplication>false</UseOrdinaryFormInManagedApplication>
			<AdditionalFullTextSearchDictionaries/>
			<CommonSettingsStorage/>
			<ReportsUserSettingsStorage/>
			<ReportsVariantsStorage/>
			<FormDataSettingsStorage/>
			<DynamicListsUserSettingsStorage/>
			<URLExternalDataStorage/>
			<Content/>
			<DefaultReportForm/>
			<DefaultReportVariantForm/>
			<DefaultReportSettingsForm/>
			<DefaultReportAppearanceTemplate/>
			<DefaultDynamicListSettingsForm/>
			<DefaultSearchForm/>
			<DefaultDataHistoryChangeHistoryForm/>
			<DefaultDataHistoryVersionDataForm/>
			<DefaultDataHistoryVersionDifferencesForm/>
			<DefaultCollaborationSystemUsersChoiceForm/>
			<RequiredMobileApplicationPermissions/>
			<UsedMobileApplicationFunctionalities>
{flags}
			</UsedMobileApplicationFunctionalities>
			<StandaloneConfigurationRestrictionRoles/>
			<MobileApplicationURLs/>
			<AllowedIncomingShareRequestTypes/>
			<MainClientApplicationWindowMode>Normal</MainClientApplicationWindowMode>
			<DefaultInterface/>
			<DefaultStyle/>
			<DefaultLanguage>Language.Русский</DefaultLanguage>
			<BriefInformation/>
			<DetailedInformation/>
			<Copyright/>
			<VendorInformationAddress/>
			<ConfigurationInformationAddress/>
			<DataLockControlMode>Managed</DataLockControlMode>
			<ObjectAutonumerationMode>NotAutoFree</ObjectAutonumerationMode>
			<ModalityUseMode>DontUse</ModalityUseMode>
			<SynchronousPlatformExtensionAndAddInCallUseMode>DontUse</SynchronousPlatformExtensionAndAddInCallUseMode>
			<InterfaceCompatibilityMode>TaxiEnableVersion8_2</InterfaceCompatibilityMode>
			<DatabaseTablespacesUseMode>DontUse</DatabaseTablespacesUseMode>
			<CompatibilityMode>{compatibility}</CompatibilityMode>
			<DefaultConstantsForm/>
		</Properties>
		<ChildObjects>
			<Language>Русский</Language>
		</ChildObjects>
	</Configuration>"#
    );
    let language = format!(
        r#"	<Language uuid="{language_id}">
		<Properties>
			<Name>Русский</Name>
			<Synonym>
				<v8:item>
					<v8:lang>ru</v8:lang>
					<v8:content>Русский</v8:content>
				</v8:item>
			</Synonym>
			<Comment/>
			<LanguageCode>ru</LanguageCode>
		</Properties>
	</Language>"#
    );
    let interface = render_initial_panels(next_id(), next_id());
    let version = root_version::writable();
    vec![
        ("Configuration.xml".to_owned(), descriptor(&body, version)),
        (
            "Languages/Русский.xml".to_owned(),
            descriptor(&language, version),
        ),
        (CLIENT_INTERFACE_RELATIVE.to_owned(), interface.into_bytes()),
    ]
}
