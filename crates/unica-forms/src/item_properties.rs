//! Closed properties read from concrete logform element types.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy)]
pub enum PropertyForm {
    Flag,
    Integer,
    Text,
    Localized,
    Enum(&'static [&'static str]),
    ContractEnum(&'static str, &'static str),
    Color,
    NilOnly,
    Bound,
    TypeDescription,
    ChoiceList,
    ChoiceLinks,
    ChoiceParameters,
    Picture,
    Font,
    Period,
    RoleFlag,
}

use PropertyForm::*;

pub struct PropertySpec {
    pub name: &'static str,
    pub elements: &'static [&'static str],
    pub form: PropertyForm,
}

const fn spec(
    name: &'static str,
    elements: &'static [&'static str],
    form: PropertyForm,
) -> PropertySpec {
    PropertySpec {
        name,
        elements,
        form,
    }
}

/// Read profile from concrete form XML observations and the form specification.
/// Title, InputHint and ToolTip use the existing localized property path.
/// UsualGroup.Group is already exposed in the tree tag.
pub const PROFILE: &[PropertySpec] = &[
    spec("AllowGettingCurrentRowURL", &["Table"], Flag),
    spec("AllowRootChoice", &["Table"], Flag),
    spec("AutoAddIncomplete", &["Table"], Flag),
    spec("AutoInsertNewRow", &["Table"], Flag),
    spec("AutoMarkIncomplete", &["InputField", "Table"], Flag),
    spec(
        "AutoMaxHeight",
        &[
            "LabelDecoration",
            "LabelField",
            "PictureDecoration",
            "TextDocumentField",
        ],
        Flag,
    ),
    spec(
        "AutoMaxWidth",
        &[
            "InputField",
            "LabelDecoration",
            "LabelField",
            "PictureDecoration",
            "TextDocumentField",
        ],
        Flag,
    ),
    spec("AutoRefresh", &["Table"], Flag),
    spec("AutoRefreshPeriod", &["Table"], Integer),
    spec("Autofill", &["AutoCommandBar", "CommandBar", "Table"], Flag),
    spec("AvailableTypes", &["InputField"], TypeDescription),
    spec("BackColor", &["InputField", "UsualGroup"], Color),
    spec("BorderColor", &["HTMLDocumentField", "InputField"], Color),
    spec(
        "CheckBoxType",
        &["CheckBoxField"],
        ContractEnum("", "checkBoxType"),
    ),
    spec(
        "ChildItemsWidth",
        &["Page", "UsualGroup"],
        Enum(&[
            "Auto",
            "Equal",
            "LeftWide",
            "LeftWidest",
            "LeftNarrow",
            "LeftNarrowest",
        ]),
    ),
    spec("ChoiceButton", &["InputField"], Flag),
    spec(
        "ChoiceButtonRepresentation",
        &["InputField"],
        Enum(&[
            "ShowInInputField",
            "ShowInDropList",
            "ShowInDropListAndInInputField",
        ]),
    ),
    spec(
        "ChoiceFoldersAndItems",
        &["InputField", "Table"],
        ContractEnum("", "choiceFoldersAndItems"),
    ),
    spec(
        "ChoiceHistoryOnInput",
        &["InputField"],
        Enum(&["Auto", "DontUse"]),
    ),
    spec(
        "ChoiceList",
        &["InputField", "RadioButtonField"],
        ChoiceList,
    ),
    spec("ChoiceListButton", &["InputField"], Flag),
    spec("ChoiceParameterLinks", &["InputField"], ChoiceLinks),
    spec("ChoiceParameters", &["InputField"], ChoiceParameters),
    spec("ChooseType", &["InputField"], Flag),
    spec("ClearButton", &["InputField"], Flag),
    spec("ColumnsCount", &["RadioButtonField"], Integer),
    spec(
        "CommandBarLocation",
        &["Table"],
        ContractEnum("", "commandBarLocation"),
    ),
    spec("CommandSource", &["ButtonGroup"], Text),
    spec("DefaultButton", &["Button"], Flag),
    spec("DropListButton", &["InputField"], Flag),
    spec("DropListWidth", &["InputField"], Integer),
    spec("EditFormat", &["InputField"], Localized),
    spec(
        "EditMode",
        &["CheckBoxField", "InputField", "LabelField", "PictureField"],
        Enum(&["EnterOnInput", "Directly"]),
    ),
    spec(
        "EditTextUpdate",
        &["InputField"],
        Enum(&["Always", "OnValueChange", "DontUse"]),
    ),
    spec(
        "EnableContentChange",
        &["ButtonGroup", "Pages", "UsualGroup"],
        Flag,
    ),
    spec("ExtendedEdit", &["InputField"], Flag),
    spec(
        "FileDragMode",
        &["PictureDecoration", "PictureField", "Table"],
        Enum(&["AsFile", "AsPicture"]),
    ),
    spec("FooterDataPath", &["InputField"], Text),
    spec("FooterFont", &["InputField"], Font),
    spec(
        "FooterHorizontalAlign",
        &["InputField", "LabelField"],
        Enum(&["Left", "Right", "Center"]),
    ),
    spec(
        "Format",
        &["CheckBoxField", "InputField", "LabelField"],
        Localized,
    ),
    spec(
        "GroupHorizontalAlign",
        &["LabelDecoration", "Pages", "UsualGroup"],
        Enum(&["Auto", "Left", "Center", "Right"]),
    ),
    spec(
        "GroupVerticalAlign",
        &["PictureDecoration", "UsualGroup"],
        Enum(&["Auto", "Top", "Center", "Bottom"]),
    ),
    spec("HeaderPicture", &["PictureField"], Picture),
    spec(
        "Height",
        &[
            "Button",
            "InputField",
            "LabelDecoration",
            "PictureDecoration",
        ],
        Integer,
    ),
    spec("HeightInTableRows", &["Table"], Integer),
    spec("Hiperlink", &["LabelField"], Flag),
    spec(
        "HorizontalAlign",
        &[
            "AutoCommandBar",
            "InputField",
            "LabelDecoration",
            "LabelField",
            "Page",
            "UsualGroup",
        ],
        ContractEnum("", "horizontalAlign"),
    ),
    spec(
        "HorizontalSpacing",
        &["UsualGroup"],
        Enum(&["Auto", "None", "Half", "Single", "OneAndHalf", "Double"]),
    ),
    spec(
        "HorizontalStretch",
        &[
            "InputField",
            "LabelDecoration",
            "LabelField",
            "Page",
            "PictureField",
            "UsualGroup",
        ],
        Flag,
    ),
    spec("Hyperlink", &["LabelDecoration", "PictureDecoration"], Flag),
    spec("ListChoiceMode", &["InputField"], Flag),
    spec(
        "LocationInCommandBar",
        &["Button"],
        ContractEnum("", "locationInCommandBar"),
    ),
    spec("MarkNegatives", &["InputField"], Flag),
    spec("MaxHeight", &["LabelField", "PictureDecoration"], Integer),
    spec("MaxValue", &["InputField"], Bound),
    spec(
        "MaxWidth",
        &[
            "InputField",
            "LabelDecoration",
            "LabelField",
            "PictureDecoration",
        ],
        Integer,
    ),
    spec("MinValue", &["InputField"], Bound),
    spec("MultiLine", &["InputField"], Flag),
    spec("OpenButton", &["InputField"], Flag),
    spec(
        "PagesRepresentation",
        &["Pages"],
        ContractEnum("", "pagesRepresentation"),
    ),
    spec("Period", &["Table"], Period),
    spec("Picture", &["PictureDecoration", "Popup"], Picture),
    spec("QuickChoice", &["InputField"], Flag),
    spec(
        "RadioButtonType",
        &["RadioButtonField"],
        Enum(&["Auto", "Tumbler", "RadioButton"]),
    ),
    spec("RestoreCurrentRow", &["Table"], Flag),
    spec("RowFilter", &["Table"], NilOnly),
    spec("RowPictureDataPath", &["Table"], Text),
    spec(
        "ShowInHeader",
        &["CheckBoxField", "ColumnGroup", "InputField"],
        Flag,
    ),
    spec("ShowRoot", &["Table"], Flag),
    spec("ShowTitle", &["ColumnGroup", "UsualGroup"], Flag),
    spec(
        "SkipOnInput",
        &["Button", "HTMLDocumentField", "InputField", "Table"],
        Flag,
    ),
    spec("SpinButton", &["InputField"], Flag),
    spec("TextColor", &["LabelDecoration", "LabelField"], Color),
    spec("TextEdit", &["InputField"], Flag),
    spec("TitleDataPath", &["Page", "UsualGroup"], Text),
    spec("TitleHeight", &["InputField"], Integer),
    spec(
        "TitleLocation",
        &[
            "CheckBoxField",
            "HTMLDocumentField",
            "InputField",
            "LabelField",
            "PictureField",
            "RadioButtonField",
            "SpreadSheetDocumentField",
            "TextDocumentField",
        ],
        ContractEnum("", "titleLocation"),
    ),
    spec(
        "ToolTipRepresentation",
        &[
            "Button",
            "CheckBoxField",
            "HTMLDocumentField",
            "InputField",
            "LabelDecoration",
            "LabelField",
            "TextDocumentField",
            "UsualGroup",
        ],
        ContractEnum("", "tooltipRepresentation"),
    ),
    spec("TopLevelParent", &["Table"], NilOnly),
    spec(
        "Type",
        &["Button"],
        Enum(&[
            "UsualButton",
            "CommandBarButton",
            "Hyperlink",
            "CommandBarHyperlink",
        ]),
    ),
    spec("TypeDomainEnabled", &["InputField"], Flag),
    spec("United", &["UsualGroup"], Flag),
    spec(
        "UpdateOnDataChange",
        &["Table"],
        ContractEnum("", "updateOnDataChange"),
    ),
    spec("UseAlternationRowColor", &["Table"], Flag),
    spec("UserSettingsGroup", &["Table"], Text),
    spec(
        "UserVisible",
        &["CheckBoxField", "ColumnGroup", "InputField", "LabelField"],
        RoleFlag,
    ),
    spec("ValuesPicture", &["PictureField"], Picture),
    spec(
        "VerticalAlign",
        &["LabelDecoration", "Page", "UsualGroup"],
        Enum(&["Auto", "Top", "Center", "Bottom"]),
    ),
    spec("VerticalLines", &["Table"], Flag),
    spec(
        "VerticalStretch",
        &["InputField", "Page", "UsualGroup"],
        Flag,
    ),
    spec("WarningOnEdit", &["CheckBoxField"], Localized),
    spec(
        "WarningOnEditRepresentation",
        &["CheckBoxField"],
        Enum(&["Show", "DontShow"]),
    ),
    spec(
        "Width",
        &[
            "InputField",
            "LabelDecoration",
            "LabelField",
            "Page",
            "PictureDecoration",
            "PictureField",
            "TextDocumentField",
            "UsualGroup",
        ],
        Integer,
    ),
    spec("Wrap", &["InputField"], Flag),
    spec(
        "Group",
        &["ColumnGroup"],
        Enum(&["Vertical", "Horizontal", "InCell"]),
    ),
    spec(
        "Group",
        &["Page"],
        Enum(&[
            "Vertical",
            "Horizontal",
            "HorizontalIfPossible",
            "AlwaysHorizontal",
            "AlwaysVertical",
        ]),
    ),
    spec(
        "Representation",
        &["Button"],
        ContractEnum("Button", "representation"),
    ),
    spec(
        "Representation",
        &["Table"],
        ContractEnum("Table", "representation"),
    ),
    spec(
        "Representation",
        &["UsualGroup"],
        ContractEnum("Group", "representation"),
    ),
    spec(
        "Representation",
        &["Popup"],
        ContractEnum("Button", "representation"),
    ),
];

pub fn property(element: &str, name: &str) -> Option<&'static PropertySpec> {
    PROFILE
        .iter()
        .find(|spec| spec.name == name && spec.elements.contains(&element))
}

impl PropertyForm {
    pub fn accepts(self, value: &ItemPropertyValue) -> bool {
        use ItemPropertyValue as V;
        match (self, value) {
            (Enum(values), V::Text(value)) => values.contains(&value.as_str()),
            (ContractEnum(kind, key), V::Text(value)) => {
                crate::contracts::form_element_enum(kind, key)
                    .is_some_and(|values| values.contains(&value.as_str()))
            }
            (Flag, V::Flag(_))
            | (Integer, V::Integer(_))
            | (Text | Localized | Color | TypeDescription, V::Text(_))
            | (Bound, V::Bound(TypedValue::Decimal(_) | TypedValue::String(_)))
            | (ChoiceList, V::ChoiceList(_))
            | (ChoiceLinks, V::ChoiceLinks(_))
            | (ChoiceParameters, V::ChoiceParameters(_))
            | (Picture, V::Picture(_))
            | (Font, V::Font(_))
            | (Period, V::Period(_))
            | (RoleFlag, V::RoleFlag(_)) => true,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "shape",
    content = "content",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum ItemPropertyValue {
    Flag(bool),
    Integer(u64),
    Text(String),
    Bound(TypedValue),
    ChoiceList(Vec<ChoiceListItem>),
    ChoiceLinks(Vec<ChoiceLink>),
    ChoiceParameters(Vec<ChoiceParameter>),
    Picture(ItemPicture),
    Font(ItemFont),
    Period(ItemPeriod),
    RoleFlag(ItemRoleFlag),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", deny_unknown_fields)]
pub enum TypedValue {
    #[serde(rename = "xs:string")]
    String(String),
    #[serde(rename = "xs:boolean")]
    Boolean(bool),
    #[serde(rename = "xs:decimal")]
    Decimal(String),
    #[serde(rename = "xs:dateTime")]
    DateTime(String),
    #[serde(rename = "xr:DesignTimeRef")]
    DesignTimeRef(String),
    #[serde(rename = "v8:FixedArray")]
    FixedArray(Vec<ChoiceValue>),
    #[serde(rename = "nil")]
    Nil,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChoiceValue {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presentation: Option<String>,
    pub value: TypedValue,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChoiceListItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presentation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_state: Option<u8>,
    pub value: ChoiceValue,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChoiceLink {
    pub name: String,
    pub data_paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_change: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChoiceParameter {
    pub name: String,
    pub value: Option<ChoiceValue>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ItemPicture {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_transparent: Option<bool>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ItemFont {
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub face_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bold: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub italic: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub underline: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strikeout: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ItemPeriod {
    pub variant: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ItemRoleFlag {
    pub common: bool,
    pub roles: Vec<ItemRoleOverride>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ItemRoleOverride {
    pub name: String,
    pub value: bool,
}
