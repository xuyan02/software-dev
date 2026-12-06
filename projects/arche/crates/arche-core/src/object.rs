use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::hash::{GitCommit, ObjectHash, SymbolHash};
use crate::source::{SourcePath, SourceSpan};

mod accessors;

#[path = "construct.rs"]
pub mod construct;
#[path = "io.rs"]
pub mod io;
#[path = "property.rs"]
pub mod property;
#[path = "repo.rs"]
pub mod repo;

pub(crate) const OBJECT_VERSION: u8 = 1;

/// Inline paragraph list: plain paragraphs, no topics or rich blocks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParagraphList {
    items: Vec<String>,
}

impl ParagraphList {
    pub fn new(items: Vec<String>) -> Self {
        Self { items }
    }

    pub fn items(&self) -> &[String] {
        &self.items
    }

    pub fn into_items(self) -> Vec<String> {
        self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

impl From<Vec<String>> for ParagraphList {
    fn from(items: Vec<String>) -> Self {
        Self { items }
    }
}

/// One titled section of an inline topic list. `image` keeps the optional
/// embedded visual mockup that older documents stored as a DocumentImage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Topic {
    title: String,
    body: ParagraphList,
    image: Option<ObjectHash>,
}

impl Topic {
    pub fn new(title: String, body: ParagraphList) -> Self {
        Self {
            title,
            body,
            image: None,
        }
    }

    pub fn with_image(title: String, body: ParagraphList, image: ObjectHash) -> Self {
        Self {
            title,
            body,
            image: Some(image),
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn body(&self) -> &ParagraphList {
        &self.body
    }

    pub fn image(&self) -> Option<ObjectHash> {
        self.image
    }

    pub fn into_parts(self) -> (String, ParagraphList) {
        (self.title, self.body)
    }
}

/// Inline topic list: each topic has a title and plain paragraphs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TopicList {
    items: Vec<Topic>,
}

impl TopicList {
    pub fn new(items: Vec<Topic>) -> Self {
        Self { items }
    }

    pub fn items(&self) -> &[Topic] {
        &self.items
    }

    pub fn into_items(self) -> Vec<Topic> {
        self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

impl From<Vec<Topic>> for TopicList {
    fn from(items: Vec<Topic>) -> Self {
        Self { items }
    }
}

/// Per-kind object format version. A new version is introduced whenever a
/// field changes representation; readers normalize every older version into
/// the current inline form.
pub(crate) fn object_version(kind: ObjectKind) -> u8 {
    match kind {
        ObjectKind::RequirementUser => 3,
        ObjectKind::RequirementModule => 2,
        ObjectKind::RequirementSystem => 3,
        ObjectKind::RequirementStory => 4,
        ObjectKind::RequirementFunction => 7,
        ObjectKind::Root => 2,
        ObjectKind::InteractionElement => 3,
        ObjectKind::Concept => 2,
        ObjectKind::TechnicalSystem
        | ObjectKind::TechnicalModule
        | ObjectKind::TechnicalClass
        | ObjectKind::TechnicalStruct
        | ObjectKind::TechnicalInterface
        | ObjectKind::TechnicalMethod
        | ObjectKind::TechnicalFunction
        | ObjectKind::TechnicalMixin => 2,
        _ => OBJECT_VERSION,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    TechnicalRoot,
    RequirementRoot,
    ConceptDirectory,
    TechnicalSystem,
    TechnicalModule,
    Root,
    ObjectList,
    DocumentText,
    DocumentList,
    DocumentParagraphList,
    DocumentTopic,
    DocumentCode,
    DocumentMermaid,
    DocumentHtml,
    DocumentImage,
    Concept,
    RequirementUser,
    RequirementStory,
    RequirementSystem,
    RequirementModule,
    RequirementFunction,
    TechnicalDirectory,
    TechnicalFile,
    TechnicalLayer,
    TechnicalNamespace,
    TechnicalClass,
    TechnicalStruct,
    TechnicalEnum,
    TechnicalInterface,
    TechnicalMethod,
    TechnicalFunction,
    TechnicalMixin,
    TechnicalPart,
    TechnicalVariable,
    TechnicalConstant,
    TechnicalMember,
    TechnicalProperty,
    TechnicalEnumValue,
    TechnicalArgument,
    TechnicalReturnValue,
    ProjectRoot,
    ProjectDocument,
    InteractionRoot,
    InteractionSystemRoot,
    InteractionFlowRoot,
    InteractionSystem,
    InteractionElement,
    InteractionFlow,
    InteractionFlowDirectory,
}

impl ObjectKind {
    pub fn tag(self) -> u8 {
        match self {
            Self::TechnicalRoot => 0,
            Self::RequirementRoot => 1,
            Self::ConceptDirectory => 2,
            Self::TechnicalSystem => 3,
            Self::TechnicalModule => 4,
            Self::Root => 5,
            Self::ObjectList => 6,
            Self::DocumentText => 7,
            Self::DocumentList => 8,
            Self::DocumentParagraphList => 9,
            Self::DocumentTopic => 10,
            Self::DocumentCode => 11,
            Self::DocumentMermaid => 12,
            Self::DocumentHtml => 13,
            Self::Concept => 14,
            Self::RequirementUser => 16,
            Self::RequirementStory => 17,
            Self::RequirementSystem => 18,
            Self::RequirementModule => 19,
            Self::RequirementFunction => 20,
            Self::TechnicalDirectory => 22,
            Self::TechnicalFile => 23,
            Self::TechnicalLayer => 24,
            Self::TechnicalNamespace => 25,
            Self::TechnicalClass => 26,
            Self::TechnicalStruct => 27,
            Self::TechnicalEnum => 28,
            Self::TechnicalInterface => 29,
            Self::TechnicalMethod => 30,
            Self::TechnicalFunction => 31,
            Self::TechnicalMixin => 32,
            Self::TechnicalPart => 33,
            Self::TechnicalVariable => 34,
            Self::TechnicalConstant => 35,
            Self::TechnicalMember => 36,
            Self::TechnicalProperty => 37,
            Self::TechnicalEnumValue => 38,
            Self::TechnicalArgument => 39,
            Self::TechnicalReturnValue => 40,
            Self::ProjectRoot => 41,
            Self::ProjectDocument => 42,
            Self::InteractionRoot => 43,
            Self::InteractionSystemRoot => 44,
            Self::InteractionFlowRoot => 45,
            Self::InteractionSystem => 46,
            Self::InteractionElement => 53,
            Self::InteractionFlow => 54,
            Self::InteractionFlowDirectory => 55,
            Self::DocumentImage => 56,
        }
    }

    pub fn from_tag(tag: u8) -> Result<Self> {
        Ok(match tag {
            0 => Self::TechnicalRoot,
            1 => Self::RequirementRoot,
            2 => Self::ConceptDirectory,
            3 => Self::TechnicalSystem,
            4 => Self::TechnicalModule,
            5 => Self::Root,
            6 => Self::ObjectList,
            7 => Self::DocumentText,
            8 => Self::DocumentList,
            9 => Self::DocumentParagraphList,
            10 => Self::DocumentTopic,
            11 => Self::DocumentCode,
            12 => Self::DocumentMermaid,
            13 => Self::DocumentHtml,
            14 => Self::Concept,
            16 => Self::RequirementUser,
            17 => Self::RequirementStory,
            18 => Self::RequirementSystem,
            19 => Self::RequirementModule,
            20 => Self::RequirementFunction,
            22 => Self::TechnicalDirectory,
            23 => Self::TechnicalFile,
            24 => Self::TechnicalLayer,
            25 => Self::TechnicalNamespace,
            26 => Self::TechnicalClass,
            27 => Self::TechnicalStruct,
            28 => Self::TechnicalEnum,
            29 => Self::TechnicalInterface,
            30 => Self::TechnicalMethod,
            31 => Self::TechnicalFunction,
            32 => Self::TechnicalMixin,
            33 => Self::TechnicalPart,
            34 => Self::TechnicalVariable,
            35 => Self::TechnicalConstant,
            36 => Self::TechnicalMember,
            37 => Self::TechnicalProperty,
            38 => Self::TechnicalEnumValue,
            39 => Self::TechnicalArgument,
            40 => Self::TechnicalReturnValue,
            41 => Self::ProjectRoot,
            42 => Self::ProjectDocument,
            43 => Self::InteractionRoot,
            44 => Self::InteractionSystemRoot,
            45 => Self::InteractionFlowRoot,
            46 => Self::InteractionSystem,
            53 => Self::InteractionElement,
            54 => Self::InteractionFlow,
            55 => Self::InteractionFlowDirectory,
            56 => Self::DocumentImage,
            _ => bail!("unknown object kind tag {tag}"),
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::TechnicalRoot => "TechnicalRoot",
            Self::RequirementRoot => "RequirementRoot",
            Self::ConceptDirectory => "ConceptDirectory",
            Self::TechnicalSystem => "TechnicalSystem",
            Self::TechnicalModule => "TechnicalModule",
            Self::Root => "Root",
            Self::ObjectList => "ObjectList",
            Self::DocumentText => "DocumentText",
            Self::DocumentList => "DocumentList",
            Self::DocumentParagraphList => "DocumentParagraphList",
            Self::DocumentTopic => "DocumentTopic",
            Self::DocumentCode => "DocumentCode",
            Self::DocumentMermaid => "DocumentMermaid",
            Self::DocumentHtml => "DocumentHtml",
            Self::DocumentImage => "DocumentImage",
            Self::Concept => "Concept",
            Self::RequirementUser => "RequirementUser",
            Self::RequirementStory => "RequirementStory",
            Self::RequirementSystem => "RequirementSystem",
            Self::RequirementModule => "RequirementModule",
            Self::RequirementFunction => "RequirementFunction",
            Self::TechnicalDirectory => "TechnicalDirectory",
            Self::TechnicalFile => "TechnicalFile",
            Self::TechnicalLayer => "TechnicalLayer",
            Self::TechnicalNamespace => "TechnicalNamespace",
            Self::TechnicalClass => "TechnicalClass",
            Self::TechnicalStruct => "TechnicalStruct",
            Self::TechnicalEnum => "TechnicalEnum",
            Self::TechnicalInterface => "TechnicalInterface",
            Self::TechnicalMethod => "TechnicalMethod",
            Self::TechnicalFunction => "TechnicalFunction",
            Self::TechnicalMixin => "TechnicalMixin",
            Self::TechnicalPart => "TechnicalPart",
            Self::TechnicalVariable => "TechnicalVariable",
            Self::TechnicalConstant => "TechnicalConstant",
            Self::TechnicalMember => "TechnicalMember",
            Self::TechnicalProperty => "TechnicalProperty",
            Self::TechnicalEnumValue => "TechnicalEnumValue",
            Self::TechnicalArgument => "TechnicalArgument",
            Self::TechnicalReturnValue => "TechnicalReturnValue",
            Self::ProjectRoot => "ProjectRoot",
            Self::ProjectDocument => "ProjectDocument",
            Self::InteractionRoot => "InteractionRoot",
            Self::InteractionSystemRoot => "InteractionSystemRoot",
            Self::InteractionFlowRoot => "InteractionFlowRoot",
            Self::InteractionSystem => "InteractionSystem",
            Self::InteractionElement => "InteractionElement",
            Self::InteractionFlow => "InteractionFlow",
            Self::InteractionFlowDirectory => "InteractionFlowDirectory",
        }
    }
}

// `qname` and `name` are the object's own identity, not cross-object references.
// Every other SymbolHash/ObjectHash field carries an inline comment naming the
// concrete target kind(s); these comments are the source for dynamic validation.

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalRoot {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,    // Root qname
    file: ObjectHash,      // ObjectList<TechnicalFile>
    directory: ObjectHash, // ObjectList<TechnicalDirectory>
    namespace: ObjectHash, // ObjectList<TechnicalNamespace>
    system: ObjectHash,    // ObjectList<TechnicalSystem>
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequirementRoot {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // Root qname
    user: ObjectHash,   // ObjectList<RequirementUser>
    story: ObjectHash,  // ObjectList<RequirementStory>
    system: ObjectHash, // ObjectList<RequirementSystem>
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConceptDirectory {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,      // ConceptDirectory or Root qname
    directories: ObjectHash, // ObjectList<ConceptDirectory>
    concepts: ObjectHash,    // ObjectList<Concept>
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectRoot {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,   // Root qname
    document: ObjectHash, // ProjectDocument
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectDocument {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,   // ProjectRoot qname
    document: ObjectHash, // DocumentParagraphList (the project document tree)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractionRoot {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // Root qname
    system: ObjectHash, // InteractionSystemRoot
    flow: ObjectHash,   // InteractionFlowRoot
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractionSystemRoot {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,       // InteractionRoot qname
    systems: Vec<ObjectHash>, // InteractionSystem
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractionFlowRoot {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,           // InteractionRoot qname
    directories: Vec<ObjectHash>, // InteractionFlowDirectory
    flows: Vec<ObjectHash>,       // InteractionFlow
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractionFlowDirectory {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // InteractionFlowRoot or InteractionFlowDirectory qname
    directories: Vec<ObjectHash>, // InteractionFlowDirectory
    flows: Vec<ObjectHash>, // InteractionFlow
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractionSystem {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,             // InteractionSystemRoot qname
    requirement_system: SymbolHash, // RequirementSystem qname
    medium: u8,
    top_level: Vec<ObjectHash>, // InteractionElement
    entry: SymbolHash,          // InteractionElement qname
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum InteractionElementKind {
    #[default]
    Button = 0,
    Link = 1,
    Text = 2,
    Image = 3,
    Badge = 4,
    Avatar = 5,
    Progress = 6,
    Chart = 7,
    Divider = 8,
    TextInput = 9,
    NumberInput = 10,
    PasswordInput = 11,
    Textarea = 12,
    Select = 13,
    Combobox = 14,
    Checkbox = 15,
    RadioGroup = 16,
    Switch = 17,
    DatePicker = 18,
    DateRangePicker = 19,
    TimePicker = 20,
    Slider = 21,
    FileUpload = 22,
    RichTextEditor = 23,
    CodeEditor = 24,
    Table = 25,
    List = 26,
    Tree = 27,
    Pagination = 28,
    Page = 29,
    Panel = 30,
    Dialog = 31,
    Menu = 32,
    Notification = 33,
    Tooltip = 34,
    Command = 35,
    Mode = 36,
}

impl InteractionElementKind {
    pub const ALL: [Self; 37] = [
        Self::Button,
        Self::Link,
        Self::Text,
        Self::Image,
        Self::Badge,
        Self::Avatar,
        Self::Progress,
        Self::Chart,
        Self::Divider,
        Self::TextInput,
        Self::NumberInput,
        Self::PasswordInput,
        Self::Textarea,
        Self::Select,
        Self::Combobox,
        Self::Checkbox,
        Self::RadioGroup,
        Self::Switch,
        Self::DatePicker,
        Self::DateRangePicker,
        Self::TimePicker,
        Self::Slider,
        Self::FileUpload,
        Self::RichTextEditor,
        Self::CodeEditor,
        Self::Table,
        Self::List,
        Self::Tree,
        Self::Pagination,
        Self::Page,
        Self::Panel,
        Self::Dialog,
        Self::Menu,
        Self::Notification,
        Self::Tooltip,
        Self::Command,
        Self::Mode,
    ];

    pub const fn tag(self) -> u8 {
        self as u8
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        Self::ALL.iter().copied().find(|kind| kind.tag() == tag)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Button => "button",
            Self::Link => "link",
            Self::Text => "text",
            Self::Image => "image",
            Self::Badge => "badge",
            Self::Avatar => "avatar",
            Self::Progress => "progress",
            Self::Chart => "chart",
            Self::Divider => "divider",
            Self::TextInput => "text-input",
            Self::NumberInput => "number-input",
            Self::PasswordInput => "password-input",
            Self::Textarea => "textarea",
            Self::Select => "select",
            Self::Combobox => "combobox",
            Self::Checkbox => "checkbox",
            Self::RadioGroup => "radio-group",
            Self::Switch => "switch",
            Self::DatePicker => "date-picker",
            Self::DateRangePicker => "date-range-picker",
            Self::TimePicker => "time-picker",
            Self::Slider => "slider",
            Self::FileUpload => "file-upload",
            Self::RichTextEditor => "rich-text-editor",
            Self::CodeEditor => "code-editor",
            Self::Table => "table",
            Self::List => "list",
            Self::Tree => "tree",
            Self::Pagination => "pagination",
            Self::Page => "page",
            Self::Panel => "panel",
            Self::Dialog => "dialog",
            Self::Menu => "menu",
            Self::Notification => "notification",
            Self::Tooltip => "tooltip",
            Self::Command => "command",
            Self::Mode => "mode",
        }
    }

    /// Look a kind up by the name it is written under.
    ///
    /// Not [`std::str::FromStr`]: the parse is not total, and every caller here already
    /// holds an optional name (`InteractionElement` stores `kind` as a string), so `None`
    /// is the answer they handle.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(text: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|kind| kind.as_str() == text)
    }

    pub const fn is_container(self) -> bool {
        matches!(
            self,
            Self::Page
                | Self::Panel
                | Self::Dialog
                | Self::Menu
                | Self::Notification
                | Self::Tooltip
        )
    }

    /// Whether this element is rendered by a UI rather than by a CLI.
    pub const fn is_ui(self) -> bool {
        !matches!(self, Self::Command | Self::Mode)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandParameterKind {
    #[default]
    Argument,
    Option,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CommandParameter {
    pub name: String,
    pub kind: CommandParameterKind,
    pub description: String,
    pub required: bool,
    pub value_name: Option<String>,
    pub default: Option<String>,
    pub multiple: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractionElementCommon {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // InteractionSystem or InteractionElement qname
    display_name: String,
    position: String,
    notes: Vec<String>,
    children: Vec<ObjectHash>, // InteractionElement
    ui_mockups: TopicList,
}

macro_rules! define_element_data {
    ($( $variant:ident => $ty:ident { $( $field:ident : $fty:ty ),* $(,)? } ),+ $(,)?) => {
        $(
            #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
            #[serde(default, deny_unknown_fields)]
            pub struct $ty {
                $( pub $field: $fty, )*
            }
        )+

        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum InteractionElementData {
            $( $variant($ty), )+
        }

        impl InteractionElementData {
            pub fn kind(&self) -> InteractionElementKind {
                match self {
                    $( Self::$variant(_) => InteractionElementKind::$variant, )+
                }
            }

            pub fn to_json(&self) -> String {
                match self {
                    $( Self::$variant(value) => serde_json::to_string(value)
                        .unwrap_or_else(|_| "{}".to_owned()), )+
                }
            }

            pub fn from_json(kind: InteractionElementKind, text: &str) -> Result<Self> {
                match kind {
                    $( InteractionElementKind::$variant => {
                        Ok(Self::$variant(serde_json::from_str(text)?))
                    } )+
                }
            }

            pub fn default_for(kind: InteractionElementKind) -> Self {
                match kind {
                    $( InteractionElementKind::$variant => Self::$variant($ty::default()), )+
                }
            }
        }
    };
}

define_element_data! {
    Button => InteractionButtonData { text: String },
    Link => InteractionLinkData { text: String },
    Text => InteractionTextData { content: String },
    Image => InteractionImageData {},
    Badge => InteractionBadgeData { text: String },
    Avatar => InteractionAvatarData {},
    Progress => InteractionProgressData {
        label: Option<String>,
        value_description: String,
    },
    Chart => InteractionChartData {
        chart_type: String,
        data_description: String,
        axes_description: Option<String>,
    },
    Divider => InteractionDividerData { orientation: Option<String> },
    TextInput => InteractionTextInputData {
        label: String,
        placeholder: Option<String>,
        required: Option<bool>,
        default: Option<String>,
        validation: Option<String>,
    },
    NumberInput => InteractionNumberInputData {
        label: String,
        placeholder: Option<String>,
        required: Option<bool>,
        default: Option<String>,
        min: Option<i64>,
        max: Option<i64>,
        step: Option<i64>,
        validation: Option<String>,
    },
    PasswordInput => InteractionPasswordInputData {
        label: String,
        placeholder: Option<String>,
        required: Option<bool>,
        validation: Option<String>,
    },
    Textarea => InteractionTextareaData {
        label: String,
        placeholder: Option<String>,
        required: Option<bool>,
        default: Option<String>,
        rows: Option<u32>,
        validation: Option<String>,
    },
    Select => InteractionSelectData {
        label: String,
        options_description: String,
        multiple: Option<bool>,
        required: Option<bool>,
        default: Option<String>,
        placeholder: Option<String>,
    },
    Combobox => InteractionComboboxData {
        label: String,
        options_description: String,
        multiple: Option<bool>,
        required: Option<bool>,
        default: Option<String>,
        placeholder: Option<String>,
    },
    Checkbox => InteractionCheckboxData {
        label: String,
        default: Option<bool>,
        required: Option<bool>,
    },
    RadioGroup => InteractionRadioGroupData {
        label: String,
        options_description: String,
        required: Option<bool>,
        default: Option<String>,
    },
    Switch => InteractionSwitchData {
        label: String,
        default: Option<bool>,
    },
    DatePicker => InteractionDatePickerData {
        label: String,
        placeholder: Option<String>,
        format: String,
        required: Option<bool>,
        validation: Option<String>,
    },
    DateRangePicker => InteractionDateRangePickerData {
        label: String,
        format: String,
        required: Option<bool>,
        validation: Option<String>,
    },
    TimePicker => InteractionTimePickerData {
        label: String,
        placeholder: Option<String>,
        format: String,
        required: Option<bool>,
        validation: Option<String>,
    },
    Slider => InteractionSliderData {
        label: String,
        min: i64,
        max: i64,
        step: Option<i64>,
        default: Option<i64>,
    },
    FileUpload => InteractionFileUploadData {
        label: String,
        accept: Vec<String>,
        max_size: Option<u64>,
        multiple: Option<bool>,
        required: Option<bool>,
    },
    RichTextEditor => InteractionRichTextEditorData {
        label: String,
        placeholder: Option<String>,
        required: Option<bool>,
        toolbar: Vec<String>,
        validation: Option<String>,
    },
    CodeEditor => InteractionCodeEditorData {
        label: String,
        language: Option<String>,
        required: Option<bool>,
        validation: Option<String>,
    },
    Table => InteractionTableData {
        columns: Vec<String>,
        data_description: String,
        selection: Option<String>,
    },
    List => InteractionListData {
        data_description: String,
        item_description: String,
        selection: Option<String>,
    },
    Tree => InteractionTreeData {
        data_description: String,
        node_description: String,
        selection: Option<String>,
    },
    Pagination => InteractionPaginationData { page_size: u32 },
    Page => InteractionPageData {},
    Panel => InteractionPanelData {},
    Dialog => InteractionDialogData { modal: bool },
    Menu => InteractionMenuData {},
    Notification => InteractionNotificationData {},
    Tooltip => InteractionTooltipData { anchor: String },
    Command => InteractionCommandData {
        parameters: Vec<CommandParameter>,
        subcommands: Vec<String>,
    },
    Mode => InteractionModeData {
        prompt_text: String,
        commands: Vec<String>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractionElement {
    common: InteractionElementCommon,
    data: InteractionElementData,
}

impl Default for InteractionElementData {
    fn default() -> Self {
        Self::Button(InteractionButtonData::default())
    }
}

impl InteractionElementData {
    /// Whether this element's field `name` is filled.
    ///
    /// `arche check` reads this answer for the fields the interaction documentation makes
    /// required ([`crate::repo::interaction_element_required`]), so it is exhaustive over the
    /// data every kind has: a field the structure holds is answered for, and a name no kind
    /// holds is `false`. A field that is there but empty - a blank string, an empty list, an
    /// absent optional value - is not filled, while a number or a flag is filled whenever the
    /// record holds it (a `min` of 0 is a value).
    ///
    /// The alternative - answering `false` for every name the table does not mention - merged
    /// "this field has no value" with "this kind has no such field", and the difference is not
    /// cosmetic: a required field the table forgot ([`InteractionTooltipData::anchor`] was one)
    /// was reported missing for every element that had filled it in.
    pub fn has_field(&self, name: &str) -> bool {
        let text = |value: &str| !value.trim().is_empty();
        let given = |value: &Option<String>| value.as_deref().is_some_and(text);
        match (self, name) {
            (Self::Button(v), "text") => text(&v.text),
            (Self::Link(v), "text") => text(&v.text),
            (Self::Text(v), "content") => text(&v.content),
            (Self::Image(_) | Self::Avatar(_), _) => false,
            (Self::Badge(v), "text") => text(&v.text),
            (Self::Progress(v), "label") => given(&v.label),
            (Self::Progress(v), "value_description") => text(&v.value_description),
            (Self::Chart(v), "chart_type") => text(&v.chart_type),
            (Self::Chart(v), "data_description") => text(&v.data_description),
            (Self::Chart(v), "axes_description") => given(&v.axes_description),
            (Self::Divider(v), "orientation") => given(&v.orientation),
            (Self::TextInput(v), "label") => text(&v.label),
            (Self::TextInput(v), "placeholder") => given(&v.placeholder),
            (Self::TextInput(v), "required") => v.required.is_some(),
            (Self::TextInput(v), "default") => given(&v.default),
            (Self::TextInput(v), "validation") => given(&v.validation),
            (Self::NumberInput(v), "label") => text(&v.label),
            (Self::NumberInput(v), "placeholder") => given(&v.placeholder),
            (Self::NumberInput(v), "required") => v.required.is_some(),
            (Self::NumberInput(v), "default") => given(&v.default),
            (Self::NumberInput(v), "min") => v.min.is_some(),
            (Self::NumberInput(v), "max") => v.max.is_some(),
            (Self::NumberInput(v), "step") => v.step.is_some(),
            (Self::NumberInput(v), "validation") => given(&v.validation),
            (Self::PasswordInput(v), "label") => text(&v.label),
            (Self::PasswordInput(v), "placeholder") => given(&v.placeholder),
            (Self::PasswordInput(v), "required") => v.required.is_some(),
            (Self::PasswordInput(v), "validation") => given(&v.validation),
            (Self::Textarea(v), "label") => text(&v.label),
            (Self::Textarea(v), "placeholder") => given(&v.placeholder),
            (Self::Textarea(v), "required") => v.required.is_some(),
            (Self::Textarea(v), "default") => given(&v.default),
            (Self::Textarea(v), "rows") => v.rows.is_some(),
            (Self::Textarea(v), "validation") => given(&v.validation),
            (Self::Select(v), "label") => text(&v.label),
            (Self::Select(v), "options_description") => text(&v.options_description),
            (Self::Select(v), "multiple") => v.multiple.is_some(),
            (Self::Select(v), "required") => v.required.is_some(),
            (Self::Select(v), "default") => given(&v.default),
            (Self::Select(v), "placeholder") => given(&v.placeholder),
            (Self::Combobox(v), "label") => text(&v.label),
            (Self::Combobox(v), "options_description") => text(&v.options_description),
            (Self::Combobox(v), "multiple") => v.multiple.is_some(),
            (Self::Combobox(v), "required") => v.required.is_some(),
            (Self::Combobox(v), "default") => given(&v.default),
            (Self::Combobox(v), "placeholder") => given(&v.placeholder),
            (Self::Checkbox(v), "label") => text(&v.label),
            (Self::Checkbox(v), "default") => v.default.is_some(),
            (Self::Checkbox(v), "required") => v.required.is_some(),
            (Self::RadioGroup(v), "label") => text(&v.label),
            (Self::RadioGroup(v), "options_description") => text(&v.options_description),
            (Self::RadioGroup(v), "required") => v.required.is_some(),
            (Self::RadioGroup(v), "default") => given(&v.default),
            (Self::Switch(v), "label") => text(&v.label),
            (Self::Switch(v), "default") => v.default.is_some(),
            (Self::DatePicker(v), "label") => text(&v.label),
            (Self::DatePicker(v), "placeholder") => given(&v.placeholder),
            (Self::DatePicker(v), "format") => text(&v.format),
            (Self::DatePicker(v), "required") => v.required.is_some(),
            (Self::DatePicker(v), "validation") => given(&v.validation),
            (Self::DateRangePicker(v), "label") => text(&v.label),
            (Self::DateRangePicker(v), "format") => text(&v.format),
            (Self::DateRangePicker(v), "required") => v.required.is_some(),
            (Self::DateRangePicker(v), "validation") => given(&v.validation),
            (Self::TimePicker(v), "label") => text(&v.label),
            (Self::TimePicker(v), "placeholder") => given(&v.placeholder),
            (Self::TimePicker(v), "format") => text(&v.format),
            (Self::TimePicker(v), "required") => v.required.is_some(),
            (Self::TimePicker(v), "validation") => given(&v.validation),
            (Self::Slider(v), "label") => text(&v.label),
            // `min` and `max` are numbers, not optional ones: zero is a bound a slider can
            // have, so a record that holds the field has it filled.
            (Self::Slider(_), "min" | "max") => true,
            (Self::Slider(v), "step") => v.step.is_some(),
            (Self::Slider(v), "default") => v.default.is_some(),
            (Self::FileUpload(v), "label") => text(&v.label),
            (Self::FileUpload(v), "accept") => !v.accept.is_empty(),
            (Self::FileUpload(v), "max_size") => v.max_size.is_some(),
            (Self::FileUpload(v), "multiple") => v.multiple.is_some(),
            (Self::FileUpload(v), "required") => v.required.is_some(),
            (Self::RichTextEditor(v), "label") => text(&v.label),
            (Self::RichTextEditor(v), "placeholder") => given(&v.placeholder),
            (Self::RichTextEditor(v), "required") => v.required.is_some(),
            (Self::RichTextEditor(v), "toolbar") => !v.toolbar.is_empty(),
            (Self::RichTextEditor(v), "validation") => given(&v.validation),
            (Self::CodeEditor(v), "label") => text(&v.label),
            (Self::CodeEditor(v), "language") => given(&v.language),
            (Self::CodeEditor(v), "required") => v.required.is_some(),
            (Self::CodeEditor(v), "validation") => given(&v.validation),
            (Self::Table(v), "columns") => !v.columns.is_empty(),
            (Self::Table(v), "data_description") => text(&v.data_description),
            (Self::Table(v), "selection") => given(&v.selection),
            (Self::List(v), "data_description") => text(&v.data_description),
            (Self::List(v), "item_description") => text(&v.item_description),
            (Self::List(v), "selection") => given(&v.selection),
            (Self::Tree(v), "data_description") => text(&v.data_description),
            (Self::Tree(v), "node_description") => text(&v.node_description),
            (Self::Tree(v), "selection") => given(&v.selection),
            // A pagination without a page size is not a filled field: `--page-size`
            // is required by the interaction documentation, and `arche check` reads
            // this answer. Returning true unconditionally made a pagination of 0
            // items per page pass as complete - and `show` hides the zero, so nothing
            // said the field had never been set.
            (Self::Pagination(v), "page_size") => v.page_size != 0,
            (Self::Page(_) | Self::Panel(_) | Self::Menu(_) | Self::Notification(_), _) => false,
            // A dialog always holds its modal flag: "not modal" is the value the field has,
            // not a field that was never set.
            (Self::Dialog(_), "modal") => true,
            // A tooltip's anchor is the element it explains: an empty one is not filled, and
            // it is a field every filled tooltip has (a required field the old table forgot,
            // so `arche check` reported it missing for every tooltip that had it).
            (Self::Tooltip(v), "anchor") => text(&v.anchor),
            (Self::Command(v), "parameters") => !v.parameters.is_empty(),
            (Self::Command(v), "subcommands") => !v.subcommands.is_empty(),
            (Self::Mode(v), "prompt_text") => text(&v.prompt_text),
            (Self::Mode(v), "commands") => !v.commands.is_empty(),
            _ => false,
        }
    }
}

impl InteractionElement {
    pub fn new(common: InteractionElementCommon, data: InteractionElementData) -> Self {
        Self { common, data }
    }

    pub fn data(&self) -> &InteractionElementData {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut InteractionElementData {
        &mut self.data
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractionFlow {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,   // InteractionFlowRoot or InteractionFlowDirectory qname
    function: SymbolHash, // RequirementFunction qname
    elements: Vec<ObjectHash>, // InteractionElement
    description: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalSystem {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,    // TechnicalRoot qname
    members: ObjectHash,   // ObjectList<code type | TechnicalFunction>
    modules: ObjectHash,   // ObjectList<TechnicalModule>
    layers: ObjectHash,    // ObjectList<TechnicalLayer>
    constants: ObjectHash, // ObjectList<TechnicalConstant>
    variables: ObjectHash, // ObjectList<TechnicalVariable>
    position: ObjectHash,  // DocumentText
    responsibilities: Vec<String>,
    non_responsibilities: Vec<String>,
    features: Vec<String>,
    non_features: Vec<String>,
    invariants: Vec<String>,
    constraints: Vec<String>,
    design_principles: Vec<String>,
    external_dependencies: Vec<String>,
    usage: TopicList,
    design_points: TopicList,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalModule {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,  // TechnicalSystem qname (a module contains no module)
    members: ObjectHash, // ObjectList<code type | TechnicalFunction>
    dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    constants: ObjectHash, // ObjectList<TechnicalConstant>
    variables: ObjectHash, // ObjectList<TechnicalVariable>
    position: ObjectHash, // DocumentText
    responsibilities: Vec<String>,
    non_responsibilities: Vec<String>,
    features: Vec<String>,
    non_features: Vec<String>,
    invariants: Vec<String>,
    constraints: Vec<String>,
    design_principles: Vec<String>,
    usage: TopicList,
    design_points: TopicList,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Root {
    qname: SymbolHash,
    name: SymbolHash,
    source_commit: GitCommit,
    technical: ObjectHash,   // TechnicalRoot
    requirement: ObjectHash, // RequirementRoot
    concept: ObjectHash,     // ConceptDirectory
    interaction: ObjectHash, // InteractionRoot
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjectList {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,     // owner object qname
    items: Vec<ObjectHash>, // element type is fixed by the owning field
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentText {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // owner object qname
    content: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentList {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,     // owner object qname
    items: Vec<ObjectHash>, // DocumentText
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentParagraphList {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,     // owner object qname
    items: Vec<ObjectHash>, // DocumentText | DocumentTopic | DocumentCode | DocumentHtml | DocumentImage (an older record can hold a DocumentList)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentTopic {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // DocumentParagraphList qname
    title: String,
    body: ObjectHash, // DocumentParagraphList
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentCode {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // owner object qname
    language: String,
    source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentMermaid {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // owner object qname
    source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentHtml {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // owner object qname
    source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentImage {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // owner object qname
    media_type: String,
    data: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Concept {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // ConceptDirectory qname
    display_name: String,
    explanation: ParagraphList,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequirementUser {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // RequirementRoot qname
    display_name: String,
    age: String,
    occupation: String,
    situations: Vec<String>,
    hobbies: Vec<String>,
    needs: Vec<String>,
    priority: u8,
    stories: Vec<SymbolHash>, // Vec<RequirementStory qname>
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequirementStory {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // RequirementRoot qname
    display_name: String,
    preconditions: Vec<String>,
    frequency: u8,
    narrative: ObjectHash, // DocumentParagraphList: the detailed story narrative
    requirement: Vec<String>, // each item names the user need it satisfies
    // Vec<RequirementUser qname>: the users helping the protagonist. The protagonist
    // should not be among them; a story that names them there is a data error
    // `arche check` reports, and it is stored as written so the check can see it.
    supporters: Vec<SymbolHash>,
    functions: Vec<SymbolHash>, // Vec<RequirementFunction qname>: every function used
    protagonist: SymbolHash,    // RequirementUser qname: whose need the story serves
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequirementSystem {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // RequirementRoot qname
    display_name: String,
    position: ObjectHash,   // DocumentText
    app_form: ObjectHash,   // DocumentText
    users: Vec<SymbolHash>, // Vec<RequirementUser qname>
    modules: ObjectHash,    // ObjectList<RequirementModule>
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequirementModule {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // RequirementSystem qname
    display_name: String,
    position: ObjectHash,  // DocumentText
    functions: ObjectHash, // ObjectList<RequirementFunction>
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequirementFunction {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // RequirementModule qname
    display_name: String,
    function_type: u8,    // 1 operation, 2 action, 3 display, 4 notification
    position: ObjectHash, // DocumentText
    preconditions: Vec<String>,
    inputs: Vec<String>,
    outputs: Vec<String>,
    effects: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalDirectory {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // TechnicalRoot | TechnicalDirectory qname
    source: SourcePath,
    children: ObjectHash, // ObjectList<TechnicalDirectory | TechnicalFile>
    position: ObjectHash, // DocumentText
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalFile {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // TechnicalDirectory qname
    source: SourcePath,
    entities: ObjectHash, // ObjectList<code type | TechnicalFunction>
    position: ObjectHash, // DocumentText
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalLayer {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,  // TechnicalSystem qname (only a system lists layers)
    members: ObjectHash, // ObjectList<code type | TechnicalFunction>
    dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    position: ObjectHash, // DocumentText
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalNamespace {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,    // TechnicalRoot | TechnicalNamespace qname
    children: ObjectHash,  // ObjectList<TechnicalNamespace>
    entities: ObjectHash,  // ObjectList<code type | TechnicalFunction>
    constants: ObjectHash, // ObjectList<TechnicalConstant>
    variables: ObjectHash, // ObjectList<TechnicalVariable>
    position: ObjectHash,  // DocumentText
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalClass {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,    // owner qname
    namespace: SymbolHash, // TechnicalNamespace qname
    file: SymbolHash,      // TechnicalFile qname
    module: SymbolHash,    // TechnicalModule qname
    source: SourceSpan,
    superclass: SymbolHash,                 // TechnicalClass qname
    interfaces: Vec<SymbolHash>,            // Vec<TechnicalInterface qname>
    mixins: Vec<SymbolHash>,                // Vec<TechnicalMixin qname>
    explicit_dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    implicit_dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    method: ObjectHash,                     // ObjectList<TechnicalMethod>
    types: ObjectHash,                      // ObjectList<code type>
    parts: ObjectHash,                      // ObjectList<TechnicalPart>
    constants: ObjectHash,                  // ObjectList<TechnicalConstant>
    members: ObjectHash,                    // ObjectList<TechnicalMember>
    properties: ObjectHash,                 // ObjectList<TechnicalProperty>
    position: ObjectHash,                   // DocumentText
    responsibilities: Vec<String>,
    non_responsibilities: Vec<String>,
    features: Vec<String>,
    non_features: Vec<String>,
    invariants: Vec<String>,
    constraints: Vec<String>,
    design_principles: Vec<String>,
    usage: TopicList,
    design_points: TopicList,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalStruct {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,    // owner qname
    namespace: SymbolHash, // TechnicalNamespace qname
    file: SymbolHash,      // TechnicalFile qname
    module: SymbolHash,    // TechnicalModule qname
    source: SourceSpan,
    dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    method: ObjectHash,            // ObjectList<TechnicalMethod>
    types: ObjectHash,             // ObjectList<code type>
    constants: ObjectHash,         // ObjectList<TechnicalConstant>
    members: ObjectHash,           // ObjectList<TechnicalMember>
    position: ObjectHash,          // DocumentText
    invariants: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalEnum {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,    // owner qname
    namespace: SymbolHash, // TechnicalNamespace qname
    file: SymbolHash,      // TechnicalFile qname
    module: SymbolHash,    // TechnicalModule qname
    source: SourceSpan,
    dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    values: ObjectHash,            // ObjectList<TechnicalEnumValue>
    position: ObjectHash,          // DocumentText
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalInterface {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,    // owner qname
    namespace: SymbolHash, // TechnicalNamespace qname
    file: SymbolHash,      // TechnicalFile qname
    module: SymbolHash,    // TechnicalModule qname
    source: SourceSpan,
    extends: SymbolHash,           // TechnicalInterface qname
    dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    methods: ObjectHash,           // ObjectList<TechnicalMethod>
    position: ObjectHash,          // DocumentText
    responsibilities: Vec<String>,
    non_responsibilities: Vec<String>,
    features: Vec<String>,
    non_features: Vec<String>,
    invariants: Vec<String>,
    usage: TopicList,
    design_points: TopicList,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalMethod {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // TechnicalClass | TechnicalInterface | TechnicalMixin qname
    source: SourceSpan,
    is_static: bool,
    is_async: bool,
    is_abstract: bool,
    is_const: bool,
    overrides: SymbolHash,                  // TechnicalMethod qname
    explicit_dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    implicit_dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    position: ObjectHash,                   // DocumentText
    arguments: ObjectHash,                  // ObjectList<TechnicalArgument>
    return_value: ObjectHash,               // TechnicalReturnValue
    usage: TopicList,
    design_points: TopicList,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalFunction {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,    // TechnicalNamespace qname
    namespace: SymbolHash, // TechnicalNamespace qname
    file: SymbolHash,      // TechnicalFile qname
    module: SymbolHash,    // TechnicalModule qname
    source: SourceSpan,
    is_async: bool,
    explicit_dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    implicit_dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    position: ObjectHash,                   // DocumentText
    arguments: ObjectHash,                  // ObjectList<TechnicalArgument>
    return_value: ObjectHash,               // TechnicalReturnValue
    usage: TopicList,
    design_points: TopicList,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalMixin {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash,    // owner qname
    namespace: SymbolHash, // TechnicalNamespace qname
    file: SymbolHash,      // TechnicalFile qname
    module: SymbolHash,    // TechnicalModule qname
    source: SourceSpan,
    on: Vec<SymbolHash>,                    // Vec<technical type qname>
    superclass: SymbolHash,                 // TechnicalClass qname
    interfaces: Vec<SymbolHash>,            // Vec<TechnicalInterface qname>
    mixins: Vec<SymbolHash>,                // Vec<TechnicalMixin qname>
    explicit_dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    implicit_dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    methods: ObjectHash,                    // ObjectList<TechnicalMethod>
    types: ObjectHash,                      // ObjectList<code type>
    position: ObjectHash,                   // DocumentText
    responsibilities: Vec<String>,
    non_responsibilities: Vec<String>,
    features: Vec<String>,
    non_features: Vec<String>,
    invariants: Vec<String>,
    usage: TopicList,
    design_points: TopicList,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalPart {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // TechnicalClass qname
    source: SourceSpan,
    explicit_dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    implicit_dependencies: Vec<SymbolHash>, // Vec<technical type qname>
    members: ObjectHash,                    // ObjectList<TechnicalMember>
    methods: ObjectHash,                    // ObjectList<TechnicalMethod>
    types: ObjectHash,                      // ObjectList<code type>
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalVariable {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // TechnicalSystem | TechnicalModule | TechnicalNamespace qname
    source: SourceSpan,
    ty: SymbolHash,       // type qname
    position: ObjectHash, // DocumentText
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalConstant {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // TechnicalSystem | TechnicalModule | TechnicalNamespace | TechnicalClass | TechnicalStruct qname
    source: SourceSpan,
    ty: SymbolHash,       // type qname
    position: ObjectHash, // DocumentText
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalMember {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // TechnicalClass | TechnicalStruct qname
    source: SourceSpan,
    ty: SymbolHash, // type qname
    is_static: bool,
    is_const: bool,
    position: ObjectHash, // DocumentText
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalProperty {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // TechnicalClass qname
    ty: SymbolHash,     // type qname
    getter: SourceSpan,
    setter: SourceSpan,
    position: ObjectHash, // DocumentText
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalEnumValue {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // TechnicalEnum qname
    source: SourceSpan,
    position: ObjectHash, // DocumentText
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalArgument {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // TechnicalMethod | TechnicalFunction qname
    source: SourceSpan,
    ty: SymbolHash,       // type qname
    position: ObjectHash, // DocumentText
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TechnicalReturnValue {
    qname: SymbolHash,
    name: SymbolHash,
    parent: SymbolHash, // TechnicalMethod | TechnicalFunction qname
    source: SourceSpan,
    ty: SymbolHash,       // type qname
    position: ObjectHash, // DocumentText
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Object {
    TechnicalRoot(TechnicalRoot),
    RequirementRoot(RequirementRoot),
    ConceptDirectory(ConceptDirectory),
    TechnicalSystem(TechnicalSystem),
    TechnicalModule(TechnicalModule),
    Root(Root),
    ObjectList(ObjectList),
    DocumentText(DocumentText),
    DocumentList(DocumentList),
    DocumentParagraphList(DocumentParagraphList),
    DocumentTopic(DocumentTopic),
    DocumentCode(DocumentCode),
    DocumentMermaid(DocumentMermaid),
    DocumentHtml(DocumentHtml),
    DocumentImage(DocumentImage),
    Concept(Concept),
    RequirementUser(RequirementUser),
    RequirementStory(RequirementStory),
    RequirementSystem(RequirementSystem),
    RequirementModule(RequirementModule),
    RequirementFunction(RequirementFunction),
    TechnicalDirectory(TechnicalDirectory),
    TechnicalFile(TechnicalFile),
    TechnicalLayer(TechnicalLayer),
    TechnicalNamespace(TechnicalNamespace),
    TechnicalClass(TechnicalClass),
    TechnicalStruct(TechnicalStruct),
    TechnicalEnum(TechnicalEnum),
    TechnicalInterface(TechnicalInterface),
    TechnicalMethod(TechnicalMethod),
    TechnicalFunction(TechnicalFunction),
    TechnicalMixin(TechnicalMixin),
    TechnicalPart(TechnicalPart),
    TechnicalVariable(TechnicalVariable),
    TechnicalConstant(TechnicalConstant),
    TechnicalMember(TechnicalMember),
    TechnicalProperty(TechnicalProperty),
    TechnicalEnumValue(TechnicalEnumValue),
    TechnicalArgument(TechnicalArgument),
    TechnicalReturnValue(TechnicalReturnValue),
    ProjectRoot(ProjectRoot),
    ProjectDocument(ProjectDocument),
    InteractionRoot(InteractionRoot),
    InteractionSystemRoot(InteractionSystemRoot),
    InteractionFlowRoot(InteractionFlowRoot),
    InteractionSystem(InteractionSystem),
    InteractionElement(InteractionElement),
    InteractionFlow(InteractionFlow),
    InteractionFlowDirectory(InteractionFlowDirectory),
}

impl Object {
    pub fn kind(&self) -> ObjectKind {
        match self {
            Self::TechnicalRoot(_) => ObjectKind::TechnicalRoot,
            Self::RequirementRoot(_) => ObjectKind::RequirementRoot,
            Self::ConceptDirectory(_) => ObjectKind::ConceptDirectory,
            Self::TechnicalSystem(_) => ObjectKind::TechnicalSystem,
            Self::TechnicalModule(_) => ObjectKind::TechnicalModule,
            Self::Root(_) => ObjectKind::Root,
            Self::ObjectList(_) => ObjectKind::ObjectList,
            Self::DocumentText(_) => ObjectKind::DocumentText,
            Self::DocumentList(_) => ObjectKind::DocumentList,
            Self::DocumentParagraphList(_) => ObjectKind::DocumentParagraphList,
            Self::DocumentTopic(_) => ObjectKind::DocumentTopic,
            Self::DocumentCode(_) => ObjectKind::DocumentCode,
            Self::DocumentMermaid(_) => ObjectKind::DocumentMermaid,
            Self::DocumentHtml(_) => ObjectKind::DocumentHtml,
            Self::DocumentImage(_) => ObjectKind::DocumentImage,
            Self::Concept(_) => ObjectKind::Concept,
            Self::RequirementUser(_) => ObjectKind::RequirementUser,
            Self::RequirementStory(_) => ObjectKind::RequirementStory,
            Self::RequirementSystem(_) => ObjectKind::RequirementSystem,
            Self::RequirementModule(_) => ObjectKind::RequirementModule,
            Self::RequirementFunction(_) => ObjectKind::RequirementFunction,
            Self::TechnicalDirectory(_) => ObjectKind::TechnicalDirectory,
            Self::TechnicalFile(_) => ObjectKind::TechnicalFile,
            Self::TechnicalLayer(_) => ObjectKind::TechnicalLayer,
            Self::TechnicalNamespace(_) => ObjectKind::TechnicalNamespace,
            Self::TechnicalClass(_) => ObjectKind::TechnicalClass,
            Self::TechnicalStruct(_) => ObjectKind::TechnicalStruct,
            Self::TechnicalEnum(_) => ObjectKind::TechnicalEnum,
            Self::TechnicalInterface(_) => ObjectKind::TechnicalInterface,
            Self::TechnicalMethod(_) => ObjectKind::TechnicalMethod,
            Self::TechnicalFunction(_) => ObjectKind::TechnicalFunction,
            Self::TechnicalMixin(_) => ObjectKind::TechnicalMixin,
            Self::TechnicalPart(_) => ObjectKind::TechnicalPart,
            Self::TechnicalVariable(_) => ObjectKind::TechnicalVariable,
            Self::TechnicalConstant(_) => ObjectKind::TechnicalConstant,
            Self::TechnicalMember(_) => ObjectKind::TechnicalMember,
            Self::TechnicalProperty(_) => ObjectKind::TechnicalProperty,
            Self::TechnicalEnumValue(_) => ObjectKind::TechnicalEnumValue,
            Self::TechnicalArgument(_) => ObjectKind::TechnicalArgument,
            Self::TechnicalReturnValue(_) => ObjectKind::TechnicalReturnValue,
            Self::ProjectRoot(_) => ObjectKind::ProjectRoot,
            Self::ProjectDocument(_) => ObjectKind::ProjectDocument,
            Self::InteractionRoot(_) => ObjectKind::InteractionRoot,
            Self::InteractionSystemRoot(_) => ObjectKind::InteractionSystemRoot,
            Self::InteractionFlowRoot(_) => ObjectKind::InteractionFlowRoot,
            Self::InteractionSystem(_) => ObjectKind::InteractionSystem,
            Self::InteractionElement(_) => ObjectKind::InteractionElement,
            Self::InteractionFlow(_) => ObjectKind::InteractionFlow,
            Self::InteractionFlowDirectory(_) => ObjectKind::InteractionFlowDirectory,
        }
    }

    pub fn qname(&self) -> SymbolHash {
        match self {
            Self::TechnicalRoot(value) => value.qname,
            Self::RequirementRoot(value) => value.qname,
            Self::ConceptDirectory(value) => value.qname,
            Self::TechnicalSystem(value) => value.qname,
            Self::TechnicalModule(value) => value.qname,
            Self::Root(value) => value.qname,
            Self::ObjectList(value) => value.qname,
            Self::DocumentText(value) => value.qname,
            Self::DocumentList(value) => value.qname,
            Self::DocumentParagraphList(value) => value.qname,
            Self::DocumentTopic(value) => value.qname,
            Self::DocumentCode(value) => value.qname,
            Self::DocumentMermaid(value) => value.qname,
            Self::DocumentHtml(value) => value.qname,
            Self::DocumentImage(value) => value.qname,
            Self::Concept(value) => value.qname,
            Self::RequirementUser(value) => value.qname,
            Self::RequirementStory(value) => value.qname,
            Self::RequirementSystem(value) => value.qname,
            Self::RequirementModule(value) => value.qname,
            Self::RequirementFunction(value) => value.qname,
            Self::TechnicalDirectory(value) => value.qname,
            Self::TechnicalFile(value) => value.qname,
            Self::TechnicalLayer(value) => value.qname,
            Self::TechnicalNamespace(value) => value.qname,
            Self::TechnicalClass(value) => value.qname,
            Self::TechnicalStruct(value) => value.qname,
            Self::TechnicalEnum(value) => value.qname,
            Self::TechnicalInterface(value) => value.qname,
            Self::TechnicalMethod(value) => value.qname,
            Self::TechnicalFunction(value) => value.qname,
            Self::TechnicalMixin(value) => value.qname,
            Self::TechnicalPart(value) => value.qname,
            Self::TechnicalVariable(value) => value.qname,
            Self::TechnicalConstant(value) => value.qname,
            Self::TechnicalMember(value) => value.qname,
            Self::TechnicalProperty(value) => value.qname,
            Self::TechnicalEnumValue(value) => value.qname,
            Self::TechnicalArgument(value) => value.qname,
            Self::TechnicalReturnValue(value) => value.qname,
            Self::ProjectRoot(value) => value.qname,
            Self::ProjectDocument(value) => value.qname,
            Self::InteractionRoot(value) => value.qname,
            Self::InteractionSystemRoot(value) => value.qname,
            Self::InteractionFlowRoot(value) => value.qname,
            Self::InteractionSystem(value) => value.qname,
            Self::InteractionElement(value) => value.common.qname,
            Self::InteractionFlow(value) => value.qname,
            Self::InteractionFlowDirectory(value) => value.qname,
        }
    }
    /// Give this object another qname.
    ///
    /// A source file's document fields are objects of their own, named after the file
    /// (`technical/file/<path>/position`); moving such an object to another path is
    /// changing this field and saving it again, because the qname is part of the record's
    /// content and therefore of its name.
    pub fn set_qname(&mut self, qname: SymbolHash) {
        match self {
            Self::TechnicalRoot(value) => value.qname = qname,
            Self::RequirementRoot(value) => value.qname = qname,
            Self::ConceptDirectory(value) => value.qname = qname,
            Self::TechnicalSystem(value) => value.qname = qname,
            Self::TechnicalModule(value) => value.qname = qname,
            Self::Root(value) => value.qname = qname,
            Self::ObjectList(value) => value.qname = qname,
            Self::DocumentText(value) => value.qname = qname,
            Self::DocumentList(value) => value.qname = qname,
            Self::DocumentParagraphList(value) => value.qname = qname,
            Self::DocumentTopic(value) => value.qname = qname,
            Self::DocumentCode(value) => value.qname = qname,
            Self::DocumentMermaid(value) => value.qname = qname,
            Self::DocumentHtml(value) => value.qname = qname,
            Self::DocumentImage(value) => value.qname = qname,
            Self::Concept(value) => value.qname = qname,
            Self::RequirementUser(value) => value.qname = qname,
            Self::RequirementStory(value) => value.qname = qname,
            Self::RequirementSystem(value) => value.qname = qname,
            Self::RequirementModule(value) => value.qname = qname,
            Self::RequirementFunction(value) => value.qname = qname,
            Self::TechnicalDirectory(value) => value.qname = qname,
            Self::TechnicalFile(value) => value.qname = qname,
            Self::TechnicalLayer(value) => value.qname = qname,
            Self::TechnicalNamespace(value) => value.qname = qname,
            Self::TechnicalClass(value) => value.qname = qname,
            Self::TechnicalStruct(value) => value.qname = qname,
            Self::TechnicalEnum(value) => value.qname = qname,
            Self::TechnicalInterface(value) => value.qname = qname,
            Self::TechnicalMethod(value) => value.qname = qname,
            Self::TechnicalFunction(value) => value.qname = qname,
            Self::TechnicalMixin(value) => value.qname = qname,
            Self::TechnicalPart(value) => value.qname = qname,
            Self::TechnicalVariable(value) => value.qname = qname,
            Self::TechnicalConstant(value) => value.qname = qname,
            Self::TechnicalMember(value) => value.qname = qname,
            Self::TechnicalProperty(value) => value.qname = qname,
            Self::TechnicalEnumValue(value) => value.qname = qname,
            Self::TechnicalArgument(value) => value.qname = qname,
            Self::TechnicalReturnValue(value) => value.qname = qname,
            Self::ProjectRoot(value) => value.qname = qname,
            Self::ProjectDocument(value) => value.qname = qname,
            Self::InteractionRoot(value) => value.qname = qname,
            Self::InteractionSystemRoot(value) => value.qname = qname,
            Self::InteractionFlowRoot(value) => value.qname = qname,
            Self::InteractionSystem(value) => value.qname = qname,
            Self::InteractionElement(value) => value.common.qname = qname,
            Self::InteractionFlow(value) => value.qname = qname,
            Self::InteractionFlowDirectory(value) => value.qname = qname,
        }
    }

    pub fn for_each_reference_mut(&mut self, mut f: impl FnMut(&mut ObjectHash)) {
        let f = &mut f;
        match self {
            Self::TechnicalRoot(value) => {
                opt_ref(f, &mut value.file);
                opt_ref(f, &mut value.directory);
                opt_ref(f, &mut value.namespace);
                opt_ref(f, &mut value.system);
            }
            Self::RequirementRoot(value) => {
                opt_ref(f, &mut value.user);
                opt_ref(f, &mut value.story);
                opt_ref(f, &mut value.system);
            }
            Self::ConceptDirectory(value) => {
                opt_ref(f, &mut value.directories);
                opt_ref(f, &mut value.concepts);
            }
            Self::TechnicalSystem(value) => {
                opt_ref(f, &mut value.members);
                opt_ref(f, &mut value.modules);
                opt_ref(f, &mut value.layers);
                opt_ref(f, &mut value.constants);
                opt_ref(f, &mut value.variables);
                opt_ref(f, &mut value.position);
                topic_refs(f, &mut value.usage);
                topic_refs(f, &mut value.design_points);
            }
            Self::TechnicalModule(value) => {
                opt_ref(f, &mut value.members);
                opt_ref(f, &mut value.constants);
                opt_ref(f, &mut value.variables);
                opt_ref(f, &mut value.position);
                topic_refs(f, &mut value.usage);
                topic_refs(f, &mut value.design_points);
            }
            Self::Root(value) => {
                f(&mut value.technical);
                f(&mut value.requirement);
                f(&mut value.concept);
                // `root.interaction` is written by `ensure_interaction_root` and
                // readable through `arche set`/`object_attributes`; leaving it
                // out made `arche remove interaction --recursive` delete the
                // whole interaction space while the root kept pointing at the
                // deleted hash, and hid those objects from the gc walk.
                f(&mut value.interaction);
            }
            Self::ObjectList(value) => list_ref(f, &mut value.items),
            Self::DocumentList(value) => list_ref(f, &mut value.items),
            Self::DocumentParagraphList(value) => list_ref(f, &mut value.items),
            Self::DocumentTopic(value) => f(&mut value.body),
            Self::Concept(_) => {}
            Self::RequirementUser(_) => {}
            Self::RequirementStory(value) => {
                opt_ref(f, &mut value.narrative);
            }
            Self::RequirementSystem(value) => {
                opt_ref(f, &mut value.modules);
                opt_ref(f, &mut value.app_form);
                opt_ref(f, &mut value.position);
            }
            Self::RequirementModule(value) => {
                opt_ref(f, &mut value.functions);
                opt_ref(f, &mut value.position);
            }
            Self::RequirementFunction(value) => {
                opt_ref(f, &mut value.position);
            }
            Self::TechnicalDirectory(value) => {
                opt_ref(f, &mut value.children);
                opt_ref(f, &mut value.position);
            }
            Self::TechnicalFile(value) => {
                opt_ref(f, &mut value.entities);
                opt_ref(f, &mut value.position);
            }
            Self::TechnicalLayer(value) => {
                opt_ref(f, &mut value.members);
                opt_ref(f, &mut value.position);
            }
            Self::TechnicalNamespace(value) => {
                opt_ref(f, &mut value.children);
                opt_ref(f, &mut value.entities);
                opt_ref(f, &mut value.constants);
                opt_ref(f, &mut value.variables);
                opt_ref(f, &mut value.position);
            }
            Self::TechnicalClass(value) => {
                opt_ref(f, &mut value.method);
                opt_ref(f, &mut value.types);
                opt_ref(f, &mut value.parts);
                opt_ref(f, &mut value.constants);
                opt_ref(f, &mut value.members);
                opt_ref(f, &mut value.properties);
                opt_ref(f, &mut value.position);
                topic_refs(f, &mut value.usage);
                topic_refs(f, &mut value.design_points);
            }
            Self::TechnicalStruct(value) => {
                opt_ref(f, &mut value.method);
                opt_ref(f, &mut value.types);
                opt_ref(f, &mut value.constants);
                opt_ref(f, &mut value.members);
                opt_ref(f, &mut value.position);
            }
            Self::TechnicalEnum(value) => {
                opt_ref(f, &mut value.values);
                opt_ref(f, &mut value.position);
            }
            Self::TechnicalInterface(value) => {
                opt_ref(f, &mut value.methods);
                opt_ref(f, &mut value.position);
                topic_refs(f, &mut value.usage);
                topic_refs(f, &mut value.design_points);
            }
            Self::TechnicalMethod(value) => {
                opt_ref(f, &mut value.position);
                opt_ref(f, &mut value.arguments);
                opt_ref(f, &mut value.return_value);
                topic_refs(f, &mut value.usage);
                topic_refs(f, &mut value.design_points);
            }
            Self::TechnicalFunction(value) => {
                opt_ref(f, &mut value.position);
                opt_ref(f, &mut value.arguments);
                opt_ref(f, &mut value.return_value);
                topic_refs(f, &mut value.usage);
                topic_refs(f, &mut value.design_points);
            }
            Self::TechnicalMixin(value) => {
                opt_ref(f, &mut value.methods);
                opt_ref(f, &mut value.types);
                opt_ref(f, &mut value.position);
                topic_refs(f, &mut value.usage);
                topic_refs(f, &mut value.design_points);
            }
            Self::TechnicalPart(value) => {
                opt_ref(f, &mut value.members);
                opt_ref(f, &mut value.methods);
                opt_ref(f, &mut value.types);
            }
            Self::TechnicalVariable(value) => opt_ref(f, &mut value.position),
            Self::TechnicalConstant(value) => opt_ref(f, &mut value.position),
            Self::TechnicalMember(value) => opt_ref(f, &mut value.position),
            Self::TechnicalProperty(value) => opt_ref(f, &mut value.position),
            Self::TechnicalEnumValue(value) => opt_ref(f, &mut value.position),
            Self::TechnicalArgument(value) => opt_ref(f, &mut value.position),
            Self::TechnicalReturnValue(value) => opt_ref(f, &mut value.position),
            Self::ProjectRoot(value) => opt_ref(f, &mut value.document),
            Self::ProjectDocument(value) => opt_ref(f, &mut value.document),
            Self::InteractionRoot(value) => {
                opt_ref(f, &mut value.system);
                opt_ref(f, &mut value.flow);
            }
            Self::InteractionSystemRoot(value) => list_ref(f, &mut value.systems),
            Self::InteractionFlowRoot(value) => {
                list_ref(f, &mut value.directories);
                list_ref(f, &mut value.flows);
            }
            Self::InteractionFlowDirectory(value) => {
                list_ref(f, &mut value.directories);
                list_ref(f, &mut value.flows);
            }
            Self::InteractionSystem(value) => list_ref(f, &mut value.top_level),
            Self::InteractionElement(value) => {
                list_ref(f, &mut value.common.children);
                topic_refs(f, &mut value.common.ui_mockups);
            }
            Self::InteractionFlow(value) => list_ref(f, &mut value.elements),
            Self::DocumentText(_)
            | Self::DocumentCode(_)
            | Self::DocumentMermaid(_)
            | Self::DocumentHtml(_)
            | Self::DocumentImage(_) => {}
        }
    }

    /// Visit every hash this object refers to without copying any of it.
    ///
    /// `for_each_reference_mut` walks the same table with `&mut`: reading the references of a
    /// `DocumentImage` there would copy its whole payload, and `gc`/`remove_objects` call this
    /// once per object in the graph.
    pub fn for_each_reference(&self, mut f: impl FnMut(&ObjectHash)) {
        let f = &mut f;
        match self {
            Self::TechnicalRoot(value) => {
                opt_ref_read(f, &value.file);
                opt_ref_read(f, &value.directory);
                opt_ref_read(f, &value.namespace);
                opt_ref_read(f, &value.system);
            }
            Self::RequirementRoot(value) => {
                opt_ref_read(f, &value.user);
                opt_ref_read(f, &value.story);
                opt_ref_read(f, &value.system);
            }
            Self::ConceptDirectory(value) => {
                opt_ref_read(f, &value.directories);
                opt_ref_read(f, &value.concepts);
            }
            Self::TechnicalSystem(value) => {
                opt_ref_read(f, &value.members);
                opt_ref_read(f, &value.modules);
                opt_ref_read(f, &value.layers);
                opt_ref_read(f, &value.constants);
                opt_ref_read(f, &value.variables);
                opt_ref_read(f, &value.position);
                topic_reads(f, &value.usage);
                topic_reads(f, &value.design_points);
            }
            Self::TechnicalModule(value) => {
                opt_ref_read(f, &value.members);
                opt_ref_read(f, &value.constants);
                opt_ref_read(f, &value.variables);
                opt_ref_read(f, &value.position);
                topic_reads(f, &value.usage);
                topic_reads(f, &value.design_points);
            }
            Self::Root(value) => {
                f(&value.technical);
                f(&value.requirement);
                f(&value.concept);
                // `root.interaction` is written by `ensure_interaction_root` and
                // readable through `arche set`/`object_attributes`; leaving it
                // out made `arche remove interaction --recursive` delete the
                // whole interaction space while the root kept pointing at the
                // deleted hash, and hid those objects from the gc walk.
                f(&value.interaction);
            }
            Self::ObjectList(value) => list_read(f, &value.items),
            Self::DocumentList(value) => list_read(f, &value.items),
            Self::DocumentParagraphList(value) => list_read(f, &value.items),
            Self::DocumentTopic(value) => f(&value.body),
            Self::Concept(_) => {}
            Self::RequirementUser(_) => {}
            Self::RequirementStory(value) => {
                opt_ref_read(f, &value.narrative);
            }
            Self::RequirementSystem(value) => {
                opt_ref_read(f, &value.modules);
                opt_ref_read(f, &value.app_form);
                opt_ref_read(f, &value.position);
            }
            Self::RequirementModule(value) => {
                opt_ref_read(f, &value.functions);
                opt_ref_read(f, &value.position);
            }
            Self::RequirementFunction(value) => {
                opt_ref_read(f, &value.position);
            }
            Self::TechnicalDirectory(value) => {
                opt_ref_read(f, &value.children);
                opt_ref_read(f, &value.position);
            }
            Self::TechnicalFile(value) => {
                opt_ref_read(f, &value.entities);
                opt_ref_read(f, &value.position);
            }
            Self::TechnicalLayer(value) => {
                opt_ref_read(f, &value.members);
                opt_ref_read(f, &value.position);
            }
            Self::TechnicalNamespace(value) => {
                opt_ref_read(f, &value.children);
                opt_ref_read(f, &value.entities);
                opt_ref_read(f, &value.constants);
                opt_ref_read(f, &value.variables);
                opt_ref_read(f, &value.position);
            }
            Self::TechnicalClass(value) => {
                opt_ref_read(f, &value.method);
                opt_ref_read(f, &value.types);
                opt_ref_read(f, &value.parts);
                opt_ref_read(f, &value.constants);
                opt_ref_read(f, &value.members);
                opt_ref_read(f, &value.properties);
                opt_ref_read(f, &value.position);
                topic_reads(f, &value.usage);
                topic_reads(f, &value.design_points);
            }
            Self::TechnicalStruct(value) => {
                opt_ref_read(f, &value.method);
                opt_ref_read(f, &value.types);
                opt_ref_read(f, &value.constants);
                opt_ref_read(f, &value.members);
                opt_ref_read(f, &value.position);
            }
            Self::TechnicalEnum(value) => {
                opt_ref_read(f, &value.values);
                opt_ref_read(f, &value.position);
            }
            Self::TechnicalInterface(value) => {
                opt_ref_read(f, &value.methods);
                opt_ref_read(f, &value.position);
                topic_reads(f, &value.usage);
                topic_reads(f, &value.design_points);
            }
            Self::TechnicalMethod(value) => {
                opt_ref_read(f, &value.position);
                opt_ref_read(f, &value.arguments);
                opt_ref_read(f, &value.return_value);
                topic_reads(f, &value.usage);
                topic_reads(f, &value.design_points);
            }
            Self::TechnicalFunction(value) => {
                opt_ref_read(f, &value.position);
                opt_ref_read(f, &value.arguments);
                opt_ref_read(f, &value.return_value);
                topic_reads(f, &value.usage);
                topic_reads(f, &value.design_points);
            }
            Self::TechnicalMixin(value) => {
                opt_ref_read(f, &value.methods);
                opt_ref_read(f, &value.types);
                opt_ref_read(f, &value.position);
                topic_reads(f, &value.usage);
                topic_reads(f, &value.design_points);
            }
            Self::TechnicalPart(value) => {
                opt_ref_read(f, &value.members);
                opt_ref_read(f, &value.methods);
                opt_ref_read(f, &value.types);
            }
            Self::TechnicalVariable(value) => opt_ref_read(f, &value.position),
            Self::TechnicalConstant(value) => opt_ref_read(f, &value.position),
            Self::TechnicalMember(value) => opt_ref_read(f, &value.position),
            Self::TechnicalProperty(value) => opt_ref_read(f, &value.position),
            Self::TechnicalEnumValue(value) => opt_ref_read(f, &value.position),
            Self::TechnicalArgument(value) => opt_ref_read(f, &value.position),
            Self::TechnicalReturnValue(value) => opt_ref_read(f, &value.position),
            Self::ProjectRoot(value) => opt_ref_read(f, &value.document),
            Self::ProjectDocument(value) => opt_ref_read(f, &value.document),
            Self::InteractionRoot(value) => {
                opt_ref_read(f, &value.system);
                opt_ref_read(f, &value.flow);
            }
            Self::InteractionSystemRoot(value) => list_read(f, &value.systems),
            Self::InteractionFlowRoot(value) => {
                list_read(f, &value.directories);
                list_read(f, &value.flows);
            }
            Self::InteractionFlowDirectory(value) => {
                list_read(f, &value.directories);
                list_read(f, &value.flows);
            }
            Self::InteractionSystem(value) => list_read(f, &value.top_level),
            Self::InteractionElement(value) => {
                list_read(f, &value.common.children);
                topic_reads(f, &value.common.ui_mockups);
            }
            Self::InteractionFlow(value) => list_read(f, &value.elements),
            Self::DocumentText(_)
            | Self::DocumentCode(_)
            | Self::DocumentMermaid(_)
            | Self::DocumentHtml(_)
            | Self::DocumentImage(_) => {}
        }
    }

    pub fn replace_reference(&mut self, old: ObjectHash, new: ObjectHash) -> bool {
        let mut changed = false;
        self.for_each_reference_mut(|value| {
            if *value == old {
                *value = new;
                changed = true;
            }
        });
        changed
    }

    pub fn parent(&self) -> SymbolHash {
        match self {
            Self::TechnicalRoot(value) => value.parent,
            Self::RequirementRoot(value) => value.parent,
            Self::ConceptDirectory(value) => value.parent,
            Self::TechnicalSystem(value) => value.parent,
            Self::TechnicalModule(value) => value.parent,
            Self::Root(_) => SymbolHash::ZERO,
            Self::ObjectList(value) => value.parent,
            Self::DocumentText(value) => value.parent,
            Self::DocumentList(value) => value.parent,
            Self::DocumentParagraphList(value) => value.parent,
            Self::DocumentTopic(value) => value.parent,
            Self::DocumentCode(value) => value.parent,
            Self::DocumentMermaid(value) => value.parent,
            Self::DocumentHtml(value) => value.parent,
            Self::DocumentImage(value) => value.parent,
            Self::Concept(value) => value.parent,
            Self::RequirementUser(value) => value.parent,
            Self::RequirementStory(value) => value.parent,
            Self::RequirementSystem(value) => value.parent,
            Self::RequirementModule(value) => value.parent,
            Self::RequirementFunction(value) => value.parent,
            Self::TechnicalDirectory(value) => value.parent,
            Self::TechnicalFile(value) => value.parent,
            Self::TechnicalLayer(value) => value.parent,
            Self::TechnicalNamespace(value) => value.parent,
            Self::TechnicalClass(value) => value.parent,
            Self::TechnicalStruct(value) => value.parent,
            Self::TechnicalEnum(value) => value.parent,
            Self::TechnicalInterface(value) => value.parent,
            Self::TechnicalMethod(value) => value.parent,
            Self::TechnicalFunction(value) => value.parent,
            Self::TechnicalMixin(value) => value.parent,
            Self::TechnicalPart(value) => value.parent,
            Self::TechnicalVariable(value) => value.parent,
            Self::TechnicalConstant(value) => value.parent,
            Self::TechnicalMember(value) => value.parent,
            Self::TechnicalProperty(value) => value.parent,
            Self::TechnicalEnumValue(value) => value.parent,
            Self::TechnicalArgument(value) => value.parent,
            Self::TechnicalReturnValue(value) => value.parent,
            Self::ProjectRoot(value) => value.parent,
            Self::ProjectDocument(value) => value.parent,
            Self::InteractionRoot(value) => value.parent,
            Self::InteractionSystemRoot(value) => value.parent,
            Self::InteractionFlowRoot(value) => value.parent,
            Self::InteractionSystem(value) => value.parent,
            Self::InteractionElement(value) => value.common.parent,
            Self::InteractionFlow(value) => value.parent,
            Self::InteractionFlowDirectory(value) => value.parent,
        }
    }

    pub fn references(&self) -> Vec<ObjectHash> {
        let mut references = Vec::new();
        self.for_each_reference(|value| references.push(*value));
        references
    }

    pub fn name(&self) -> SymbolHash {
        match self {
            Self::TechnicalRoot(value) => value.name,
            Self::RequirementRoot(value) => value.name,
            Self::ConceptDirectory(value) => value.name,
            Self::TechnicalSystem(value) => value.name,
            Self::TechnicalModule(value) => value.name,
            Self::Root(value) => value.name,
            Self::ObjectList(value) => value.name,
            Self::DocumentText(value) => value.name,
            Self::DocumentList(value) => value.name,
            Self::DocumentParagraphList(value) => value.name,
            Self::DocumentTopic(value) => value.name,
            Self::DocumentCode(value) => value.name,
            Self::DocumentMermaid(value) => value.name,
            Self::DocumentHtml(value) => value.name,
            Self::DocumentImage(value) => value.name,
            Self::Concept(value) => value.name,
            Self::RequirementUser(value) => value.name,
            Self::RequirementStory(value) => value.name,
            Self::RequirementSystem(value) => value.name,
            Self::RequirementModule(value) => value.name,
            Self::RequirementFunction(value) => value.name,
            Self::TechnicalDirectory(value) => value.name,
            Self::TechnicalFile(value) => value.name,
            Self::TechnicalLayer(value) => value.name,
            Self::TechnicalNamespace(value) => value.name,
            Self::TechnicalClass(value) => value.name,
            Self::TechnicalStruct(value) => value.name,
            Self::TechnicalEnum(value) => value.name,
            Self::TechnicalInterface(value) => value.name,
            Self::TechnicalMethod(value) => value.name,
            Self::TechnicalFunction(value) => value.name,
            Self::TechnicalMixin(value) => value.name,
            Self::TechnicalPart(value) => value.name,
            Self::TechnicalVariable(value) => value.name,
            Self::TechnicalConstant(value) => value.name,
            Self::TechnicalMember(value) => value.name,
            Self::TechnicalProperty(value) => value.name,
            Self::TechnicalEnumValue(value) => value.name,
            Self::TechnicalArgument(value) => value.name,
            Self::TechnicalReturnValue(value) => value.name,
            Self::ProjectRoot(value) => value.name,
            Self::ProjectDocument(value) => value.name,
            Self::InteractionRoot(value) => value.name,
            Self::InteractionSystemRoot(value) => value.name,
            Self::InteractionFlowRoot(value) => value.name,
            Self::InteractionSystem(value) => value.name,
            Self::InteractionElement(value) => value.common.name,
            Self::InteractionFlow(value) => value.name,
            Self::InteractionFlowDirectory(value) => value.name,
        }
    }
}

fn opt_ref_read(f: &mut impl FnMut(&ObjectHash), field: &ObjectHash) {
    if !field.is_zero() {
        f(field);
    }
}

fn list_read(f: &mut impl FnMut(&ObjectHash), items: &[ObjectHash]) {
    for value in items {
        f(value);
    }
}

fn topic_reads(f: &mut impl FnMut(&ObjectHash), topics: &TopicList) {
    for topic in &topics.items {
        if let Some(image) = &topic.image {
            f(image);
        }
    }
}

fn opt_ref(f: &mut impl FnMut(&mut ObjectHash), field: &mut ObjectHash) {
    if !field.is_zero() {
        f(field);
    }
}

fn list_ref(f: &mut impl FnMut(&mut ObjectHash), items: &mut Vec<ObjectHash>) {
    for value in items {
        f(value);
    }
}

fn topic_refs(f: &mut impl FnMut(&mut ObjectHash), topics: &mut TopicList) {
    for topic in &mut topics.items {
        if let Some(image) = &mut topic.image {
            f(image);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A field the structure holds is a field the table answers about: a required field the
    /// table forgot was reported missing for every element that had filled it in, and a
    /// tooltip's `anchor` was exactly that (it is required by `help/interaction-tooltip.md`).
    #[test]
    fn every_field_a_kind_holds_is_a_field_the_table_answers_about() {
        let tooltip = InteractionElementData::Tooltip(InteractionTooltipData {
            anchor: "interaction/system/sys/page/button".to_owned(),
        });
        assert!(
            tooltip.has_field("anchor"),
            "a filled anchor was not filled"
        );
        assert!(
            !InteractionElementData::Tooltip(InteractionTooltipData::default()).has_field("anchor")
        );
        assert!(
            !tooltip.has_field("text"),
            "a name this kind does not have was answered as a field"
        );

        // Fields the table used to leave out, one of each shape.
        let upload = InteractionElementData::FileUpload(InteractionFileUploadData {
            accept: vec!["image/png".to_owned()],
            ..Default::default()
        });
        assert!(upload.has_field("accept"));
        assert!(!upload.has_field("max_size"), "an absent option was filled");

        let divider = InteractionElementData::Divider(InteractionDividerData {
            orientation: Some("horizontal".to_owned()),
        });
        assert!(divider.has_field("orientation"));

        let command = InteractionElementData::Command(InteractionCommandData {
            parameters: Vec::new(),
            subcommands: vec!["open".to_owned()],
        });
        assert!(!command.has_field("parameters"));
        assert!(command.has_field("subcommands"));

        // The two fields whose value is not a string keep the answers they had.
        assert!(
            InteractionElementData::Slider(InteractionSliderData::default()).has_field("min"),
            "a numeric bound of zero was not filled"
        );
        assert!(
            !InteractionElementData::Pagination(InteractionPaginationData::default())
                .has_field("page_size")
        );
        assert!(
            InteractionElementData::Pagination(InteractionPaginationData { page_size: 20 })
                .has_field("page_size")
        );
    }
}
