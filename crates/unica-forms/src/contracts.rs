//! Контракты семейства Form (#1447): каждая операция публикует ровно те
//! ключи, которые пишет её писатель. Ключ, которого писатель не пишет,
//! отказывает `bad_value` до записи, а не теряется молча.

use crate::operations::FormOperation;
use serde_json::{json, Map, Value};
use unica_metadata::event::FormCallType;
use unica_operation_contract::{object, text, FormatValidator, OperationContract};
use unica_source_contract::format_identity::{
    member_property_exists, member_property_since, PlatformLine,
};

const FORM_HELP: &str = "skills/form-edit/SKILL.md";

/// Тип JSON, в котором писатель элемента (`emit_form_*`) читает ключ.
/// Контракт `item.add` уточняет его схемой ключа, компиляция формы
/// отвергает значение другого типа по имени ключа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementKeyType {
    /// Любое значение: различитель вида или ключ, который писатель проверяет
    /// сам с более точным отказом (`width`, `height`).
    Any,
    Str,
    Bool,
    /// Целое число или строка с ним.
    Integer,
    /// Строка или словарь языков.
    Text,
    /// Строка или объект (ссылка на стиль или его части).
    StrOrObject,
    Array,
    Object,
}

impl ElementKeyType {
    pub fn accepts(self, value: &Value) -> bool {
        match self {
            Self::Any => true,
            Self::Str => value.is_string(),
            Self::Bool => value.is_boolean(),
            Self::Integer => {
                value.as_i64().is_some()
                    || value
                        .as_str()
                        .is_some_and(|s| s.trim().parse::<i64>().is_ok())
            }
            Self::Text | Self::StrOrObject => value.is_string() || value.is_object(),
            Self::Array => value.is_array(),
            Self::Object => value.is_object(),
        }
    }

    pub const fn describe(self) -> &'static str {
        match self {
            Self::Any => "any value",
            Self::Str => "a string",
            Self::Bool => "a boolean",
            Self::Integer => "a number",
            Self::Text => "a string or a language map",
            Self::StrOrObject => "a string or an object",
            Self::Array => "an array",
            Self::Object => "an object",
        }
    }
}

/// Ключи писателя элемента с типом, в котором он их читает.
pub type ElementKeys = &'static [(&'static str, ElementKeyType)];

/// Вид элемента, который создаёт `item.add`: имя вида в `type`, его
/// синонимы, различитель вида в описании формы и ключи, которые генератор
/// элемента (`form::emit_form_*`) записывает в XML этого вида. Один список
/// служит и контракту `item.add`, и компиляции формы.
pub struct FormElementKind {
    pub kind: &'static str,
    pub aliases: &'static [&'static str],
    /// Различитель вида в описании формы (`input`, `table`, …).
    pub description_key: &'static str,
    pub keys: ElementKeys,
}

impl FormElementKind {
    pub fn key_names(&self) -> impl Iterator<Item = &'static str> {
        self.keys.iter().map(|(key, _)| *key)
    }
}

/// Вид элемента по его различителю в описании формы.
pub fn form_element_kind_by_description_key(key: &str) -> Option<&'static FormElementKind> {
    FORM_ELEMENT_KINDS
        .iter()
        .find(|kind| kind.description_key == key)
}

/// Флаги, которые пишет `emit_form_common_flags` у каждого вида.
#[cfg(test)]
const COMMON_FLAGS: [&str; 6] = [
    "visible",
    "hidden",
    "userVisible",
    "enabled",
    "disabled",
    "readOnly",
];

macro_rules! with_common_flags {
    ($(($key:literal, $type:ident)),* $(,)?) => {
        &[
            ("visible", ElementKeyType::Bool),
            ("hidden", ElementKeyType::Bool),
            ("userVisible", ElementKeyType::Bool),
            ("enabled", ElementKeyType::Bool),
            ("disabled", ElementKeyType::Bool),
            ("readOnly", ElementKeyType::Bool),
            $(($key, ElementKeyType::$type)),*
        ]
    };
}

/// Ключи динамического списка у таблицы: генератор пишет их блоком только
/// при `_dynList: true`.
pub const FORM_DYNAMIC_LIST_KEYS: &[&str] = &[
    "autoRefresh",
    "autoRefreshPeriod",
    "choiceFoldersAndItems",
    "restoreCurrentRow",
    "showRoot",
    "allowRootChoice",
    "updateOnDataChange",
    "allowGettingCurrentRowURL",
];

pub const FORM_ELEMENT_KINDS: &[FormElementKind] = &[
    FormElementKind {
        kind: "InputField",
        aliases: &["InputField", "Input", "Field"],
        description_key: "input",
        keys: with_common_flags![
            ("path", Str),
            ("title", Str),
            ("tooltip", Text),
            ("tooltipRepresentation", Str),
            ("titleLocation", Str),
            ("multiLine", Bool),
            ("passwordMode", Bool),
            ("choiceButton", Bool),
            ("clearButton", Bool),
            ("spinButton", Bool),
            ("dropListButton", Bool),
            ("markIncomplete", Bool),
            ("skipOnInput", Bool),
            ("showInHeader", Bool),
            ("headerHorizontalAlign", Str),
            ("autoMaxWidth", Bool),
            ("autoMaxHeight", Bool),
            ("footerDataPath", Str),
            ("width", Any),
            ("height", Any),
            ("multipleValueDataPath", Str),
            ("multipleValuePictureDataPath", Str),
            ("multipleValuePresentDataPath", Str),
            ("horizontalStretch", Bool),
            ("verticalStretch", Bool),
            ("horizontalAlign", Str),
            ("inputHint", Str),
        ],
    },
    FormElementKind {
        kind: "CheckBox",
        aliases: &["CheckBox", "CheckBoxField"],
        description_key: "check",
        keys: with_common_flags![
            ("path", Str),
            ("title", Str),
            ("tooltip", Text),
            ("tooltipRepresentation", Str),
            ("titleLocation", Str),
            ("checkBoxType", Str),
            ("footerDataPath", Str),
        ],
    },
    FormElementKind {
        kind: "LabelField",
        aliases: &["LabelField"],
        description_key: "labelField",
        keys: with_common_flags![
            ("path", Str),
            ("tooltip", Text),
            ("tooltipRepresentation", Str),
            ("footerDataPath", Str),
        ],
    },
    FormElementKind {
        kind: "HTMLDocumentField",
        aliases: &["HTMLDocumentField"],
        description_key: "html",
        keys: with_common_flags![
            ("path", Str),
            ("title", Str),
            ("tooltip", Text),
            ("tooltipRepresentation", Str),
            ("skipOnInput", Bool),
            ("titleLocation", Str),
            ("width", Any),
            ("height", Any),
            ("autoMaxWidth", Bool),
            ("autoMaxHeight", Bool),
        ],
    },
    FormElementKind {
        kind: "TextDocumentField",
        aliases: &["TextDocumentField"],
        description_key: "textDoc",
        keys: with_common_flags![
            ("path", Str),
            ("title", Str),
            ("tooltip", Text),
            ("tooltipRepresentation", Str),
            ("titleLocation", Str),
            ("width", Any),
            ("height", Any),
            ("autoMaxWidth", Bool),
            ("autoMaxHeight", Bool),
        ],
    },
    FormElementKind {
        kind: "Label",
        aliases: &["Label", "LabelDecoration"],
        description_key: "label",
        keys: with_common_flags![
            ("title", Text),
            ("formatted", Bool),
            ("hyperlink", Bool),
            ("width", Any),
            ("height", Any),
            ("autoMaxWidth", Bool),
            ("autoMaxHeight", Bool),
            ("tooltipRepresentation", Str),
        ],
    },
    FormElementKind {
        kind: "Button",
        aliases: &["Button"],
        description_key: "button",
        keys: with_common_flags![
            ("representation", Str),
            ("command", Str),
            ("commandName", Str),
            ("stdCommand", Str),
            ("title", Str),
            ("tooltip", Text),
            ("tooltipRepresentation", Str),
            ("defaultButton", Bool),
            ("picture", Str),
            ("locationInCommandBar", Str),
            ("backColor", Str),
            ("font", StrOrObject),
        ],
    },
    FormElementKind {
        kind: "Group",
        aliases: &["Group", "UsualGroup"],
        description_key: "group",
        keys: with_common_flags![
            ("title", Str),
            ("behavior", Str),
            ("collapsed", Bool),
            ("representation", Str),
            ("titleDataPath", Str),
            ("currentRowUse", Str),
            ("showTitle", Bool),
            ("showLeftMargin", Bool),
        ],
    },
    FormElementKind {
        kind: "Pages",
        aliases: &["Pages"],
        description_key: "pages",
        keys: with_common_flags![
            ("title", Str),
            ("pagesRepresentation", Str),
            ("currentRowUse", Str),
        ],
    },
    FormElementKind {
        kind: "Page",
        aliases: &["Page"],
        description_key: "page",
        keys: with_common_flags![("title", Str), ("showTitle", Bool), ("titleDataPath", Str)],
    },
    FormElementKind {
        kind: "Table",
        aliases: &["Table"],
        description_key: "table",
        keys: with_common_flags![
            ("representation", Str),
            ("autoInsertNewRow", Bool),
            ("path", Str),
            ("commandBarLocation", Str),
            ("initialTreeView", Str),
            ("enableDrag", Bool),
            ("rowPictureDataPath", Str),
            ("tableAutofill", Bool),
            ("_dynList", Bool),
            ("autoRefresh", Bool),
            ("autoRefreshPeriod", Integer),
            ("choiceFoldersAndItems", Str),
            ("restoreCurrentRow", Bool),
            ("showRoot", Bool),
            ("allowRootChoice", Bool),
            ("updateOnDataChange", Str),
            ("allowGettingCurrentRowURL", Bool),
        ],
    },
    FormElementKind {
        kind: "CommandBar",
        aliases: &["CommandBar"],
        description_key: "cmdBar",
        keys: with_common_flags![("commandSource", Str), ("autofill", Bool)],
    },
];

/// Виды, у которых `item.add` принимает `orientation`: описание формы пишет
/// её значением различителя `group`, поэтому в ключи писателя она не входит.
pub const FORM_ORIENTATION_KINDS: &[&str] = &["Group", "Page"];

/// Ключи вложенного дерева, companion-содержимого и событий, которые
/// `item.add` больше не принимает (Р2, #1447): элемент добавляется один,
/// вложенный — отдельным `item.add` на адресе контейнера, обработчик —
/// `event.bind` на адресе события.
pub const FORM_ELEMENT_NESTED_KEYS: &[&str] = &[
    "children",
    "columns",
    "elements",
    "commandBar",
    "autoCmdBar",
    "autoCommandBar",
    "contextMenu",
    "extendedTooltip",
];
pub const FORM_ELEMENT_EVENT_KEYS: &[&str] = &["on", "handlers"];

/// Перечисления 8.3.27, которыми ограничены значения ключей элемента.
/// Тест писателя сверяет их с его собственным справочником перечислений.
pub fn form_element_enum(kind: &str, key: &str) -> Option<&'static [&'static str]> {
    Some(match (kind, key) {
        (_, "titleLocation") => &["None", "Auto", "Left", "Top", "Right", "Bottom"],
        (_, "checkBoxType") => &["Auto", "CheckBox", "Tumbler", "Switcher"],
        (_, "headerHorizontalAlign" | "horizontalAlign") => &["Left", "Center", "Right", "Auto"],
        (_, "tooltipRepresentation") => &[
            "Auto",
            "None",
            "Button",
            "Balloon",
            "ShowAuto",
            "ShowTop",
            "ShowBottom",
            "ShowLeft",
            "ShowRight",
        ],
        (_, "orientation") => &[
            "Horizontal",
            "Vertical",
            "HorizontalIfPossible",
            "AlwaysHorizontal",
        ],
        (_, "behavior") => &["Usual", "Collapsible", "PopUp", "Auto"],
        ("Group", "representation") => &[
            "None",
            "StrongSeparation",
            "WeakSeparation",
            "NormalSeparation",
            "GroupBox",
            "Line",
            "Margin",
        ],
        ("Table", "representation") => &["List", "HierarchicalList", "Tree"],
        ("Button", "representation") => &["Text", "Picture", "PictureAndText", "Auto"],
        (_, "currentRowUse") => &["Use", "DontUse", "Auto"],
        (_, "pagesRepresentation") => &[
            "None",
            "TabsOnTop",
            "TabsOnBottom",
            "TabsOnLeftHorizontal",
            "TabsOnRightHorizontal",
            "Swipe",
            "Auto",
        ],
        (_, "commandBarLocation") => &["None", "Auto", "Top", "Bottom"],
        (_, "initialTreeView") => &["NoExpand", "ExpandTopLevel", "ExpandAllLevels"],
        (_, "choiceFoldersAndItems") => &["Items", "Folders", "FoldersAndItems"],
        (_, "updateOnDataChange") => &["Auto", "DontUpdate"],
        (_, "locationInCommandBar") => &[
            "Auto",
            "InAdditionalSubmenu",
            "InCommandBar",
            "InCommandBarAndInAdditionalSubmenu",
        ],
        _ => return None,
    })
}

const NSTR_FORMAT: &str = "localized-nstr";
const FORM_FORMAT_VALIDATORS: &[FormatValidator] = &[FormatValidator {
    name: NSTR_FORMAT,
    validate: |value| {
        let text = value
            .as_str()
            .ok_or_else(|| unica_metadata::LOCALIZED_VALUE_FORM.to_owned())?;
        unica_metadata::parse_nstr(text).map(|_| ())
    },
}];

fn nstr() -> Value {
    let mut schema = unica_metadata::localized_value_schema();
    schema["format"] = json!(NSTR_FORMAT);
    schema
}

fn element_key_schema(kind: &str, key: &str) -> Value {
    if let Some(values) = form_element_enum(kind, key) {
        return json!({"type":"string","enum":values});
    }
    match key {
        "title" if kind == "Label" => json!({"anyOf":[
            nstr(),
            object(&[("text", nstr()), ("formatted", json!({"type":"boolean"}))], &["text"]),
        ],
        "description":"Decoration text in NStr form, optionally with its formatting flag. Without a title the decoration shows its name."}),
        "title" | "inputHint" | "tooltip" => nstr(),
        "width" | "height" => json!({"type":"integer","minimum":0,
            "description":"Integer in 0..=4294967295."}),
        "autoRefreshPeriod" => json!({"type":"integer","minimum":0}),
        "font" => json!({"anyOf":[
            text(true),
            object(&[("ref",text(true)),("faceName",text(true)),("height",json!({"type":"number"})),
                ("bold",json!({"type":"boolean"})),("italic",json!({"type":"boolean"})),
                ("underline",json!({"type":"boolean"})),("strikeout",json!({"type":"boolean"})),
                ("kind",text(true)),("scale",json!({"type":"number"}))], &[]),
        ],"description":"A style font reference, or font attributes."}),
        "path"
        | "footerDataPath"
        | "titleDataPath"
        | "rowPictureDataPath"
        | "multipleValueDataPath"
        | "multipleValuePictureDataPath"
        | "multipleValuePresentDataPath" => json!({"type":"string","pattern":r"\S",
            "description":"Data path from the form attributes, e.g. Объект.Наименование."}),
        "command" => json!({"type":"string","pattern":r"\S",
            "description":"A form command name: written as Form.Command.<name>."}),
        "commandName" => json!({"type":"string","pattern":r"\S",
            "description":"A full command reference, e.g. CommonCommand.X."}),
        "stdCommand" => json!({"type":"string","pattern":r"\S",
            "description":"A standard command: Close → Form.StandardCommand.Close; Items.Add → Form.Item.Items.StandardCommand.Add."}),
        "picture" => json!({"type":"string","pattern":r"\S",
            "description":"Picture reference, e.g. StdPicture.Refresh."}),
        "backColor" => json!({"type":"string","pattern":r"\S",
            "description":"Color as the platform writes it, e.g. style:ButtonBackColor or web:Red."}),
        "commandSource" => json!({"type":"string","pattern":r"\S"}),
        "_dynList" => json!({"type":"boolean",
            "description":"The table shows a DynamicList attribute: writes the dynamic-list block; the dynamic-list keys need it."}),
        key if only_true_is_written(kind, key) => json!({"type":"boolean","enum":[true],
            "description":"Only true is written; an explicit false is not written by this operation yet."}),
        _ => json!({"type":"boolean"}),
    }
}

/// Флаги, которые писатель вида пишет только со значением `true`, а платформа
/// отличает явный `false` от отсутствия тега (выгрузка 8.3.27): `false`
/// потерялся бы молча, поэтому контракт его не принимает.
fn only_true_is_written(kind: &str, key: &str) -> bool {
    match kind {
        "InputField" => matches!(
            key,
            "clearButton"
                | "spinButton"
                | "dropListButton"
                | "markIncomplete"
                | "skipOnInput"
                | "horizontalStretch"
                | "verticalStretch"
        ),
        "CommandBar" => key == "autofill",
        _ => false,
    }
}

fn element_item_schema(kinds: &[&str]) -> Value {
    let variants: Vec<Value> = FORM_ELEMENT_KINDS
        .iter()
        .filter(|kind| kinds.is_empty() || kinds.contains(&kind.kind))
        .map(|kind| {
            let mut kind_schema = json!({"type":"string","enum":kind.aliases});
            if kind.kind == "InputField" {
                kind_schema["default"] = json!("InputField");
            }
            let mut fields = vec![
                (
                    "name",
                    json!({"type":"string","pattern":r"\S",
                        "description":"New element name, unused in the form."}),
                ),
                ("type", kind_schema),
                (
                    "after",
                    json!({"type":"string","pattern":r"\S",
                        "description":"Sibling in the same container the element follows."}),
                ),
            ];
            for key in kind.key_names() {
                fields.push((key, element_key_schema(kind.kind, key)));
                // Ориентация группы и страницы стоит за заголовком, как
                // в справке вида; описание формы пишет её различителем.
                if key == "title" && FORM_ORIENTATION_KINDS.contains(&kind.kind) {
                    fields.push(("orientation", element_key_schema(kind.kind, "orientation")));
                }
            }
            // Без `type` элемент — поле ввода: другие виды требуют его явно,
            // и стандартный валидатор схемы выбирает тот же вариант.
            let required: &[&str] = match kind.kind {
                "InputField" => &["name"],
                "TextDocumentField" => &["name", "type", "path"],
                _ => &["name", "type"],
            };
            object(&fields, required)
        })
        .collect();
    json!({"type":"object","x-unica-discriminator":"type","anyOf":variants})
}

fn column_item_schema() -> Value {
    object(
        &[
            ("name", text(true)),
            ("title", nstr()),
            ("type", text(true)),
        ],
        &["name", "type"],
    )
}

fn attribute_item_schema() -> Value {
    object(
        &[
            (
                "name",
                json!({"type":"string","pattern":r"\S",
                    "description":"New attribute name, unused in the form."}),
            ),
            ("title", nstr()),
            (
                "type",
                json!({"type":"string","pattern":r"\S",
                    "description":"Type: String, Boolean, Number, Date, string(100), decimal(15,2), CatalogObject.X, ValueTable, DynamicList, or `A | B`. Without type the attribute has an empty type."}),
            ),
            ("main", json!({"type":"boolean"})),
            ("savedData", json!({"type":"boolean"})),
            (
                "fillChecking",
                json!({"type":"string","enum":["ShowError"],
                    "description":"Fill check, written as <FillCheck>ShowError</FillCheck>; omit it for no check."}),
            ),
            (
                "columns",
                json!({"type":"array","minItems":1,"items":column_item_schema(),
                "description":"Columns of a ValueTable or ValueTree attribute."}),
            ),
            (
                "settings",
                object(
                    &[
                        (
                            "mainTable",
                            json!({"type":"string","pattern":r"\S",
                            "description":"DynamicList only. Qualified name of its main metadata table, e.g. Catalog.Relations."}),
                        ),
                        (
                            "filter",
                            json!({"type":"array","minItems":1,"items":object(
                            &[
                                ("field", text(true)),
                                ("value", object(&[("kind", json!({"type":"string","enum":["runtime"]}))], &["kind"])),
                            ],
                            &["field", "value"],
                        ),"description":"Equal comparisons. A server-side form handler fills each right operand before the list reads data."}),
                        ),
                    ],
                    &["mainTable"],
                ),
            ),
        ],
        &["name"],
    )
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
    // auxiliary ones, name common forms of the set.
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

/// The form slots an owner kind has in the 8.3.27 export, by contract key;
/// `None` for a kind without a known set, which accepts every slot.
pub fn form_slots_of(kind: &str) -> Option<&'static [&'static str]> {
    const HIERARCHICAL: &[&str] = &[
        "defaultObjectForm",
        "defaultFolderForm",
        "defaultListForm",
        "defaultChoiceForm",
        "defaultFolderChoiceForm",
        "auxiliaryObjectForm",
        "auxiliaryFolderForm",
        "auxiliaryListForm",
        "auxiliaryChoiceForm",
        "auxiliaryFolderChoiceForm",
    ];
    const OBJECT: &[&str] = &[
        "defaultObjectForm",
        "defaultListForm",
        "defaultChoiceForm",
        "auxiliaryObjectForm",
        "auxiliaryListForm",
        "auxiliaryChoiceForm",
    ];
    Some(match kind {
        "Catalog" | "ChartOfCharacteristicTypes" => HIERARCHICAL,
        "Document"
        | "BusinessProcess"
        | "Task"
        | "ExchangePlan"
        | "ChartOfAccounts"
        | "ChartOfCalculationTypes" => OBJECT,
        "Enum" => &[
            "defaultListForm",
            "defaultChoiceForm",
            "auxiliaryListForm",
            "auxiliaryChoiceForm",
        ],
        "AccumulationRegister" | "AccountingRegister" | "CalculationRegister" => {
            &["defaultListForm", "auxiliaryListForm"]
        }
        "InformationRegister" => &[
            "defaultRecordForm",
            "defaultListForm",
            "auxiliaryRecordForm",
            "auxiliaryListForm",
        ],
        "Constant" => &["defaultForm"],
        "DataProcessor" | "ExternalDataProcessor" | "DocumentJournal" | "FilterCriterion" => {
            &["defaultForm", "auxiliaryForm"]
        }
        "Report" | "ExternalReport" => &[
            "defaultForm",
            "auxiliaryForm",
            "defaultSettingsForm",
            "auxiliarySettingsForm",
            "defaultVariantForm",
        ],
        "SettingsStorage" => &[
            "defaultSaveForm",
            "defaultLoadForm",
            "auxiliarySaveForm",
            "auxiliaryLoadForm",
        ],
        "Configuration" => &[
            "defaultReportForm",
            "defaultReportVariantForm",
            "defaultReportSettingsForm",
            "defaultDynamicListSettingsForm",
            "defaultSearchForm",
            "defaultDataHistoryChangeHistoryForm",
            "defaultDataHistoryVersionDataForm",
            "defaultDataHistoryVersionDifferencesForm",
            "defaultCollaborationSystemUsersChoiceForm",
            "defaultConstantsForm",
        ],
        _ => return None,
    })
}

/// The form slots an owner kind has in a set of platform `line`: those of
/// 8.3.27 and those a later line adds up to `line`
/// (INV.SOURCE.PROFILE-CAPABILITIES).
pub fn form_slots_in(kind: &str, line: Option<PlatformLine>) -> Option<Vec<&'static str>> {
    let mut slots = form_slots_of(kind)?.to_vec();
    slots.extend(
        FORM_SLOTS
            .iter()
            .filter(|(_, property)| {
                member_property_since(kind, property).is_some()
                    && member_property_exists(line, kind, property)
            })
            .map(|(key, _)| *key),
    );
    Some(slots)
}

/// The form slots of `kind` a later line than `line` adds, with the line
/// each exists from.
pub fn later_form_slots(
    kind: &str,
    line: Option<PlatformLine>,
) -> Vec<(&'static str, &'static str, PlatformLine)> {
    FORM_SLOTS
        .iter()
        .filter_map(|(key, property)| {
            let since = member_property_since(kind, property)?;
            (!member_property_exists(line, kind, property)).then_some((*key, *property, since))
        })
        .collect()
}

/// The `form.set` contract for the owner kind, or for any owner.
pub fn form_set(kind: Option<&str>) -> OperationContract {
    form_set_in(kind, None)
}

/// The `form.set` contract for the owner kind in a set of platform `line`:
/// it offers the slots of that line and names those a later line adds.
pub fn form_set_in(kind: Option<&str>, line: Option<PlatformLine>) -> OperationContract {
    let at = || ("at", text(true));
    let slot = json!({"type":"string",
        "description":"A form name of this owner; an empty string clears the slot, as an export with no such form writes it."});
    let keys = kind
        .and_then(|kind| form_slots_in(kind, line))
        .unwrap_or_else(|| FORM_SLOTS.iter().map(|(key, _)| *key).collect());
    let mut values = object(
        &keys
            .iter()
            .map(|key| {
                let mut field=slot.clone();
                if kind == Some("Configuration") {
                    field["description"]=json!("The name or logical address of a common form of this source set (`<set>:CommonForm.Name`, `CommonForm.Name` or `Name`); an empty string clears the slot.");
                } else if kind.is_some_and(|kind| crate::default_forms::common_form_slot(kind, FORM_SLOTS.iter().find(|(name,_)|name == key).map_or("",|(_,property)|*property))) {
                    field["description"]=json!("A form name or logical address of this owner, or the logical address of a compatible Managed CommonForm in the same source set. An empty string clears the slot. Report CommonForm requires a generic ReportObject main attribute and matching Main/Settings/Variant purpose (an absent ReportFormType means Main); Constant requires ConstantsSet.");
                }
                (*key,field)
            })
            .collect::<Vec<_>>(),
        &[],
    );
    values["minProperties"] = json!(1);
    if let Some(kind) = kind {
        let later = later_form_slots(kind, line);
        if !later.is_empty() {
            let format = unica_metadata::descriptor_operations::line_format;
            values["x-unica-later-lines"] = json!({
                "line": line.map(|line| line.to_string()),
                "format": line.map(format),
                "items": later.iter().map(|(_, property, since)| json!({
                    "property": property, "since": since.to_string(), "format": format(*since),
                })).collect::<Vec<_>>(),
            });
        }
    }
    let mut example = serde_json::Map::new();
    example.insert(keys[0].to_string(), json!("Sample"));
    OperationContract {
        schema: object(&[at(), ("values", values)], &["values"]),
        target: "The form owner: <source-set>:<Kind>.<Name>, or the configuration root <source-set>:Configuration.",
        effect: "Point the owner's default and auxiliary form slots at the named forms, or clear a slot with an empty string. Unlisted slots stay. Only the slots of the owner's kind are accepted. Report defaultForm/defaultSettingsForm/defaultVariantForm and Constant defaultForm also accept the logical address of a compatible Managed CommonForm in the same source set. The slots of the configuration root name common forms of the set.",
        notes: "Properties of a form itself (title, size, behaviour) are written by props.set at the form address.",
        example_args: json!({"values": example}),
        help: FORM_HELP,
        format_validators: &[],
    }
}

fn form_add_schema(purposes: &[&str]) -> Value {
    object(
        &[
            ("at", text(true)),
            (
                "items",
                json!({"type":"array","minItems":1,"items":object(&[
        ("name",json!({"type":"string","pattern":r"\S","description":"New form name, unused by the owner."})),
        ("type",json!({"type":"string","default":"ObjectForm","enum":purposes})),
    ], &["name"])}),
            ),
        ],
        &["items"],
    )
}

pub(crate) fn external_form_add() -> OperationContract {
    OperationContract {
        schema: form_add_schema(&["ObjectForm"]),
        target: "A named ExternalDataProcessor or ExternalReport in a Designer 2.20 source set.",
        effect: "Add and register a managed form. If DefaultForm is empty, point it at the first new form.",
        notes: "Create an empty owner with external.create first when needed. Read and check the form at its address after publication.",
        example_args: json!({"items":[{"name":"Sample","type":"ObjectForm"}]}),
        help: FORM_HELP,
        format_validators: &[],
    }
}

pub fn form(operation: FormOperation) -> OperationContract {
    let at = || ("at", text(true));
    let (schema, target, effect, notes, example_args) = match operation {
        FormOperation::Add => (
            form_add_schema(&["ObjectForm", "ListForm", "ChoiceForm", "RecordForm", "RecordSetForm",
                "SettingsForm", "FolderForm", "Generic"]),
            "The form owner: <source-set>:<Kind>.<Name>. Read its Form branch before choosing a new name.",
            "Create an empty form with its descriptor, Form.xml and module, register it in the owner and fill the owner's empty default slot of its purpose. ListForm, ChoiceForm and RecordForm/RecordSetForm have their own purpose; ObjectForm, SettingsForm, FolderForm and Generic all create an object-purpose form and fill DefaultObjectForm (DefaultForm for a report or data processor): point other slots with form.set.",
            "Fill the new form with item.add, attribute.add and event.bind at its address after the plan is executed; within one apply call a later operation may already address it.",
            json!({"items":[{"name":"Sample","type":"ObjectForm"}]}),
        ),
        FormOperation::Set => return form_set(None),
        FormOperation::Remove => (
            object(&[at()], &[]),
            "The existing form: <source-set>:<Kind>.<Name>.Form.<Form>.",
            "Remove the form with its files and clear owner slots that pointed at it.",
            "The form is named by its address; the operation takes no other arguments.",
            json!({}),
        ),
        FormOperation::ItemAdd => (
            object(&[at(), ("items", json!({"type":"array","minItems":1,"items":element_item_schema(&[])}))], &["items"]),
            "The form <source-set>:<Kind>.<Name>.Form.<Form> or its container item ….Item.<Group>[.Item.<Nested>…] (group, pages, page, table, command bar).",
            "Add each listed element, without nested content, at the end of the addressed container or after its sibling `after`. Identifiers and companion items (ContextMenu, ExtendedTooltip, table additions) are written by the operation.",
            "Each item is one element; its keys depend on its type. A nested element is added by a separate item.add at the address of its container; a handler is bound with event.bind at ….Item.<Element>.Event.<Event>. children, columns, elements, commandBar, autoCmdBar, autoCommandBar, contextMenu, extendedTooltip, html, on and handlers are refused. A command bar takes only buttons. An existing ColumnGroup takes only InputField, LabelField, CheckBox, HTMLDocumentField or TextDocumentField. Cross-field rules are checked by the planner: dynamic-list keys of a table need _dynList: true; a button takes one of command, commandName, stdCommand.",
            json!({"items":[{"name":"Sample","type":"InputField"}]}),
        ),
        FormOperation::ItemRemove => (
            object(&[at()], &[]),
            "The existing item: <source-set>:<Kind>.<Name>.Form.<Form>.Item.<Element>[.Item.<Nested>…].",
            "Remove the item with its nested items and companions.",
            "The item is named by its address; the operation takes no other arguments.",
            json!({}),
        ),
        FormOperation::AttributeRemove => (
            object(&[at()], &[]),
            "The existing form attribute: <source-set>:<Kind>.<Name>.Form.<Form>.Attribute.<Attribute>.",
            "Remove the named unused top-level form attribute after checking supported XML references and validating the form.",
            "No arguments. Main and inherited attributes are protected. Remove BSL uses beforehand; the operation checks XML bindings, report attribute slots and typed conditional-appearance field references, not all BSL uses. An opaque binding prevents proving safe removal and is refused.",
            json!({}),
        ),
        FormOperation::EventBind => (
            object(&[at(), ("values", object(&[
                ("handler",json!({"type":"string","pattern":r"\S","description":"Handler procedure in the form module."})),
                ("callType",json!({"type":"string","enum":FormCallType::ALL.map(FormCallType::as_str),
                    "description":"Only in an extension form."})),
            ], &["handler"]))], &["values"]),
            "An event of the form or its item: <source-set>:<Kind>.<Name>.Form.<Form>[.Item.<Element>…].Event.<Event>, as view lists it.",
            "Bind the handler to the addressed event. The module procedure is not written; event.implement writes both.",
            "The event and its item are named by the address.",
            json!({"values":{"handler":"Sample"}}),
        ),
        FormOperation::PropsSet => return form_props_set(),
        FormOperation::ItemMove => return form_move(),
        FormOperation::AttributeAdd => return form_attribute_add(),
        FormOperation::AttributeSet => return OperationContract {
            schema: object(&[("at", text(true)), ("values", object(&[("type", text(true))], &["type"]))], &["values"]),
            target: "An existing managed form attribute: <set>:<Kind>.<Name>.Form.<Form>.Attribute.<Attribute>.",
            effect: "Replace the attribute type in Form.xml and preserve its ID, settings and bindings.",
            notes: "Use the form type grammar from attribute.add. An unsupported or damaged existing type is refused. Changing the type of an attribute with data columns is refused. Preview the change and execute its token.",
            example_args: json!({"values":{"type":"DocumentRef"}}),
            help: FORM_HELP,
            format_validators: &[],
        },
        FormOperation::ColumnAdd => return form_column_add(),
        FormOperation::CommandAdd => return form_command_add(),
    };
    OperationContract {
        schema,
        target,
        effect,
        notes,
        example_args,
        help: FORM_HELP,
        format_validators: FORM_FORMAT_VALIDATORS,
    }
}

/// `props.set` at a form: the root properties of its `Form.xml` (#1984).
pub fn form_column_type_set() -> OperationContract {
    OperationContract {
        schema: object(&[("at", text(true)), ("values", object(&[("type", text(true))], &["type"]))], &["values"]),
        target: "An existing data column of a ValueTable form attribute: <set>:<Kind>.<Name>.Form.<Form>.Attribute.<Attribute>.Column.<Column>.",
        effect: "Replace only the column type. Preserve its name, ID, other settings, other columns and form bindings.",
        notes: "type is the complete type composition in the form DSL shown by view. To add a type, retain the existing alternatives and join the new one with |. DefinedType stays a TypeSet reference; its definition is not changed. Unsupported or damaged source types are refused. Preview writes nothing; execute the saved token.",
        example_args: json!({"values":{"type":"DefinedType.Existing | CatalogRef.Additional"}}),
        help: FORM_HELP,
        format_validators: &[],
    }
}

pub fn form_props_set() -> OperationContract {
    use crate::root_properties::{writable_root_properties, RootValue};
    let mut values = Map::new();
    values.insert("Title".to_string(), nstr());
    for property in writable_root_properties() {
        let schema = match property.value {
            RootValue::Flag => json!({"type":"boolean"}),
            RootValue::Size => json!({"type":"integer","minimum":0,"maximum":u32::MAX}),
            RootValue::Choice(choices) => json!({"type":"string","enum":choices}),
            RootValue::Reference => continue,
        };
        values.insert(property.name.to_string(), schema);
    }
    let values = json!({"type":"object","additionalProperties":false,"minProperties":1,
        "properties":values});
    OperationContract {
        schema: object(&[("at", text(true)), ("values", values)], &["values"]),
        target: "The form itself: <source-set>:<Kind>.<Name>.Form.<Form>.",
        effect: "Set the supplied root properties of the form, in the order 1C writes them. A value equal to the platform default is not written, as 1C does not export it. Other properties and the form content stay.",
        notes: "Names are the ones view shows for the form. AutoTitle is not changed with Title: set AutoTitle false to show only the title. AutoTime, UsePostingMode and RepostOnWrite belong to a document form, UseForFoldersAndItems to a catalog form, report properties to a report form; on another form they are refused. ReportResult, DetailsData, VariantAppearance, CustomSettingsFolder, SettingsStorage and GroupList are not written by this operation.",
        example_args: json!({"values":{"Title":"en = 'Products'","AutoTitle":false,"Width":60}}),
        help: FORM_HELP,
        format_validators: FORM_FORMAT_VALIDATORS,
    }
}

pub fn form_column_add() -> OperationContract {
    OperationContract {
        schema: object(&[("at", text(true)), ("items", json!({"type":"array","minItems":1,"items":column_item_schema()}))], &["items"]),
        target: "The existing ValueTable attribute: <set>:<Kind>.<Name>.Form.<Form>.Attribute.<Attribute>. Read its Column branch before choosing new names.",
        effect: "Append the listed data columns, preserving existing columns, attribute identity and form bindings. The operation assigns new column IDs.",
        notes: "Each name must be unused in the addressed attribute. type uses the form type DSL; title is optional NStr. The attribute must be a ValueTable. Visual elements are added separately with item.add. Preview writes nothing; execute the saved token and read the new columns.",
        example_args: json!({"items":[{"name":"Additional","type":"String"}]}),
        help: FORM_HELP,
        format_validators: FORM_FORMAT_VALIDATORS,
    }
}

pub fn form_attribute_add() -> OperationContract {
    let (schema, target, effect, notes, example_args) = (
        object(&[("at", text(true)), ("items", json!({"type":"array","minItems":1,"items":attribute_item_schema()}))], &["items"]),
        "The form itself: <source-set>:<Kind>.<Name>.Form.<Form>. Read its Attribute branch before choosing names.",
        "Add form attributes with the listed properties.",
        "View, edit, functional options, use-always fields, save, value type, dynamic-list settings and role-specific visibility are not written by this operation and are refused.",
        json!({"items":[{"name":"Sample","type":"String"}]}),
    );
    OperationContract {
        schema,
        target,
        effect,
        notes,
        example_args,
        help: FORM_HELP,
        format_validators: FORM_FORMAT_VALIDATORS,
    }
}

pub fn form_command_add() -> OperationContract {
    let (schema, target, effect, notes, example_args) = (
        object(
            &[
                ("at", text(true)),
                (
                    "items",
                    json!({"type":"array","minItems":1,"items":object(&[
                        ("name",json!({"type":"string","pattern":r"\S",
                            "description":"New command name, unused in the form."})),
                        ("title", nstr()),
                        ("tooltip", nstr()),
                        ("action",json!({"type":"string","pattern":r"\S",
                            "description":"Handler procedure in the form module; defaults to the command name."})),
                        ("shortcut",json!({"type":"string","pattern":r"\S",
                            "description":"Keyboard shortcut as the platform writes it, e.g. F5."})),
                        ("picture",json!({"type":"string","pattern":r"^(StdPicture|CommonPicture)\.[^.\s]+$",
                            "description":"Picture reference StdPicture.<Name> or CommonPicture.<Name>; written with LoadTransparent=true."})),
                        ("representation",json!({"type":"string","enum":["Auto","Text","Picture","TextPicture"],
                            "description":"Command DefaultRepresentation; the button set (PictureAndText, None, Compact) is not valid for a command."})),
                    ], &["name"])}),
                ),
            ],
            &["items"],
        ),
        "The form itself: <source-set>:<Kind>.<Name>.Form.<Form>. Read its Command branch before choosing names.",
        "Add form commands with the listed properties, written in the platform's FormCommand order. Place a button bound to the command with item.add.",
        "A property outside this schema is refused before any write; use, functionalOptions, currentRowUse, modifiesSavedData and the associated table are not written by this operation.",
        json!({"items":[{"name":"Refresh","title":"en = 'Refresh'","tooltip":"en = 'Refresh the list'","shortcut":"F5","picture":"StdPicture.Refresh","representation":"TextPicture"}]}),
    );
    OperationContract {
        schema,
        target,
        effect,
        notes,
        example_args,
        help: FORM_HELP,
        format_validators: FORM_FORMAT_VALIDATORS,
    }
}

/// Контракт `item.add` на командной панели: она принимает только
/// кнопки, и контракт узла публикует один вид.
pub fn form_item_add_in_command_bar() -> OperationContract {
    let mut contract = form(FormOperation::ItemAdd);
    contract.schema["properties"]["items"]["items"] = element_item_schema(&["Button"]);
    contract.target = "A command bar: the form's ….Item.<Form>КоманднаяПанель, a table's ….Item.<Table>.Item.<Table>КоманднаяПанель, or a CommandBar item.";
    contract.example_args =
        json!({"items":[{"name":"Sample","type":"Button","stdCommand":"Close"}]});
    contract
}

pub fn form_move() -> OperationContract {
    OperationContract {
        schema: object(&[("at", text(true)), ("values", object(&[("into", json!({"anyOf":[text(true), {"type":"null"}]})), ("after", text(true))], &["into"]))], &["values"]),
        target: "The existing Item at its full current path: Owner.Name.Form.F.Item.A[.Item.B…]. The address alone selects the source.",
        effect: "Move an existing XML subtree, preserving IDs, properties, events and contained companions. Incompatible placements are refused without conversion.",
        notes: "Names are exact. into is required: use a container name, or null for the form root. Omit after for the end. after must be a direct child of the destination and cannot name the source. Exact placement is a no-op. A failure publishes nothing.",
        example_args: json!({"values":{"into":"Destination"}}),
        help: "skills/form-edit/SKILL.md",
        format_validators: &[],
    }
}

#[cfg(test)]
mod tests {
    /// rule: INV.SOURCE.PROFILE-CAPABILITIES
    #[test]
    fn a_report_is_offered_its_auxiliary_variant_form_in_the_lines_that_have_it() {
        use unica_source_contract::format_identity::PlatformLine;
        let values = |line| {
            super::form_set_in(Some("Report"), Some(line)).schema["properties"]["values"].clone()
        };
        let old = values(PlatformLine::new(8, 3, 27));
        assert!(old["properties"].get("auxiliaryVariantForm").is_none());
        assert_eq!(
            old["x-unica-later-lines"]["items"],
            serde_json::json!([{"property":"AuxiliaryVariantForm","since":"8.5.1","format":"2.21"}])
        );
        for line in [PlatformLine::new(8, 5, 1), PlatformLine::new(8, 5, 4)] {
            let new = values(line);
            assert!(
                new["properties"].get("auxiliaryVariantForm").is_some(),
                "{line}"
            );
            assert!(new.get("x-unica-later-lines").is_none(), "{line}");
        }
        // Another kind has no such slot in any line.
        let catalog = super::form_set_in(Some("Catalog"), Some(PlatformLine::new(8, 5, 4)));
        assert!(catalog.schema["properties"]["values"]["properties"]
            .get("auxiliaryVariantForm")
            .is_none());
    }

    /// `can` of the configuration root offers its ten default forms, and the
    /// eight auxiliary ones in the lines that have them.
    /// rule: INV.SOURCE.PROFILE-CAPABILITIES
    #[test]
    fn a_configuration_root_is_offered_its_form_slots_by_line() {
        use unica_source_contract::format_identity::PlatformLine;
        let values = |line| {
            super::form_set_in(Some("Configuration"), Some(line)).schema["properties"]["values"]
                .clone()
        };
        let old = values(PlatformLine::new(8, 3, 27));
        assert_eq!(old["properties"].as_object().unwrap().len(), 10);
        assert_eq!(
            old["x-unica-later-lines"]["items"]
                .as_array()
                .unwrap()
                .len(),
            8
        );
        assert!(old["properties"]["defaultSearchForm"]["description"]
            .as_str()
            .unwrap()
            .contains("common form"));
        let new = values(PlatformLine::new(8, 5, 1));
        assert_eq!(new["properties"].as_object().unwrap().len(), 18);
        assert!(new.get("x-unica-later-lines").is_none());
        // An object owner has none of the root slots.
        let catalog = super::form_set_in(Some("Catalog"), Some(PlatformLine::new(8, 5, 4)));
        assert!(catalog.schema["properties"]["values"]["properties"]
            .get("defaultSearchForm")
            .is_none());
    }

    use super::*;

    #[test]
    fn every_element_kind_lists_the_common_flags_once() {
        for kind in FORM_ELEMENT_KINDS {
            for flag in COMMON_FLAGS {
                assert_eq!(
                    kind.key_names().filter(|key| *key == flag).count(),
                    1,
                    "{} {flag}",
                    kind.kind
                );
            }
        }
    }

    /// Ключ, которого писатель вида не пишет, отказывает по точному пути,
    /// а не по общему «ни одна альтернатива не подошла».
    #[test]
    fn item_add_refuses_a_key_of_another_kind_at_its_exact_path() {
        let contract = form(FormOperation::ItemAdd);
        for (item, path) in [
            (
                json!({"name":"A","type":"InputField","backColor":"web:Red"}),
                "args.items[0].backColor",
            ),
            (json!({"name":"A","font":"Normal"}), "args.items[0].font"),
            (
                json!({"name":"A","type":"Group","backColor":"web:Red"}),
                "args.items[0].backColor",
            ),
            (
                json!({"name":"A","type":"Table","title":"T"}),
                "args.items[0].title",
            ),
            (
                json!({"name":"A","type":"Spreadsheet"}),
                "args.items[0].type",
            ),
            (
                json!({"name":"A","userVisible":{"common":false}}),
                "args.items[0].userVisible",
            ),
            (
                json!({"name":"A","titleLocation":"top"}),
                "args.items[0].titleLocation",
            ),
            (
                json!({"name":"A","title":{"ru":"A"}}),
                "args.items[0].title",
            ),
            (
                json!({"name":"A","horizontalStretch":false}),
                "args.items[0].horizontalStretch",
            ),
            (
                json!({"name":"A","type":"CommandBar","autofill":false}),
                "args.items[0].autofill",
            ),
        ] {
            let error = contract
                .normalize(&json!({"items":[item.clone()]}), "args")
                .unwrap_err();
            assert_eq!(error.path, path, "{item}");
        }
        for item in [
            json!({"name":"A"}),
            json!({"name":"A","type":"Button","backColor":"web:Red","font":{"bold":true}}),
            json!({"name":"A","type":"Label","title":{"text":"en = 'A'","formatted":true}}),
            json!({"name":"A","type":"Table","_dynList":true,"autoRefresh":true}),
        ] {
            assert!(
                contract
                    .normalize(&json!({"items":[item.clone()]}), "args")
                    .is_ok(),
                "{item}"
            );
        }
    }

    #[test]
    fn text_document_field_requires_a_binding_path_in_the_closed_contract() {
        let contract = form(FormOperation::ItemAdd);
        let valid = json!({"name":"Protocol","type":"TextDocumentField","path":"ProtocolValue"});
        assert!(contract
            .normalize(&json!({"items":[valid]}), "args")
            .is_ok());
        for item in [
            json!({"name":"Protocol","type":"TextDocumentField"}),
            json!({"name":"Protocol","type":"TextDocumentField","path":""}),
        ] {
            let error = contract
                .normalize(&json!({"items":[item]}), "args")
                .unwrap_err();
            assert_eq!(error.path, "args.items[0].path");
        }
    }

    /// The contract at an owner offers exactly that kind's form slots
    /// and takes an empty string to clear one.
    #[test]
    fn form_set_contract_is_narrowed_to_the_owner_kind() {
        let catalog = form_set(Some("Catalog"));
        let keys = catalog.schema["properties"]["values"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        assert!(keys.contains("auxiliaryFolderForm"));
        assert!(keys.contains("auxiliaryFolderChoiceForm"));
        for absent in [
            "defaultRecordForm",
            "defaultSaveForm",
            "defaultVariantForm",
            "defaultSettingsForm",
        ] {
            assert!(!keys.contains(absent), "{absent}");
        }
        assert!(catalog
            .normalize(&json!({"values":{"defaultFolderForm":""}}), "args")
            .is_ok());
        assert!(catalog
            .normalize(&json!({"values":{"defaultRecordForm":"Sample"}}), "args")
            .is_err());
        for kind in [
            "Catalog",
            "Document",
            "InformationRegister",
            "Report",
            "SettingsStorage",
            "Constant",
        ] {
            let contract = form_set(Some(kind));
            assert!(
                contract.normalize(&contract.example_args, "args").is_ok(),
                "{kind}"
            );
        }
        let generic = form_set(None);
        assert_eq!(
            generic.schema["properties"]["values"]["properties"]
                .as_object()
                .unwrap()
                .len(),
            FORM_SLOTS.len()
        );
    }

    #[test]
    fn form_contracts_accept_their_examples() {
        for op in [
            FormOperation::Add,
            FormOperation::Set,
            FormOperation::Remove,
            FormOperation::ItemAdd,
            FormOperation::ItemRemove,
            FormOperation::ItemMove,
            FormOperation::AttributeAdd,
            FormOperation::AttributeSet,
            FormOperation::AttributeRemove,
            FormOperation::CommandAdd,
            FormOperation::EventBind,
        ] {
            let contract = form(op);
            assert!(
                contract.normalize(&contract.example_args, "args").is_ok(),
                "{op:?}"
            );
        }
    }

    #[test]
    fn form_attribute_add_refuses_properties_it_does_not_write() {
        let contract = crate::operations::FormOperation::AttributeAdd.contract();
        for key in [
            "view",
            "edit",
            "functionalOptions",
            "useAlways",
            "save",
            "fillCheck",
            "valueType",
            "chart",
            "planner",
            "additionalColumns",
        ] {
            let error = contract
                .normalize(
                    &json!({"items":[{"name":"A","type":"String",key:true}]}),
                    "args",
                )
                .unwrap_err();
            assert_eq!(error.path, format!("args.items[0].{key}"));
        }
        assert!(contract
            .normalize(
                &json!({"items":[{"name":"A","fillChecking":"DontCheck"}]}),
                "args"
            )
            .is_err());
        assert!(contract
            .normalize(
                &json!({"items":[{"name":"A","type":"String","fillChecking":"ShowError"}]}),
                "args"
            )
            .is_ok());
    }

    #[test]
    fn form_attribute_add_describes_the_runtime_filter_and_refuses_extra_keys() {
        let contract = crate::operations::FormOperation::AttributeAdd.contract();
        let mut input = json!({"items":[{
            "name":"Rows",
            "type":"DynamicList",
            "settings":{
                "mainTable":"Catalog.Relations",
                "filter":[{"field":"Owner","value":{"kind":"runtime"}}]
            }
        }]});
        assert!(contract.normalize(&input, "args").is_ok());

        input["items"][0]["settings"]["filter"][0]["value"]["text"] = json!("<arbitrary/>");
        let error = contract.normalize(&input, "args").unwrap_err();
        assert_eq!(error.path, "args.items[0].settings.filter[0].value.text");
    }
}
