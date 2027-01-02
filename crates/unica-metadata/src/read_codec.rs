//! Семейный порт чтения представления метаданных. Семейство владеет фактами,
//! кодек разбирает своё представление дескрипторов. Код чтения в композиции
//! обращается к разбору только через [`MetadataReadCodec`], поэтому конкретный
//! кодек не входит в его граф вызовов.
//!
//! Порт растёт по видам чтения. Каждый метод получает уже прочитанные байты
//! или текст: файлы и снимок источника остаются у композиции.
use crate::borrowing::MetaBorrowing;
use crate::configuration::{CfHomePageData, CfInfoData, CfInterfaceData};
use crate::request::MetaFailure;
use crate::style_color::StyleItemPropertiesObservation;
use crate::subsystem::{
    SubsystemCommandInterfaceData, SubsystemInfoData, SubsystemInfoResult, SubsystemTreeNode,
};
use crate::support_state::{
    ConfigurationSupportData, ObjectSupportData, SupportReadError, SupportState,
};
use crate::validation_subject::{
    CommonTemplateDescriptorFacts, MetaLocalInfo, MetadataChildProfile,
};
use crate::wsdl::Definition;
use crate::{
    MetaElementData, MetaExchangeContentItem, MetaInfoPropertyValue, MetaObservedProperty,
    MetaPredefinedItemsData, MetaSupportStatus, MetadataKind,
};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use unica_address::source_target::MetadataAddress;
use unica_source_contract::SourceSetKind;

/// Идентичность владельца модуля и его связь с основной конфигурацией.
pub struct ModuleOwner {
    pub uuid: uuid::Uuid,
    pub parent: Option<uuid::Uuid>,
    pub adopted: bool,
}

/// Идентификатор порождённого типа и его возможный источник события.
pub type GeneratedSource = (uuid::Uuid, Option<crate::MetaEventSource>);

/// Разбор дескрипторов метаданных для чтения.
pub trait MetadataReadCodec: Send + Sync {
    /// Привязка по имени явно разрешена расширением.
    fn maps_by_name(&self, descriptor: &[u8]) -> bool;

    /// Владелец модуля с подтверждённым видом и именем.
    fn module_owner(
        &self,
        descriptor: &[u8],
        kind: MetadataKind,
        name: &str,
    ) -> Option<ModuleOwner>;

    /// Все порождённые типы владельца для проверки однозначности источника события.
    fn generated_sources(
        &self,
        descriptor: &[u8],
        kind: &str,
        name: &str,
    ) -> Option<Vec<GeneratedSource>>;

    /// Источники событий, входящие в определяемый тип.
    fn defined_type_event_sources(
        &self,
        descriptor: &[u8],
    ) -> Result<Vec<crate::MetaEventSource>, String>;

    /// Для свойства модуля установлен режим расширения.
    fn is_extended(&self, descriptor: &[u8], property: &str) -> bool;

    /// Проверяет формат макета и его регистрацию у выбранного внешнего объекта.
    fn external_template_matches_owner(
        &self,
        owner: &str,
        descriptor: &[u8],
        address: &unica_address::source_target::MetadataAddress,
        name: &str,
        format: &str,
    ) -> bool;

    /// Расписание регламентного задания из текста `Schedule.xml`.
    fn job_schedule(&self, text: &str) -> Result<Value, String>;

    /// `LocationURL` WS-ссылки. Свойства нет — `None`.
    fn ws_reference_location(&self, descriptor: &[u8]) -> Result<Option<String>, String>;

    /// Комментарий объекта вида `kind`. Комментария нет — `None`.
    fn descriptor_comment(&self, descriptor: &[u8], kind: &str) -> Result<Option<String>, String>;
    fn descriptor_localized_property(
        &self,
        descriptor: &str,
        kind: &str,
        name: &str,
    ) -> Result<Option<String>, String>;

    /// Подтверждает имя интерфейса обычного приложения и читает его синоним.
    fn ordinary_interface_synonym(
        &self,
        descriptor: &[u8],
        expected_name: &str,
    ) -> Result<Option<String>, String>;

    /// Код языка из дескриптора `Language`.
    fn language_code(&self, descriptor: &[u8]) -> Result<String, String>;

    /// Состав и режим функциональной опции `name`.
    fn functional_option(
        &self,
        descriptor: &str,
        name: &str,
    ) -> Result<FunctionalOptionFacts, String>;

    /// Свойства нумератора документов. Нечитаемое свойство не прерывает
    /// чтение остальных и попадает в `unreadable`.
    fn numerator(&self, descriptor: &[u8]) -> Result<NumeratorFacts, String>;

    fn common_attribute_applies(
        &self,
        descriptor: &[u8],
        attribute: &MetadataAddress,
        owner: &MetadataAddress,
    ) -> Result<bool, String>;
    fn completion_predefined_code_type(
        &self,
        descriptor: &[u8],
        owner: &MetadataAddress,
        kind: MetadataKind,
    ) -> Result<Option<String>, String>;
    /// Флаги индексирования, истории и ввода общего реквизита.
    /// Нечитаемые поля попадают в `unreadable`, остальные сохраняются.
    fn common_attribute(&self, descriptor: &[u8], payload: &mut Value) -> Result<(), String>;

    /// Дополняет ответ чтения элемента стиля его видом и значением.
    fn style_item(&self, descriptor: &[u8], payload: &mut Value) -> Result<(), String>;

    /// Дополняет ответ чтения цвета палитры его синонимом и цветом.
    fn palette_color(&self, descriptor: &[u8], payload: &mut Value) -> Result<(), String>;

    /// Дополняет ответ чтения очереди её синонимом, свойствами
    /// обработки и дочерними.
    fn queue(&self, descriptor: &[u8], payload: &mut Value) -> Result<(), String>;
    /// Встроенные реквизиты и табличные части уже подтверждённого владельца EPF или ERF.
    fn external_inline_members(
        &self,
        descriptor: &[u8],
        target: &MetadataAddress,
        checkpoint: &mut dyn FnMut() -> Result<(), ReadStopped>,
    ) -> Result<ExternalInlineMembers, ExternalInlineReadError>;

    /// Подчинённые внешнего источника данных, его таблицы, куба и таблицы
    /// измерения куба в `payload.collections`. Вид вне профиля `payload`
    /// не меняет.
    fn external_data_source_members(
        &self,
        descriptor: &[u8],
        kind: &str,
        target: &MetadataAddress,
        payload: &mut Value,
    ) -> Result<(), String>;

    /// Синоним и выбранные свойства корня видов без собственного профиля
    /// чтения (#1568). Вид вне профиля `payload` не меняет.
    fn identity_root_facts(
        &self,
        descriptor: &[u8],
        kind: &str,
        payload: &mut Value,
    ) -> Result<(), String>;

    /// Комментарий и цвет элемента стиля `name`. `relative` — путь
    /// дескриптора в источнике: по нему кодек узнаёт профиль записи.
    fn style_properties(
        &self,
        descriptor: &str,
        name: &str,
        relative: &Path,
    ) -> Result<StyleItemPropertiesObservation, String>;

    /// Основные формы сохранения и загрузки хранилища настроек как адреса
    /// текущего набора. Повреждённые назначения попадают в `unreadable`.
    fn settings_storage_forms(
        &self,
        descriptor: &[u8],
        source_set: &str,
        payload: &mut Value,
    ) -> Result<(), String>;

    /// Свойства формы и ограничения чтения, которые не прерывают его.
    fn form_metadata(
        &self,
        descriptor: &[u8],
        target: &MetadataAddress,
    ) -> Result<(Map<String, Value>, Vec<String>), String>;

    /// Состав плана обмена из `Ext/Content.xml`.
    fn exchange_content(&self, text: &str) -> Result<ExchangeContentFacts, String>;

    /// Объявления WSDL из `WSDefinition.xml`. Нечитаемый документ кодек
    /// описывает в самом [`Definition`]; ошибкой метод завершается только
    /// при остановке через `checkpoint`.
    fn wsdl(
        &self,
        bytes: &[u8],
        checkpoint: &mut dyn FnMut() -> Result<(), ReadStopped>,
    ) -> Result<Definition, ReadStopped>;

    /// Свойства корня из `Configuration.xml` вместе с уже прочитанными
    /// сопутствующими документами.
    fn configuration_info(
        &self,
        text: &str,
        support: ConfigurationSupportData,
        home_page: Option<CfHomePageData>,
        command_interface: Option<CfInterfaceData>,
        panels: Option<Value>,
    ) -> Result<CfInfoData, String>;

    /// Домашняя страница конфигурации из `Ext/HomePageWorkArea.xml`.
    fn configuration_home_page(&self, text: &str) -> Result<CfHomePageData, String>;

    /// Командный интерфейс конфигурации из `Ext/CommandInterface.xml`.
    fn configuration_command_interface(&self, text: &str) -> Result<CfInterfaceData, String>;

    /// Путь документа панелей клиентского приложения от корня конфигурации.
    fn client_interface_relative(&self) -> &'static str;

    /// Явная структура и, если возможно, раскладка для записи.
    fn client_panels(
        &self,
        text: &str,
    ) -> Result<(Option<Value>, crate::configuration::CfPanelLayoutData), String>;

    /// Дескриптор подсистемы. `path` называет его в сообщениях;
    /// `has_command_interface` — есть ли у подсистемы командный интерфейс.
    /// Второй элемент — предупреждения разбора.
    fn subsystem_info(
        &self,
        path: &Path,
        text: &str,
        has_command_interface: bool,
    ) -> Result<(SubsystemInfoData, Vec<String>), String>;

    /// Прямые включения и регистрации для обхода поддерева по адресу.
    fn subsystem_content(
        &self,
        bytes: &[u8],
        expected_name: &str,
        at: &str,
    ) -> Result<crate::subsystem_topology::DirectSubsystemContent, String>;

    /// Командный интерфейс подсистемы. `path` называет его в сообщениях.
    fn subsystem_command_interface(
        &self,
        path: &Path,
        text: &str,
    ) -> Result<SubsystemCommandInterfaceData, String>;

    /// Ответ чтения подсистемы из разобранных частей.
    fn subsystem_result(
        &self,
        data: SubsystemInfoData,
        tree: Option<Vec<SubsystemTreeNode>>,
        command_interface: Option<SubsystemCommandInterfaceData>,
        support: ObjectSupportData,
    ) -> SubsystemInfoResult;

    /// Проверка содержимого подсистемы. Файлы открывает вызывающий через
    /// `exists` и `read_optional`. Итог: прошла ли проверка, отчёт и путь
    /// проверенного дескриптора.
    fn check_subsystem_content(
        &self,
        text: &str,
        xml_path: PathBuf,
        detailed: bool,
        exists: &mut dyn FnMut(&Path) -> Result<bool, String>,
        read_optional: &mut dyn FnMut(&Path) -> Result<Option<String>, String>,
    ) -> Result<(bool, String, PathBuf), String>;

    /// UUID корневого объекта в дескрипторе: по нему ищется правило поддержки.
    fn support_root_uuid(&self, descriptor: &[u8]) -> Option<String>;

    /// UUID самого корня конфигурации, чья запись поддержки проверяется.
    fn configuration_support_uuid(&self, descriptor: &[u8]) -> Option<String>;

    /// Потоковый разбор `Ext/ParentConfigurations.bin`. Файл читает
    /// вызывающий и отдаёт его частями.
    fn support_stream(&self) -> Box<dyn SupportStateStream>;

    /// Заимствование объекта расширением по его дескриптору.
    fn borrowing(&self, descriptor: &[u8]) -> Result<MetaBorrowing, String>;

    /// Дескриптор заимствует объект родителя. Нечитаемый дескриптор —
    /// не заимствование.
    fn extends_parent(&self, descriptor: &[u8]) -> bool;

    /// Свойства общего модуля. Повреждённая структура дескриптора —
    /// ошибка здесь, а не отсутствие свойства потом.
    fn common_module_properties<'a>(
        &self,
        descriptor: &'a str,
    ) -> Result<Box<dyn MetaPropertySource + 'a>, String>;

    /// Локальные свойства объекта из его дескриптора.
    fn local_info(
        &self,
        descriptor: &[u8],
        target: &MetadataAddress,
        support: MetaSupportStatus,
        source_kind: SourceSetKind,
    ) -> Result<MetaLocalInfo, MetaFailure>;

    /// Каталог объектов вида `kind` от корня источника.
    fn metadata_directory(&self, kind: MetadataKind) -> &'static str;

    /// Все предопределённые элементы из `Ext/Predefined.xml`. `code_type` —
    /// `CodeType` владельца как он записан; без него коды не проверить, и
    /// чтение отказывает. `checkpoint` может остановить разбор.
    fn predefined_items(
        &self,
        bytes: &[u8],
        kind: MetadataKind,
        code_type: Option<&str>,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<MetaPredefinedItemsData, String>;

    /// Факты общего макета из его дескриптора.
    fn common_template(
        &self,
        descriptor: &[u8],
        target: &MetadataAddress,
    ) -> Result<CommonTemplateDescriptorFacts, String>;

    /// Адрес и профиль подчинённого объекта по дескриптору. Дескриптор
    /// другого вида — `None`.
    fn child_profile(
        &self,
        descriptor: &[u8],
        owner: &MetadataAddress,
    ) -> Result<Option<(MetadataAddress, MetadataChildProfile)>, String>;

    /// Профиль содержимого формы по её дескриптору.
    fn form_profile(&self, descriptor: &[u8]) -> Result<MetadataChildProfile, String>;

    /// Поля основной таблицы автоматического динамического списка.
    fn dynamic_list_fields(
        &self,
        descriptor: &[u8],
        target: &MetadataAddress,
    ) -> Result<Vec<MetadataTableField>, String>;

    /// Имена реквизитов и табличных частей объекта с реквизитами каждой из
    /// них. Член без имени пропускается.
    fn object_member_names(&self, descriptor: &[u8]) -> Result<ObjectMemberNames, String>;

    /// Ошибки форм, макетов и команд объекта — те же, что называет `check`,
    /// без удержания их содержимого. `descriptor` — путь описания владельца
    /// в пространстве путей `reader`.
    fn child_resource_diagnostics(
        &self,
        reader: &dyn crate::child_resources::TypedChildResourceRead,
        descriptor: &std::path::Path,
        owner: &MetadataAddress,
        kind: &str,
        name: &str,
        owner_xml: &str,
    ) -> Vec<crate::MetaDiagnostic>;

    /// Каталоги рядом с описанием владельца, которые читает эта проверка.
    fn observed_child_directories(&self) -> Vec<&'static str>;

    /// Глубина дерева дочернего ресурса, глубже которой проверка не читает.
    fn child_tree_max_depth(&self) -> usize;
}

/// Имена членов объекта, которые видит код его модуля.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjectMemberNames {
    pub tabular_column_types: std::collections::BTreeMap<(String, String), String>,
    pub attribute_types: std::collections::BTreeMap<String, String>,
    pub attributes: Vec<String>,
    /// Табличные части и имена их реквизитов.
    pub tabular_sections: Vec<(String, Vec<String>)>,
}

/// Поле основной таблицы метаданных.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataTableField {
    pub name: String,
    pub alias: Option<String>,
    pub type_name: Option<String>,
}

/// Прямые свойства одного разобранного дескриптора.
pub trait MetaPropertySource {
    /// Свойство из профиля `META_INFO_PROPERTY_PROFILE`. Нет свойства — `None`.
    fn info(&self, name: &str) -> Result<Option<MetaInfoPropertyValue>, ReadFinding>;

    /// `ObjectBelonging` или `ExtendedConfigurationObject`. Нет свойства — `None`.
    fn borrowing(&self, name: &str) -> Result<Option<String>, ReadFinding>;
}

/// Разбор состояния поддержки по частям файла.
pub trait SupportStateStream: Send {
    /// Следующая часть файла.
    fn feed(&mut self, chunk: &[u8]) -> Result<(), SupportReadError>;

    /// Итог после последней части.
    fn finish(self: Box<Self>) -> Result<SupportState, SupportReadError>;
}

/// Чтение остановлено вызывающим через `checkpoint`. Причину остановки
/// хранит вызывающий.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadStopped;

/// Члены внешнего объекта и ограничения чтения отдельных свойств.
pub struct ExternalInlineMembers {
    pub attributes: Vec<MetaElementData>,
    pub tabular_sections: Vec<MetaElementData>,
    pub unreadable: Vec<ReadFinding>,
}

pub enum ExternalInlineReadError {
    InvalidDescriptor(String),
    Stopped,
}

impl From<ReadStopped> for ExternalInlineReadError {
    fn from(_: ReadStopped) -> Self {
        Self::Stopped
    }
}

/// Элементы состава плана обмена и ошибки элементов, которые не удалось прочитать.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExchangeContentFacts {
    pub items: Vec<MetaExchangeContentItem>,
    pub errors: Vec<String>,
}

/// Свойства функциональной опции, которые показывает чтение.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionalOptionFacts {
    /// Путь хранения значения опции.
    pub location: String,
    /// `PrivilegedGetMode`.
    pub privileged_get_mode: bool,
}

/// Свойства нумератора документов и поля, которые не удалось прочитать.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumeratorFacts {
    pub properties: Vec<MetaObservedProperty>,
    pub unreadable: Vec<ReadFinding>,
}

/// Поле, которое кодек не смог прочитать, и причина.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadFinding {
    pub field: String,
    pub message: String,
}
