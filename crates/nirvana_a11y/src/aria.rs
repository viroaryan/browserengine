//! W3C ARIA 1.2 Role Taxonomy, HTML-AAM 1.0 Implicit Role Mapping,
//! ARIA States & Properties, and W3C AccName 1.2 Accessible Name & Description Engine.
//!
//! Implements:
//! - W3C WAI-ARIA 1.2 (<https://www.w3.org/TR/wai-aria-1.2/>)
//! - W3C HTML Accessibility API Mappings 1.0 (<https://www.w3.org/TR/html-aam-1.0/>)
//! - W3C Accessible Name and Description Computation 1.2 (<https://www.w3.org/TR/accname-1.2/>)

use std::collections::HashSet;

use nirvana_dom::node::{Namespace, NodeData, NodeId, NodeType};
use nirvana_dom::tree::DomTree;

// ============================================================================
// ARIA 1.2 Role Categories & Role Taxonomy (85+ concrete roles)
// ============================================================================

/// High-level WAI-ARIA 1.2 role taxonomy categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoleCategory {
    /// Page landmark regions (`banner`, `main`, `navigation`, `complementary`, etc.).
    Landmark,
    /// Standalone interactive widgets (`button`, `checkbox`, `link`, `slider`, etc.).
    Widget,
    /// Composite interactive widgets managing focusable descendants (`combobox`, `grid`, `menu`, `tablist`, etc.).
    CompositeWidget,
    /// Document structure roles (`article`, `heading`, `list`, `paragraph`, `img`, etc.).
    DocumentStructure,
    /// Live region roles (`alert`, `log`, `marquee`, `status`, `timer`).
    LiveRegion,
    /// Window / dialog roles (`alertdialog`, `dialog`).
    Window,
    /// Tabular data roles (`table`, `row`, `rowgroup`, `cell`, `columnheader`, `rowheader`).
    Table,
    /// Generic container or root (`generic`, `document`, `application`, `none`, `presentation`).
    Generic,
    /// Graphics-ARIA roles (`graphics-document`, `graphics-object`, `graphics-symbol`).
    Graphics,
}

/// Complete W3C WAI-ARIA 1.2 concrete role taxonomy (plus Graphics-ARIA 1.0 & internal `StaticText`/`RootWebArea`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AriaRole {
    // -- Root / Document / Generic / Presentation --
    /// Root web document area (mapped from `NodeData::Document`).
    RootWebArea,
    /// Inline or block static text node.
    StaticText,
    /// Generic nameless container (`<div>`, `<span>`, etc.).
    #[default]
    Generic,
    /// Explicitly removed from accessibility semantics (`role="none"`).
    None,
    /// Explicitly removed from accessibility semantics (`role="presentation"`).
    Presentation,
    /// Web application region (`role="application"`).
    Application,
    /// Document region (`role="document"`).
    Document,

    // -- Landmark Roles (8) --
    Banner,
    Complementary,
    ContentInfo,
    Form,
    Main,
    Navigation,
    Region,
    Search,

    // -- Standalone Widget Roles (21) --
    Button,
    Checkbox,
    GridCell,
    Link,
    MenuItem,
    MenuItemCheckbox,
    MenuItemRadio,
    Option,
    ProgressBar,
    Radio,
    Scrollbar,
    Searchbox,
    Separator,
    Slider,
    Spinbutton,
    Switch,
    Tab,
    TabPanel,
    Textbox,
    Tooltip,
    TreeItem,

    // -- Composite Widget Roles (10) --
    Combobox,
    Grid,
    Listbox,
    Menu,
    MenuBar,
    RadioGroup,
    TabList,
    Tree,
    TreeGrid,
    Toolbar,

    // -- Window Roles (2) --
    AlertDialog,
    Dialog,

    // -- Live Region Roles (5) --
    Alert,
    Log,
    Marquee,
    Status,
    Timer,

    // -- Table Roles (6) --
    Table,
    Row,
    RowGroup,
    Cell,
    ColumnHeader,
    RowHeader,

    // -- Document Structure Roles (34) --
    Article,
    AssociationList,
    AssociationListItemKey,
    AssociationListItemValue,
    Blockquote,
    Caption,
    Code,
    Definition,
    Deletion,
    Directory,
    Emphasis,
    Feed,
    Figure,
    Group,
    Heading,
    Img,
    Insertion,
    List,
    ListItem,
    Mark,
    Math,
    Meter,
    Note,
    Paragraph,
    Strong,
    Subscript,
    Suggestion,
    Superscript,
    Term,
    Time,
    // -- Graphics-ARIA 1.0 Roles (3) --
    GraphicsDocument,
    GraphicsObject,
    GraphicsSymbol,
}

impl AriaRole {
    /// Parses a single WAI-ARIA 1.2 role token (case-insensitive per HTML integration).
    /// Abstract ARIA roles (`command`, `composite`, `input`, `landmark`, `range`, `roletype`,
    /// `section`, `sectionhead`, `select`, `structure`, `widget`, `window`) are intentionally
    /// rejected per WAI-ARIA 1.2 §5.2.
    pub fn from_token(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            // Landmarks
            "banner" => Some(Self::Banner),
            "complementary" => Some(Self::Complementary),
            "contentinfo" => Some(Self::ContentInfo),
            "form" => Some(Self::Form),
            "main" => Some(Self::Main),
            "navigation" => Some(Self::Navigation),
            "region" => Some(Self::Region),
            "search" => Some(Self::Search),

            // Standalone widgets
            "button" => Some(Self::Button),
            "checkbox" => Some(Self::Checkbox),
            "gridcell" => Some(Self::GridCell),
            "link" => Some(Self::Link),
            "menuitem" => Some(Self::MenuItem),
            "menuitemcheckbox" => Some(Self::MenuItemCheckbox),
            "menuitemradio" => Some(Self::MenuItemRadio),
            "option" => Some(Self::Option),
            "progressbar" => Some(Self::ProgressBar),
            "radio" => Some(Self::Radio),
            "scrollbar" => Some(Self::Scrollbar),
            "searchbox" => Some(Self::Searchbox),
            "separator" => Some(Self::Separator),
            "slider" => Some(Self::Slider),
            "spinbutton" => Some(Self::Spinbutton),
            "switch" => Some(Self::Switch),
            "tab" => Some(Self::Tab),
            "tabpanel" => Some(Self::TabPanel),
            "textbox" => Some(Self::Textbox),
            "tooltip" => Some(Self::Tooltip),
            "treeitem" => Some(Self::TreeItem),

            // Composite widgets
            "combobox" => Some(Self::Combobox),
            "grid" => Some(Self::Grid),
            "listbox" => Some(Self::Listbox),
            "menu" => Some(Self::Menu),
            "menubar" => Some(Self::MenuBar),
            "radiogroup" => Some(Self::RadioGroup),
            "tablist" => Some(Self::TabList),
            "toolbar" => Some(Self::Toolbar),
            "tree" => Some(Self::Tree),
            "treegrid" => Some(Self::TreeGrid),

            // Windows
            "alertdialog" => Some(Self::AlertDialog),
            "dialog" => Some(Self::Dialog),

            // Live regions
            "alert" => Some(Self::Alert),
            "log" => Some(Self::Log),
            "marquee" => Some(Self::Marquee),
            "status" => Some(Self::Status),
            "timer" => Some(Self::Timer),

            // Table roles
            "table" => Some(Self::Table),
            "row" => Some(Self::Row),
            "rowgroup" => Some(Self::RowGroup),
            "cell" => Some(Self::Cell),
            "columnheader" => Some(Self::ColumnHeader),
            "rowheader" => Some(Self::RowHeader),

            // Document structure roles
            "application" => Some(Self::Application),
            "article" => Some(Self::Article),
            "associationlist" => Some(Self::AssociationList),
            "associationlistitemkey" => Some(Self::AssociationListItemKey),
            "associationlistitemvalue" => Some(Self::AssociationListItemValue),
            "blockquote" => Some(Self::Blockquote),
            "caption" => Some(Self::Caption),
            "code" => Some(Self::Code),
            "definition" => Some(Self::Definition),
            "deletion" => Some(Self::Deletion),
            "directory" => Some(Self::Directory),
            "document" => Some(Self::Document),
            "emphasis" => Some(Self::Emphasis),
            "feed" => Some(Self::Feed),
            "figure" => Some(Self::Figure),
            "generic" => Some(Self::Generic),
            "group" => Some(Self::Group),
            "heading" => Some(Self::Heading),
            "img" | "image" => Some(Self::Img),
            "insertion" => Some(Self::Insertion),
            "list" => Some(Self::List),
            "listitem" => Some(Self::ListItem),
            "mark" => Some(Self::Mark),
            "math" => Some(Self::Math),
            "meter" => Some(Self::Meter),
            "none" => Some(Self::None),
            "note" => Some(Self::Note),
            "paragraph" => Some(Self::Paragraph),
            "presentation" => Some(Self::Presentation),
            "strong" => Some(Self::Strong),
            "subscript" => Some(Self::Subscript),
            "suggestion" => Some(Self::Suggestion),
            "superscript" => Some(Self::Superscript),
            "term" => Some(Self::Term),
            "time" => Some(Self::Time),

            // Graphics-ARIA 1.0
            "graphics-document" => Some(Self::GraphicsDocument),
            "graphics-object" => Some(Self::GraphicsObject),
            "graphics-symbol" => Some(Self::GraphicsSymbol),

            _ => None,
        }
    }

    /// Parses a whitespace-separated `role` attribute per WAI-ARIA 1.2 §8.1:
    /// returns the first recognized non-abstract concrete role in the token list.
    pub fn parse_role_attr(attr: &str) -> Option<Self> {
        for token in attr.split_ascii_whitespace() {
            if let Some(role) = Self::from_token(token) {
                return Some(role);
            }
        }
        None
    }

    /// Returns the canonical WAI-ARIA 1.2 role name string.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::RootWebArea => "rootWebArea",
            Self::StaticText => "staticText",
            Self::Generic => "generic",
            Self::None => "none",
            Self::Presentation => "presentation",
            Self::Application => "application",
            Self::Document => "document",
            Self::Banner => "banner",
            Self::Complementary => "complementary",
            Self::ContentInfo => "contentinfo",
            Self::Form => "form",
            Self::Main => "main",
            Self::Navigation => "navigation",
            Self::Region => "region",
            Self::Search => "search",
            Self::Button => "button",
            Self::Checkbox => "checkbox",
            Self::GridCell => "gridcell",
            Self::Link => "link",
            Self::MenuItem => "menuitem",
            Self::MenuItemCheckbox => "menuitemcheckbox",
            Self::MenuItemRadio => "menuitemradio",
            Self::Option => "option",
            Self::ProgressBar => "progressbar",
            Self::Radio => "radio",
            Self::Scrollbar => "scrollbar",
            Self::Searchbox => "searchbox",
            Self::Separator => "separator",
            Self::Slider => "slider",
            Self::Spinbutton => "spinbutton",
            Self::Switch => "switch",
            Self::Tab => "tab",
            Self::TabPanel => "tabpanel",
            Self::Textbox => "textbox",
            Self::Tooltip => "tooltip",
            Self::TreeItem => "treeitem",
            Self::Combobox => "combobox",
            Self::Grid => "grid",
            Self::Listbox => "listbox",
            Self::Menu => "menu",
            Self::MenuBar => "menubar",
            Self::RadioGroup => "radiogroup",
            Self::TabList => "tablist",
            Self::Toolbar => "toolbar",
            Self::Tree => "tree",
            Self::TreeGrid => "treegrid",
            Self::AlertDialog => "alertdialog",
            Self::Dialog => "dialog",
            Self::Alert => "alert",
            Self::Log => "log",
            Self::Marquee => "marquee",
            Self::Status => "status",
            Self::Timer => "timer",
            Self::Table => "table",
            Self::Row => "row",
            Self::RowGroup => "rowgroup",
            Self::Cell => "cell",
            Self::ColumnHeader => "columnheader",
            Self::RowHeader => "rowheader",
            Self::Article => "article",
            Self::AssociationList => "associationlist",
            Self::AssociationListItemKey => "associationlistitemkey",
            Self::AssociationListItemValue => "associationlistitemvalue",
            Self::Blockquote => "blockquote",
            Self::Caption => "caption",
            Self::Code => "code",
            Self::Definition => "definition",
            Self::Deletion => "deletion",
            Self::Directory => "directory",
            Self::Emphasis => "emphasis",
            Self::Feed => "feed",
            Self::Figure => "figure",
            Self::Group => "group",
            Self::Heading => "heading",
            Self::Img => "img",
            Self::Insertion => "insertion",
            Self::List => "list",
            Self::ListItem => "listitem",
            Self::Mark => "mark",
            Self::Math => "math",
            Self::Meter => "meter",
            Self::Note => "note",
            Self::Paragraph => "paragraph",
            Self::Strong => "strong",
            Self::Subscript => "subscript",
            Self::Suggestion => "suggestion",
            Self::Superscript => "superscript",
            Self::Term => "term",
            Self::Time => "time",
            Self::GraphicsDocument => "graphics-document",
            Self::GraphicsObject => "graphics-object",
            Self::GraphicsSymbol => "graphics-symbol",
        }
    }

    /// Returns all concrete WAI-ARIA 1.2 role variants (excluding internal `RootWebArea` and `StaticText`).
    pub const fn all_aria_roles() -> &'static [Self] {
        &[
            Self::Generic,
            Self::None,
            Self::Presentation,
            Self::Application,
            Self::Document,
            Self::Banner,
            Self::Complementary,
            Self::ContentInfo,
            Self::Form,
            Self::Main,
            Self::Navigation,
            Self::Region,
            Self::Search,
            Self::Button,
            Self::Checkbox,
            Self::GridCell,
            Self::Link,
            Self::MenuItem,
            Self::MenuItemCheckbox,
            Self::MenuItemRadio,
            Self::Option,
            Self::ProgressBar,
            Self::Radio,
            Self::Scrollbar,
            Self::Searchbox,
            Self::Separator,
            Self::Slider,
            Self::Spinbutton,
            Self::Switch,
            Self::Tab,
            Self::TabPanel,
            Self::Textbox,
            Self::Tooltip,
            Self::TreeItem,
            Self::Combobox,
            Self::Grid,
            Self::Listbox,
            Self::Menu,
            Self::MenuBar,
            Self::RadioGroup,
            Self::TabList,
            Self::Toolbar,
            Self::Tree,
            Self::TreeGrid,
            Self::AlertDialog,
            Self::Dialog,
            Self::Alert,
            Self::Log,
            Self::Marquee,
            Self::Status,
            Self::Timer,
            Self::Table,
            Self::Row,
            Self::RowGroup,
            Self::Cell,
            Self::ColumnHeader,
            Self::RowHeader,
            Self::Article,
            Self::AssociationList,
            Self::AssociationListItemKey,
            Self::AssociationListItemValue,
            Self::Blockquote,
            Self::Caption,
            Self::Code,
            Self::Definition,
            Self::Deletion,
            Self::Directory,
            Self::Emphasis,
            Self::Feed,
            Self::Figure,
            Self::Group,
            Self::Heading,
            Self::Img,
            Self::Insertion,
            Self::List,
            Self::ListItem,
            Self::Mark,
            Self::Math,
            Self::Meter,
            Self::Note,
            Self::Paragraph,
            Self::Strong,
            Self::Subscript,
            Self::Suggestion,
            Self::Superscript,
            Self::Term,
            Self::Time,
            Self::GraphicsDocument,
            Self::GraphicsObject,
            Self::GraphicsSymbol,
        ]
    }

    /// Returns the taxonomy category of this role.
    pub const fn category(&self) -> RoleCategory {
        match self {
            Self::Banner
            | Self::Complementary
            | Self::ContentInfo
            | Self::Form
            | Self::Main
            | Self::Navigation
            | Self::Region
            | Self::Search => RoleCategory::Landmark,

            Self::Button
            | Self::Checkbox
            | Self::GridCell
            | Self::Link
            | Self::MenuItem
            | Self::MenuItemCheckbox
            | Self::MenuItemRadio
            | Self::Option
            | Self::ProgressBar
            | Self::Radio
            | Self::Scrollbar
            | Self::Searchbox
            | Self::Separator
            | Self::Slider
            | Self::Spinbutton
            | Self::Switch
            | Self::Tab
            | Self::TabPanel
            | Self::Textbox
            | Self::Tooltip
            | Self::TreeItem => RoleCategory::Widget,

            Self::Combobox
            | Self::Grid
            | Self::Listbox
            | Self::Menu
            | Self::MenuBar
            | Self::RadioGroup
            | Self::TabList
            | Self::Toolbar
            | Self::Tree
            | Self::TreeGrid => RoleCategory::CompositeWidget,

            Self::AlertDialog | Self::Dialog => RoleCategory::Window,

            Self::Alert | Self::Log | Self::Marquee | Self::Status | Self::Timer => {
                RoleCategory::LiveRegion
            }

            Self::Table
            | Self::Row
            | Self::RowGroup
            | Self::Cell
            | Self::ColumnHeader
            | Self::RowHeader => RoleCategory::Table,

            Self::GraphicsDocument | Self::GraphicsObject | Self::GraphicsSymbol => {
                RoleCategory::Graphics
            }

            Self::RootWebArea
            | Self::StaticText
            | Self::Generic
            | Self::None
            | Self::Presentation
            | Self::Application
            | Self::Document => RoleCategory::Generic,

            Self::Article
            | Self::AssociationList
            | Self::AssociationListItemKey
            | Self::AssociationListItemValue
            | Self::Blockquote
            | Self::Caption
            | Self::Code
            | Self::Definition
            | Self::Deletion
            | Self::Directory
            | Self::Emphasis
            | Self::Feed
            | Self::Figure
            | Self::Group
            | Self::Heading
            | Self::Img
            | Self::Insertion
            | Self::List
            | Self::ListItem
            | Self::Mark
            | Self::Math
            | Self::Meter
            | Self::Note
            | Self::Paragraph
            | Self::Strong
            | Self::Subscript
            | Self::Suggestion
            | Self::Superscript
            | Self::Term
            | Self::Time => RoleCategory::DocumentStructure,
        }
    }

    /// True if this role is a WAI-ARIA 1.2 landmark region.
    #[inline]
    pub const fn is_landmark(&self) -> bool {
        matches!(self.category(), RoleCategory::Landmark)
    }

    /// True if this role is a standalone or composite widget.
    #[inline]
    pub const fn is_widget(&self) -> bool {
        matches!(
            self.category(),
            RoleCategory::Widget | RoleCategory::CompositeWidget
        )
    }

    /// True if this role represents an interactive control a user can activate, toggle, or edit.
    pub const fn is_interactive(&self) -> bool {
        matches!(
            *self,
            Self::Button
                | Self::Checkbox
                | Self::Combobox
                | Self::GridCell
                | Self::Link
                | Self::Listbox
                | Self::Menu
                | Self::MenuBar
                | Self::MenuItem
                | Self::MenuItemCheckbox
                | Self::MenuItemRadio
                | Self::Option
                | Self::Radio
                | Self::Scrollbar
                | Self::Searchbox
                | Self::Slider
                | Self::Spinbutton
                | Self::Switch
                | Self::Tab
                | Self::Textbox
                | Self::Tree
                | Self::TreeGrid
                | Self::TreeItem
        )
    }

    /// True if this role is an implicit live region.
    #[inline]
    pub const fn is_live_region(&self) -> bool {
        matches!(self.category(), RoleCategory::LiveRegion)
    }

    /// True if this role belongs to a table or grid structure.
    #[inline]
    pub const fn is_table_related(&self) -> bool {
        matches!(
            self,
            Self::Table
                | Self::Grid
                | Self::TreeGrid
                | Self::Row
                | Self::RowGroup
                | Self::Cell
                | Self::GridCell
                | Self::ColumnHeader
                | Self::RowHeader
        )
    }

    /// True if this role is `none` or `presentation`.
    #[inline]
    pub const fn is_presentational(&self) -> bool {
        matches!(self, Self::None | Self::Presentation)
    }

    /// True if this role represents a numeric range (`meter`, `progressbar`, `scrollbar`, `slider`, `spinbutton`).
    #[inline]
    pub const fn is_range(&self) -> bool {
        matches!(
            self,
            Self::Meter | Self::ProgressBar | Self::Scrollbar | Self::Slider | Self::Spinbutton
        )
    }

    /// True if this role supports accessible name computation from descendant content
    /// (WAI-ARIA 1.2 "Name From: contents").
    pub const fn supports_name_from_content(&self) -> bool {
        matches!(
            *self,
            Self::Button
                | Self::Cell
                | Self::Checkbox
                | Self::ColumnHeader
                | Self::GridCell
                | Self::Heading
                | Self::Link
                | Self::MenuItem
                | Self::MenuItemCheckbox
                | Self::MenuItemRadio
                | Self::Option
                | Self::Radio
                | Self::Row
                | Self::RowHeader
                | Self::Switch
                | Self::Tab
                | Self::Tooltip
                | Self::TreeItem
                | Self::Caption
        )
    }

    /// True if WAI-ARIA 1.2 explicitly prohibits naming on this role ("Name From: prohibited").
    pub const fn prohibits_naming(&self) -> bool {
        matches!(
            self,
            Self::Caption
                | Self::Code
                | Self::Definition
                | Self::Deletion
                | Self::Emphasis
                | Self::Generic
                | Self::Insertion
                | Self::Mark
                | Self::None
                | Self::Paragraph
                | Self::Presentation
                | Self::Strong
                | Self::Subscript
                | Self::Suggestion
                | Self::Superscript
                | Self::Term
                | Self::Time
        )
    }

    /// True if WAI-ARIA 1.2 specifies "Children Presentational: True" for this role
    /// (descendants are exposed only for text/name, not as semantic child nodes).
    pub const fn children_are_presentational(&self) -> bool {
        matches!(
            *self,
            Self::Button
                | Self::Checkbox
                | Self::Img
                | Self::Math
                | Self::MenuItemCheckbox
                | Self::MenuItemRadio
                | Self::Meter
                | Self::Option
                | Self::ProgressBar
                | Self::Radio
                | Self::Scrollbar
                | Self::Separator
                | Self::Slider
                | Self::Switch
                | Self::Tab
                | Self::GraphicsSymbol
        )
    }

    /// True if this role supports `aria-checked`.
    pub const fn supports_checked(&self) -> bool {
        matches!(
            self,
            Self::Checkbox
                | Self::MenuItemCheckbox
                | Self::MenuItemRadio
                | Self::Option
                | Self::Radio
                | Self::Switch
                | Self::TreeItem
        )
    }

    /// True if this role supports `aria-selected`.
    pub const fn supports_selected(&self) -> bool {
        matches!(
            self,
            Self::ColumnHeader
                | Self::GridCell
                | Self::Option
                | Self::Row
                | Self::RowHeader
                | Self::Tab
                | Self::TreeItem
        )
    }

    /// True if this role supports `aria-expanded`.
    pub const fn supports_expanded(&self) -> bool {
        matches!(
            self,
            Self::Application
                | Self::Button
                | Self::Checkbox
                | Self::Combobox
                | Self::GridCell
                | Self::Link
                | Self::Listbox
                | Self::MenuItem
                | Self::MenuItemCheckbox
                | Self::MenuItemRadio
                | Self::Row
                | Self::RowHeader
                | Self::Switch
                | Self::Tab
                | Self::TreeItem
                | Self::ColumnHeader
        )
    }

    /// Default implicit `aria-live` politeness for live-region roles per WAI-ARIA 1.2.
    pub const fn default_live_politeness(&self) -> LivePoliteness {
        match self {
            Self::Alert => LivePoliteness::Assertive,
            Self::Log | Self::Status => LivePoliteness::Polite,
            Self::Marquee | Self::Timer => LivePoliteness::Off,
            _ => LivePoliteness::Off,
        }
    }

    /// Default implicit `aria-atomic` value for live-region roles per WAI-ARIA 1.2.
    pub const fn default_atomic(&self) -> bool {
        matches!(self, Self::Alert | Self::Status)
    }

    /// Default implicit `aria-orientation` value per WAI-ARIA 1.2.
    pub const fn default_orientation(&self) -> Option<AriaOrientation> {
        match self {
            Self::MenuBar
            | Self::Separator
            | Self::Slider
            | Self::TabList
            | Self::Toolbar => Some(AriaOrientation::Horizontal),
            Self::Listbox | Self::Menu | Self::Scrollbar | Self::Tree => {
                Some(AriaOrientation::Vertical)
            }
            _ => None,
        }
    }

    /// Required owned child roles per WAI-ARIA 1.2.
    pub const fn required_owned_roles(&self) -> &'static [Self] {
        match self {
            Self::Feed => &[Self::Article],
            Self::Grid | Self::Table | Self::TreeGrid => &[Self::Row, Self::RowGroup],
            Self::List => &[Self::ListItem, Self::Group],
            Self::Listbox => &[Self::Option, Self::Group],
            Self::Menu | Self::MenuBar => &[
                Self::MenuItem,
                Self::MenuItemCheckbox,
                Self::MenuItemRadio,
                Self::Group,
            ],
            Self::RadioGroup => &[Self::Radio],
            Self::Row => &[Self::Cell, Self::ColumnHeader, Self::GridCell, Self::RowHeader],
            Self::RowGroup => &[Self::Row],
            Self::TabList => &[Self::Tab],
            Self::Tree => &[Self::TreeItem, Self::Group],
            _ => &[],
        }
    }

    /// Required context parent roles per WAI-ARIA 1.2.
    pub const fn required_context_roles(&self) -> &'static [Self] {
        match self {
            Self::Caption => &[Self::Figure, Self::Grid, Self::Table, Self::TreeGrid],
            Self::Cell | Self::ColumnHeader | Self::RowHeader => &[Self::Row],
            Self::GridCell => &[Self::Row],
            Self::ListItem => &[Self::List, Self::Group],
            Self::MenuItem | Self::MenuItemCheckbox | Self::MenuItemRadio => {
                &[Self::Group, Self::Menu, Self::MenuBar]
            }
            Self::Option => &[Self::Group, Self::Listbox],
            Self::Row => &[Self::Grid, Self::RowGroup, Self::Table, Self::TreeGrid],
            Self::RowGroup => &[Self::Grid, Self::Table, Self::TreeGrid],
            Self::Tab => &[Self::TabList],
            Self::TreeItem => &[Self::Group, Self::Tree],
            _ => &[],
        }
    }
}

// ============================================================================
// ARIA 1.2 States & Properties
// ============================================================================

/// Tri-state value used by `aria-checked` and `aria-pressed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TriState {
    #[default]
    Undefined,
    False,
    True,
    Mixed,
}

impl TriState {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "true" => Self::True,
            "false" => Self::False,
            "mixed" => Self::Mixed,
            _ => Self::Undefined,
        }
    }

    pub const fn is_checked_or_pressed(&self) -> bool {
        matches!(self, Self::True)
    }

    pub const fn is_defined(&self) -> bool {
        !matches!(self, Self::Undefined)
    }

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Undefined => "undefined",
            Self::False => "false",
            Self::True => "true",
            Self::Mixed => "mixed",
        }
    }
}

/// `aria-invalid` attribute state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AriaInvalid {
    #[default]
    False,
    True,
    Grammar,
    Spelling,
}

impl AriaInvalid {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "false" => Self::False,
            "grammar" => Self::Grammar,
            "spelling" => Self::Spelling,
            // Per ARIA 1.2 §6.6, any other non-empty token is treated as "true".
            _ => Self::True,
        }
    }

    #[inline]
    pub const fn is_invalid(&self) -> bool {
        !matches!(self, Self::False)
    }

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::False => "false",
            Self::True => "true",
            Self::Grammar => "grammar",
            Self::Spelling => "spelling",
        }
    }
}

/// `aria-current` attribute state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AriaCurrent {
    #[default]
    False,
    True,
    Page,
    Step,
    Location,
    Date,
    Time,
}

impl AriaCurrent {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "false" => Self::False,
            "page" => Self::Page,
            "step" => Self::Step,
            "location" => Self::Location,
            "date" => Self::Date,
            "time" => Self::Time,
            _ => Self::True,
        }
    }

    pub const fn is_current(&self) -> bool {
        !matches!(self, Self::False)
    }

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::False => "false",
            Self::True => "true",
            Self::Page => "page",
            Self::Step => "step",
            Self::Location => "location",
            Self::Date => "date",
            Self::Time => "time",
        }
    }
}

/// `aria-live` politeness level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LivePoliteness {
    #[default]
    Off,
    Polite,
    Assertive,
}

impl LivePoliteness {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "polite" => Some(Self::Polite),
            "assertive" => Some(Self::Assertive),
            _ => None,
        }
    }

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Polite => "polite",
            Self::Assertive => "assertive",
        }
    }
}

/// `aria-relevant` change notifications bitset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveRelevant {
    pub additions: bool,
    pub removals: bool,
    pub text: bool,
}

impl Default for LiveRelevant {
    fn default() -> Self {
        // Per ARIA 1.2, default is `additions text`.
        Self {
            additions: true,
            removals: false,
            text: true,
        }
    }
}

impl LiveRelevant {
    pub fn parse(raw: &str) -> Self {
        let mut out = Self {
            additions: false,
            removals: false,
            text: false,
        };
        let mut any = false;
        for token in raw.split_ascii_whitespace() {
            match token.to_ascii_lowercase().as_str() {
                "all" => {
                    return Self {
                        additions: true,
                        removals: true,
                        text: true,
                    };
                }
                "additions" => {
                    out.additions = true;
                    any = true;
                }
                "removals" => {
                    out.removals = true;
                    any = true;
                }
                "text" => {
                    out.text = true;
                    any = true;
                }
                _ => {}
            }
        }
        if any { out } else { Self::default() }
    }
}

/// `aria-autocomplete` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AriaAutocomplete {
    #[default]
    None,
    Inline,
    List,
    Both,
}

impl AriaAutocomplete {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "inline" => Self::Inline,
            "list" => Self::List,
            "both" => Self::Both,
            _ => Self::None,
        }
    }
}

/// `aria-haspopup` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AriaHasPopup {
    #[default]
    False,
    Menu,
    Listbox,
    Tree,
    Grid,
    Dialog,
}

impl AriaHasPopup {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "menu" => Self::Menu,
            "listbox" => Self::Listbox,
            "tree" => Self::Tree,
            "grid" => Self::Grid,
            "dialog" => Self::Dialog,
            _ => Self::False,
        }
    }
}

/// `aria-orientation` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AriaOrientation {
    Horizontal,
    Vertical,
}

impl AriaOrientation {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "horizontal" => Some(Self::Horizontal),
            "vertical" => Some(Self::Vertical),
            _ => None,
        }
    }
}

/// `aria-sort` property for table/grid headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AriaSort {
    #[default]
    None,
    Ascending,
    Descending,
    Other,
}

impl AriaSort {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ascending" => Self::Ascending,
            "descending" => Self::Descending,
            "other" => Self::Other,
            _ => Self::None,
        }
    }
}

/// Complete set of resolved ARIA 1.2 states and properties on an accessibility node.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AriaStates {
    pub checked: TriState,
    pub pressed: TriState,
    pub expanded: Option<bool>,
    pub selected: Option<bool>,
    pub disabled: bool,
    pub hidden: bool,
    pub invalid: AriaInvalid,
    pub required: bool,
    pub readonly: bool,
    pub multiline: bool,
    pub multiselectable: bool,
    pub modal: bool,
    pub busy: bool,
    pub atomic: bool,
    pub is_password: bool,
    pub current: AriaCurrent,
    pub live: LivePoliteness,
    pub relevant: LiveRelevant,
    pub autocomplete: AriaAutocomplete,
    pub haspopup: AriaHasPopup,
    pub orientation: Option<AriaOrientation>,
    pub sort: AriaSort,

    // Structural & numeric properties
    pub level: Option<u32>,
    pub pos_in_set: Option<usize>,
    pub set_size: Option<usize>,
    pub row_index: Option<usize>,
    pub col_index: Option<usize>,
    pub row_span: Option<usize>,
    pub col_span: Option<usize>,
    pub row_count: Option<isize>,
    pub col_count: Option<isize>,
    pub value_min: Option<f64>,
    pub value_max: Option<f64>,
    pub value_now: Option<f64>,
    pub value_text: Option<String>,

    // Metadata & relationship IDREFs
    pub placeholder: Option<String>,
    pub key_shortcuts: Option<String>,
    pub role_description: Option<String>,
    pub active_descendant: Option<String>,
    pub controls: Vec<String>,
    pub owns: Vec<String>,
    pub error_message: Vec<String>,
    pub flow_to: Vec<String>,
}

fn parse_bool_attr(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn parse_idref_list(raw: &str) -> Vec<String> {
    raw.split_ascii_whitespace()
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// Checks whether a DOM node is inside a disabled `<fieldset>` (excluding its first `<legend>`).
pub fn is_in_disabled_fieldset(dom: &DomTree, node: NodeId) -> bool {
    let mut cur = dom.parent(node);
    let mut prev = node;
    while let Some(anc) = cur {
        if let Some(tag) = dom.tag_name(anc)
            && tag.eq_ignore_ascii_case("fieldset")
            && dom.get_attribute(anc, "disabled").is_some()
        {
            // HTML §4.10.16: descendants of the first <legend> child of a disabled <fieldset> are NOT disabled.
            let first_legend = dom.children(anc).into_iter().find(|&c| {
                dom.tag_name(c)
                    .is_some_and(|t| t.eq_ignore_ascii_case("legend"))
            });
            if first_legend != Some(prev) {
                return true;
            }
        }
        prev = anc;
        cur = dom.parent(anc);
    }
    false
}

/// Returns true if a DOM node has any global WAI-ARIA 1.2 attribute set.
pub fn has_global_aria_attribute(dom: &DomTree, node: NodeId) -> bool {
    const GLOBAL_ARIA: &[&str] = &[
        "aria-atomic",
        "aria-braillelabel",
        "aria-brailleroledescription",
        "aria-busy",
        "aria-controls",
        "aria-current",
        "aria-describedby",
        "aria-description",
        "aria-details",
        "aria-disabled",
        "aria-dropeffect",
        "aria-errormessage",
        "aria-flowto",
        "aria-grabbed",
        "aria-haspopup",
        "aria-hidden",
        "aria-invalid",
        "aria-keyshortcuts",
        "aria-label",
        "aria-labelledby",
        "aria-live",
        "aria-owns",
        "aria-relevant",
        "aria-roledescription",
    ];
    GLOBAL_ARIA
        .iter()
        .any(|attr| dom.get_attribute(node, attr).is_some())
}

/// Returns true if a DOM element is natively or explicitly focusable (including `tabindex="-1"`).
pub fn is_dom_node_focusable(dom: &DomTree, node: NodeId) -> bool {
    let Some(tag) = dom.tag_name(node) else {
        return false;
    };

    // Explicitly inert or hidden elements are not focusable.
    if dom.get_attribute(node, "inert").is_some() || dom.get_attribute(node, "hidden").is_some() {
        return false;
    }

    // Disabled form controls are not focusable.
    let is_form_control = matches!(
        tag,
        "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset"
    );
    if is_form_control
        && (dom.get_attribute(node, "disabled").is_some() || is_in_disabled_fieldset(dom, node))
    {
        return false;
    }

    // Explicit valid integer tabindex makes any element focusable.
    if let Some(ti) = dom.get_attribute(node, "tabindex")
        && ti.trim().parse::<i32>().is_ok()
    {
        return true;
    }

    // contenteditable="" or contenteditable="true" / "plaintext-only"
    if let Some(ce) = dom.get_attribute(node, "contenteditable") {
        let ce_low = ce.trim().to_ascii_lowercase();
        if ce_low.is_empty() || ce_low == "true" || ce_low == "plaintext-only" {
            return true;
        }
    }

    match tag {
        "a" | "area" => dom.get_attribute(node, "href").is_some(),
        "button" | "select" | "textarea" | "iframe" => true,
        "input" => {
            let ty = dom
                .get_attribute(node, "type")
                .unwrap_or("text")
                .trim()
                .to_ascii_lowercase();
            ty != "hidden"
        }
        "summary" => {
            // <summary> is focusable when it is the first summary child of <details>.
            if let Some(parent) = dom.parent(node)
                && dom
                    .tag_name(parent)
                    .is_some_and(|t| t.eq_ignore_ascii_case("details"))
            {
                return dom
                    .children(parent)
                    .into_iter()
                    .find(|&c| {
                        dom.tag_name(c)
                            .is_some_and(|t| t.eq_ignore_ascii_case("summary"))
                    })
                    == Some(node);
            }
            false
        }
        "audio" | "video" => dom.get_attribute(node, "controls").is_some(),
        _ => false,
    }
}

/// Extracts all resolved ARIA 1.2 states and properties for `node`, combining explicit `aria-*`
/// attributes with implicit HTML-AAM semantics.
pub fn extract_aria_states(dom: &DomTree, node: NodeId, role: AriaRole) -> AriaStates {
    let mut states = AriaStates {
        live: role.default_live_politeness(),
        atomic: role.default_atomic(),
        orientation: role.default_orientation(),
        ..AriaStates::default()
    };

    let Some(tag) = dom.tag_name(node) else {
        return states;
    };

    // -- Implicit HTML states --
    let input_type = if tag == "input" {
        dom.get_attribute(node, "type")
            .unwrap_or("text")
            .trim()
            .to_ascii_lowercase()
    } else {
        String::new()
    };

    if tag == "input" && input_type == "password" {
        states.is_password = true;
    }

    if tag == "textarea" {
        states.multiline = true;
    }

    if tag == "select" && dom.get_attribute(node, "multiple").is_some() {
        states.multiselectable = true;
    }

    // Native disabled
    let supports_native_disabled = matches!(
        tag,
        "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset"
    );
    if supports_native_disabled
        && (dom.get_attribute(node, "disabled").is_some() || is_in_disabled_fieldset(dom, node))
    {
        states.disabled = true;
    }

    // Native required & readonly
    if matches!(tag, "input" | "select" | "textarea") && dom.get_attribute(node, "required").is_some()
    {
        states.required = true;
    }
    if matches!(tag, "input" | "textarea") && dom.get_attribute(node, "readonly").is_some() {
        states.readonly = true;
    }

    // Native checked (checkbox / radio)
    if tag == "input" && matches!(input_type.as_str(), "checkbox" | "radio") {
        states.checked = if dom.get_attribute(node, "checked").is_some() {
            TriState::True
        } else {
            TriState::False
        };
    }

    // Native selected (<option>)
    if tag == "option" {
        states.selected = Some(dom.get_attribute(node, "selected").is_some());
    }

    // Native expanded (<summary> reflects parent <details open>)
    if tag == "summary"
        && let Some(parent) = dom.parent(node)
        && dom
            .tag_name(parent)
            .is_some_and(|t| t.eq_ignore_ascii_case("details"))
    {
        states.expanded = Some(dom.get_attribute(parent, "open").is_some());
    }

    // Native heading level (<h1>..<h6>)
    if matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
        states.level = tag.as_bytes().get(1).map(|b| u32::from(b - b'0'));
    }

    // Native range values (<input type="range|number">, <progress>, <meter>)
    if (tag == "input" && matches!(input_type.as_str(), "range" | "number"))
        || matches!(tag, "progress" | "meter")
    {
        if let Some(min_s) = dom.get_attribute(node, "min") {
            states.value_min = min_s.trim().parse::<f64>().ok();
        } else if tag == "progress" || tag == "meter" || (tag == "input" && input_type == "range") {
            states.value_min = Some(0.0);
        }

        if let Some(max_s) = dom.get_attribute(node, "max") {
            states.value_max = max_s.trim().parse::<f64>().ok();
        } else if tag == "progress" || tag == "meter" {
            states.value_max = Some(1.0);
        } else if tag == "input" && input_type == "range" {
            states.value_max = Some(100.0);
        }

        if let Some(val_s) = dom.get_attribute(node, "value") {
            states.value_now = val_s.trim().parse::<f64>().ok();
        }
    }

    // Native table spans (<td> / <th>)
    if matches!(tag, "td" | "th") {
        if let Some(cs) = dom.get_attribute(node, "colspan")
            && let Ok(n) = cs.trim().parse::<usize>()
            && n > 0
        {
            states.col_span = Some(n);
        }
        if let Some(rs) = dom.get_attribute(node, "rowspan")
            && let Ok(n) = rs.trim().parse::<usize>()
            && n > 0
        {
            states.row_span = Some(n);
        }
    }

    // Native placeholder
    if let Some(ph) = dom.get_attribute(node, "placeholder")
        && !ph.is_empty()
    {
        states.placeholder = Some(ph.to_string());
    }

    // Native hidden
    if dom.get_attribute(node, "hidden").is_some() {
        states.hidden = true;
    }

    // -- Explicit ARIA overrides --
    if let Some(v) = dom.get_attribute(node, "aria-checked") {
        states.checked = TriState::parse(v);
    }
    if let Some(v) = dom.get_attribute(node, "aria-pressed") {
        states.pressed = TriState::parse(v);
    }
    if let Some(v) = dom.get_attribute(node, "aria-expanded") {
        states.expanded = parse_bool_attr(v);
    }
    if let Some(v) = dom.get_attribute(node, "aria-selected") {
        states.selected = parse_bool_attr(v);
    }
    if let Some(v) = dom.get_attribute(node, "aria-disabled")
        && let Some(b) = parse_bool_attr(v)
    {
        states.disabled = b;
    }
    if let Some(v) = dom.get_attribute(node, "aria-hidden")
        && let Some(b) = parse_bool_attr(v)
    {
        states.hidden = b;
    }
    if let Some(v) = dom.get_attribute(node, "aria-invalid") {
        states.invalid = AriaInvalid::parse(v);
    }
    if let Some(v) = dom.get_attribute(node, "aria-required")
        && let Some(b) = parse_bool_attr(v)
    {
        states.required = b;
    }
    if let Some(v) = dom.get_attribute(node, "aria-readonly")
        && let Some(b) = parse_bool_attr(v)
    {
        states.readonly = b;
    }
    if let Some(v) = dom.get_attribute(node, "aria-multiline")
        && let Some(b) = parse_bool_attr(v)
    {
        states.multiline = b;
    }
    if let Some(v) = dom.get_attribute(node, "aria-multiselectable")
        && let Some(b) = parse_bool_attr(v)
    {
        states.multiselectable = b;
    }
    if let Some(v) = dom.get_attribute(node, "aria-modal")
        && let Some(b) = parse_bool_attr(v)
    {
        states.modal = b;
    }
    if let Some(v) = dom.get_attribute(node, "aria-busy")
        && let Some(b) = parse_bool_attr(v)
    {
        states.busy = b;
    }
    if let Some(v) = dom.get_attribute(node, "aria-atomic")
        && let Some(b) = parse_bool_attr(v)
    {
        states.atomic = b;
    }
    if let Some(v) = dom.get_attribute(node, "aria-current") {
        states.current = AriaCurrent::parse(v);
    }
    if let Some(v) = dom.get_attribute(node, "aria-live")
        && let Some(p) = LivePoliteness::parse(v)
    {
        states.live = p;
    }
    if let Some(v) = dom.get_attribute(node, "aria-relevant") {
        states.relevant = LiveRelevant::parse(v);
    }
    if let Some(v) = dom.get_attribute(node, "aria-autocomplete") {
        states.autocomplete = AriaAutocomplete::parse(v);
    }
    if let Some(v) = dom.get_attribute(node, "aria-haspopup") {
        states.haspopup = AriaHasPopup::parse(v);
    }
    if let Some(v) = dom.get_attribute(node, "aria-orientation")
        && let Some(o) = AriaOrientation::parse(v)
    {
        states.orientation = Some(o);
    }
    if let Some(v) = dom.get_attribute(node, "aria-sort") {
        states.sort = AriaSort::parse(v);
    }

    // Numeric & structural overrides
    if let Some(v) = dom.get_attribute(node, "aria-level")
        && let Ok(n) = v.trim().parse::<u32>()
        && n >= 1
    {
        states.level = Some(n);
    } else if role == AriaRole::Heading && states.level.is_none() {
        // WAI-ARIA 1.2: default heading aria-level is 2 when unspecified.
        states.level = Some(2);
    }

    if let Some(v) = dom.get_attribute(node, "aria-posinset")
        && let Ok(n) = v.trim().parse::<usize>()
        && n >= 1
    {
        states.pos_in_set = Some(n);
    }
    if let Some(v) = dom.get_attribute(node, "aria-setsize")
        && let Ok(n) = v.trim().parse::<usize>()
    {
        states.set_size = Some(n);
    }
    if let Some(v) = dom.get_attribute(node, "aria-rowindex")
        && let Ok(n) = v.trim().parse::<usize>()
        && n >= 1
    {
        states.row_index = Some(n);
    }
    if let Some(v) = dom.get_attribute(node, "aria-colindex")
        && let Ok(n) = v.trim().parse::<usize>()
        && n >= 1
    {
        states.col_index = Some(n);
    }
    if let Some(v) = dom.get_attribute(node, "aria-rowspan")
        && let Ok(n) = v.trim().parse::<usize>()
    {
        states.row_span = Some(n);
    }
    if let Some(v) = dom.get_attribute(node, "aria-colspan")
        && let Ok(n) = v.trim().parse::<usize>()
        && n >= 1
    {
        states.col_span = Some(n);
    }
    if let Some(v) = dom.get_attribute(node, "aria-rowcount")
        && let Ok(n) = v.trim().parse::<isize>()
    {
        states.row_count = Some(n);
    }
    if let Some(v) = dom.get_attribute(node, "aria-colcount")
        && let Ok(n) = v.trim().parse::<isize>()
    {
        states.col_count = Some(n);
    }
    if let Some(v) = dom.get_attribute(node, "aria-valuemin")
        && let Ok(n) = v.trim().parse::<f64>()
    {
        states.value_min = Some(n);
    }
    if let Some(v) = dom.get_attribute(node, "aria-valuemax")
        && let Ok(n) = v.trim().parse::<f64>()
    {
        states.value_max = Some(n);
    }
    if let Some(v) = dom.get_attribute(node, "aria-valuenow")
        && let Ok(n) = v.trim().parse::<f64>()
    {
        states.value_now = Some(n);
    }
    if let Some(v) = dom.get_attribute(node, "aria-valuetext")
        && !v.trim().is_empty()
    {
        states.value_text = Some(v.to_string());
    }
    if let Some(v) = dom.get_attribute(node, "aria-placeholder")
        && !v.is_empty()
    {
        states.placeholder = Some(v.to_string());
    }
    if let Some(v) = dom.get_attribute(node, "aria-keyshortcuts")
        && !v.trim().is_empty()
    {
        states.key_shortcuts = Some(v.to_string());
    }
    if let Some(v) = dom.get_attribute(node, "aria-roledescription")
        && !v.trim().is_empty()
    {
        states.role_description = Some(v.to_string());
    }
    if let Some(v) = dom.get_attribute(node, "aria-activedescendant")
        && !v.trim().is_empty()
    {
        states.active_descendant = Some(v.trim().to_string());
    }
    if let Some(v) = dom.get_attribute(node, "aria-controls") {
        states.controls = parse_idref_list(v);
    }
    if let Some(v) = dom.get_attribute(node, "aria-owns") {
        states.owns = parse_idref_list(v);
    }
    if let Some(v) = dom.get_attribute(node, "aria-errormessage") {
        states.error_message = parse_idref_list(v);
    }
    if let Some(v) = dom.get_attribute(node, "aria-flowto") {
        states.flow_to = parse_idref_list(v);
    }

    states
}

// ============================================================================
// HTML-AAM 1.0 Implicit Role Mapping & Explicit Role Resolution
// ============================================================================

/// Returns true if `node` is scoped inside a sectioning content or `<main>` ancestor
/// (affects `<header>` and `<footer>` landmark eligibility per HTML-AAM 1.0 §3.4).
fn is_scoped_inside_sectioning_or_main(dom: &DomTree, node: NodeId) -> bool {
    let mut cur = dom.parent(node);
    while let Some(anc) = cur {
        if let Some(tag) = dom.tag_name(anc)
            && matches!(tag, "article" | "aside" | "main" | "nav" | "section")
        {
            return true;
        }
        cur = dom.parent(anc);
    }
    false
}

/// Returns true if `node` has a direct naming attribute (`aria-label`, `aria-labelledby`, or `title`)
/// sufficient to promote `<section>` -> `region` or `<form>` -> `form` per HTML-AAM 1.0.
fn has_landmark_name(dom: &DomTree, node: NodeId) -> bool {
    if let Some(lbl) = dom.get_attribute(node, "aria-label")
        && !lbl.trim().is_empty()
    {
        return true;
    }
    if let Some(lby) = dom.get_attribute(node, "aria-labelledby") {
        for id in lby.split_ascii_whitespace() {
            if find_element_by_id(dom, id).is_some() {
                return true;
            }
        }
    }
    if let Some(title) = dom.get_attribute(node, "title")
        && !title.trim().is_empty()
    {
        return true;
    }
    false
}

/// Computes the implicit **HTML-AAM 1.0** role for any DOM node (ignoring any explicit `role` attribute).
pub fn compute_implicit_role(dom: &DomTree, node: NodeId) -> AriaRole {
    let Some(n) = dom.get_node(node) else {
        return AriaRole::Generic;
    };
    match &n.data {
        NodeData::Document => return AriaRole::RootWebArea,
        NodeData::Text(_) => return AriaRole::StaticText,
        NodeData::Comment(_) => return AriaRole::None,
        NodeData::Element(el) => {
            if el.namespace == Namespace::Svg {
                return match el.tag_name.as_str() {
                    "svg" => AriaRole::GraphicsDocument,
                    "g" => AriaRole::Group,
                    "a" if el.get_attribute("href").is_some()
                        || el.get_attribute("xlink:href").is_some() =>
                    {
                        AriaRole::Link
                    }
                    "text" | "tspan" => AriaRole::StaticText,
                    "circle" | "ellipse" | "line" | "path" | "polygon" | "polyline" | "rect" => {
                        AriaRole::GraphicsSymbol
                    }
                    _ => AriaRole::None,
                };
            }
            if el.namespace == Namespace::MathMl {
                return if el.tag_name == "math" {
                    AriaRole::Math
                } else {
                    AriaRole::Generic
                };
            }
        }
    }

    let Some(tag) = dom.tag_name(node) else {
        return AriaRole::Generic;
    };

    match tag {
        // Links
        "a" | "area" => {
            if dom.get_attribute(node, "href").is_some() {
                AriaRole::Link
            } else {
                AriaRole::Generic
            }
        }

        // Landmarks & sectioning
        "header" => {
            if is_scoped_inside_sectioning_or_main(dom, node) {
                AriaRole::Generic
            } else {
                AriaRole::Banner
            }
        }
        "footer" => {
            if is_scoped_inside_sectioning_or_main(dom, node) {
                AriaRole::Generic
            } else {
                AriaRole::ContentInfo
            }
        }
        "main" => AriaRole::Main,
        "nav" => AriaRole::Navigation,
        "aside" => AriaRole::Complementary,
        "search" => AriaRole::Search,
        "article" => AriaRole::Article,
        "section" => {
            if has_landmark_name(dom, node) {
                AriaRole::Region
            } else {
                AriaRole::Generic
            }
        }
        "form" => {
            if has_landmark_name(dom, node) {
                AriaRole::Form
            } else {
                AriaRole::Generic
            }
        }

        // Headings
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => AriaRole::Heading,
        "hgroup" => AriaRole::Group,

        // Interactive controls & forms
        "button" | "summary" => AriaRole::Button,
        "textarea" => AriaRole::Textbox,
        "input" => map_input_implicit_role(dom, node),
        "select" => {
            let multiple = dom.get_attribute(node, "multiple").is_some();
            let size = dom
                .get_attribute(node, "size")
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(1);
            if multiple || size > 1 {
                AriaRole::Listbox
            } else {
                AriaRole::Combobox
            }
        }
        "option" => AriaRole::Option,
        "optgroup" | "fieldset" | "details" | "address" => AriaRole::Group,
        "datalist" => AriaRole::Listbox,
        "output" => AriaRole::Status,
        "progress" => AriaRole::ProgressBar,
        "meter" => AriaRole::Meter,

        // Dialogs
        "dialog" => AriaRole::Dialog,

        // Tables
        "table" => AriaRole::Table,
        "thead" | "tbody" | "tfoot" => AriaRole::RowGroup,
        "tr" => AriaRole::Row,
        "td" => AriaRole::Cell,
        "th" => map_th_implicit_role(dom, node),
        "caption" => AriaRole::Caption,

        // Lists
        "ul" | "ol" | "menu" => AriaRole::List,
        "li" => AriaRole::ListItem,
        "dl" => AriaRole::AssociationList,
        "dt" => AriaRole::Term,
        "dd" => AriaRole::Definition,

        // Media & embedded
        "img" => {
            // HTML-AAM 1.0: <img alt=""> maps to `presentation` unless focusable or carrying global ARIA.
            if let Some(alt) = dom.get_attribute(node, "alt")
                && alt.is_empty()
                && !is_dom_node_focusable(dom, node)
                && !has_global_aria_attribute(dom, node)
            {
                AriaRole::Presentation
            } else {
                AriaRole::Img
            }
        }
        "figure" => AriaRole::Figure,
        "figcaption" => AriaRole::Caption,
        "math" => AriaRole::Math,
        "svg" => AriaRole::GraphicsDocument,
        "hr" => AriaRole::Separator,
        "iframe" => AriaRole::Document,

        // Document structure & text semantics
        "p" => AriaRole::Paragraph,
        "blockquote" => AriaRole::Blockquote,
        "code" => AriaRole::Code,
        "del" | "s" => AriaRole::Deletion,
        "ins" => AriaRole::Insertion,
        "em" => AriaRole::Emphasis,
        "strong" => AriaRole::Strong,
        "sub" => AriaRole::Subscript,
        "sup" => AriaRole::Superscript,
        "mark" => AriaRole::Mark,
        "time" => AriaRole::Time,
        "dfn" => AriaRole::Term,
        "html" => AriaRole::Document,

        // Non-rendered metadata tags
        "head" | "meta" | "link" | "style" | "script" | "noscript" | "title" | "base"
        | "template" | "param" | "source" | "track" | "col" | "colgroup" | "br" | "wbr" => {
            AriaRole::None
        }

        // Everything else (div, span, body, b, i, u, small, pre, etc.)
        _ => AriaRole::Generic,
    }
}

/// Maps `<input type="...">` to its implicit HTML-AAM 1.0 role.
fn map_input_implicit_role(dom: &DomTree, node: NodeId) -> AriaRole {
    let ty = dom
        .get_attribute(node, "type")
        .unwrap_or("text")
        .trim()
        .to_ascii_lowercase();
    let has_list = dom
        .get_attribute(node, "list")
        .is_some_and(|v| !v.trim().is_empty());

    match ty.as_str() {
        "button" | "submit" | "reset" | "image" => AriaRole::Button,
        "checkbox" => AriaRole::Checkbox,
        "radio" => AriaRole::Radio,
        "range" => AriaRole::Slider,
        "number" => AriaRole::Spinbutton,
        "search" => {
            if has_list {
                AriaRole::Combobox
            } else {
                AriaRole::Searchbox
            }
        }
        "email" | "tel" | "url" | "text" | "" => {
            if has_list {
                AriaRole::Combobox
            } else {
                AriaRole::Textbox
            }
        }
        "password" | "date" | "month" | "week" | "time" | "datetime-local" | "color" => {
            AriaRole::Textbox
        }
        "file" => AriaRole::Button,
        "hidden" => AriaRole::None,
        _ => AriaRole::Textbox,
    }
}

/// Maps `<th>` to `ColumnHeader` or `RowHeader` per HTML-AAM 1.0 `scope` and row position.
fn map_th_implicit_role(dom: &DomTree, node: NodeId) -> AriaRole {
    if let Some(scope) = dom.get_attribute(node, "scope") {
        match scope.trim().to_ascii_lowercase().as_str() {
            "row" | "rowgroup" => return AriaRole::RowHeader,
            "col" | "colgroup" => return AriaRole::ColumnHeader,
            _ => {}
        }
    }
    // Heuristic: if this <th> has sibling <td> cells in the same <tr>, it's a row header.
    if let Some(tr) = dom.parent(node) {
        let has_td_sibling = dom
            .children(tr)
            .into_iter()
            .any(|c| c != node && dom.tag_name(c).is_some_and(|t| t == "td"));
        if has_td_sibling {
            return AriaRole::RowHeader;
        }
    }
    AriaRole::ColumnHeader
}

/// Computes the final resolved WAI-ARIA 1.2 role for `node`, applying explicit `role` overrides
/// and WAI-ARIA 1.2 §5.2.8.1 presentational role conflict resolution.
pub fn compute_role(dom: &DomTree, node: NodeId) -> AriaRole {
    let implicit = compute_implicit_role(dom, node);

    if let Some(role_attr) = dom.get_attribute(node, "role")
        && let Some(explicit) = AriaRole::parse_role_attr(role_attr)
    {
        if explicit.is_presentational() {
            // WAI-ARIA 1.2 §5.2.8.1: ignore `role="none"` / `role="presentation"` if the element
            // is focusable or has a global ARIA state/property (other than aria-hidden).
            let conflict = is_dom_node_focusable(dom, node)
                || (has_global_aria_attribute(dom, node)
                    && !only_aria_hidden_set(dom, node));
            if conflict {
                return implicit;
            }
        }
        return explicit;
    }

    implicit
}

fn only_aria_hidden_set(dom: &DomTree, node: NodeId) -> bool {
    let Some(n) = dom.get_node(node) else {
        return false;
    };
    let NodeData::Element(el) = &n.data else {
        return false;
    };
    let mut saw_hidden = false;
    for (k, _) in &el.attributes {
        let kl = k.to_ascii_lowercase();
        if kl.starts_with("aria-") {
            if kl == "aria-hidden" {
                saw_hidden = true;
            } else {
                return false;
            }
        }
    }
    saw_hidden
}

// ============================================================================
// W3C AccName 1.2 Accessible Name & Description Computation
// ============================================================================

/// Provenance of the computed accessible name (useful for DevTools & auditing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameSource {
    /// No accessible name was found.
    None,
    /// Computed via `aria-labelledby` IDREF traversal.
    AriaLabelledBy,
    /// Computed via `aria-label` attribute.
    AriaLabel,
    /// Computed via `<label for="...">` or wrapping `<label>`.
    AssociatedLabel,
    /// Computed via host-language native element (`<legend>`, `<caption>`, `<figcaption>`, `<svg><title>`).
    NativeCaption,
    /// Computed via `alt` attribute (`<img>`, `<area>`, `<input type="image">`).
    AltAttribute,
    /// Computed via `<input>` button `value` or default submit/reset text.
    InputValue,
    /// Computed via `placeholder` / `aria-placeholder` fallback.
    Placeholder,
    /// Computed from descendant subtree content.
    Contents,
    /// Computed via `title` tooltip fallback.
    Title,
}

/// Result of W3C AccName 1.2 accessible name & description computation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccNameResult {
    pub name: String,
    pub name_source: NameSource,
    pub description: String,
}

/// Finds the first element in document order with matching `id` attribute.
pub fn find_element_by_id(dom: &DomTree, target_id: &str) -> Option<NodeId> {
    if target_id.is_empty() {
        return None;
    }
    let mut stack = vec![dom.root_id()];
    while let Some(id) = stack.pop() {
        if dom.get_attribute(id, "id") == Some(target_id) {
            return Some(id);
        }
        let children = dom.children(id);
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    None
}

/// Returns true if `node` is hidden for accessibility (`hidden` attr, `aria-hidden="true"`,
/// `<input type="hidden">`, or non-rendered tags like `<script>`/`<style>`/`<template>`).
pub fn is_node_hidden_for_a11y(dom: &DomTree, node: NodeId) -> bool {
    let Some(n) = dom.get_node(node) else {
        return true;
    };
    let NodeData::Element(el) = &n.data else {
        return false;
    };
    if el.get_attribute("hidden").is_some() {
        return true;
    }
    if let Some(ah) = el.get_attribute("aria-hidden")
        && ah.trim().eq_ignore_ascii_case("true")
    {
        return true;
    }
    if matches!(
        el.tag_name.as_str(),
        "script" | "style" | "noscript" | "template" | "head" | "meta" | "link" | "base"
    ) {
        return true;
    }
    if el.tag_name == "input"
        && el
            .get_attribute("type")
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("hidden"))
    {
        return true;
    }
    false
}

/// Collapses ASCII whitespace sequences to single spaces and trims leading/trailing whitespace.
pub fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Computes the accessible name of `node` per W3C AccName 1.2.
pub fn compute_accessible_name(dom: &DomTree, node: NodeId) -> String {
    compute_accname_full(dom, node).name
}

/// Computes the accessible description of `node` per W3C AccName 1.2.
pub fn compute_accessible_description(dom: &DomTree, node: NodeId) -> String {
    compute_accname_full(dom, node).description
}

/// Computes both the accessible name (with provenance) and accessible description per W3C AccName 1.2.
pub fn compute_accname_full(dom: &DomTree, node: NodeId) -> AccNameResult {
    let mut visited = HashSet::new();
    let (raw_name, source) = compute_name_step(dom, node, &mut visited, false, false);
    let name = collapse_whitespace(&raw_name);
    let description = compute_description_internal(dom, node, &name, source);
    AccNameResult {
        name,
        name_source: if source == NameSource::None {
            NameSource::None
        } else {
            source
        },
        description,
    }
}

/// How many nested elements a name is gathered through.
const MAX_NAME_DEPTH: usize = 128;

/// Core recursive AccName 1.2 Step 2 implementation.
///
/// - `in_labelledby`: true when traversing a node referenced by `aria-labelledby` or `aria-describedby`.
/// - `in_content_traversal`: true when recursing into descendants of a root node.
fn compute_name_step(
    dom: &DomTree,
    node: NodeId,
    visited: &mut HashSet<NodeId>,
    in_labelledby: bool,
    in_content_traversal: bool,
) -> (String, NameSource) {
    // Cycle guard. `visited` holds the nodes on the current path, so its size is also the
    // depth: past `MAX_NAME_DEPTH` stop, as a page can nest elements deeper than the stack
    // allows (a name that deep is never read out anyway).
    if visited.contains(&node) || visited.len() >= MAX_NAME_DEPTH {
        return (String::new(), NameSource::None);
    }

    let Some(n) = dom.get_node(node) else {
        return (String::new(), NameSource::None);
    };

    // Text node: return its raw text data directly (AccName 1.2 Step 2G).
    if let NodeData::Text(text) = &n.data {
        return (text.clone(), NameSource::Contents);
    }
    if !matches!(n.data, NodeData::Element(_)) {
        return (String::new(), NameSource::None);
    }

    // Step 2A: Hidden not referenced.
    // A hidden node is skipped UNLESS it is directly referenced via aria-labelledby/describedby.
    if is_node_hidden_for_a11y(dom, node) && !(in_labelledby && !in_content_traversal) {
        return (String::new(), NameSource::None);
    }

    visited.insert(node);

    let role = compute_role(dom, node);

    // Roles that prohibit naming return empty unless we are inside a labelledby/content traversal.
    if !in_labelledby && !in_content_traversal && role.prohibits_naming() {
        visited.remove(&node);
        return (String::new(), NameSource::None);
    }

    // Step 2B: `aria-labelledby` (only evaluated when NOT already inside an aria-labelledby traversal!).
    if !in_labelledby
        && let Some(lby) = dom.get_attribute(node, "aria-labelledby")
    {
        let mut parts = Vec::new();
        for id in lby.split_ascii_whitespace() {
            if let Some(target) = find_element_by_id(dom, id) {
                let (part, _) = compute_name_step(dom, target, visited, true, false);
                let clean = collapse_whitespace(&part);
                if !clean.is_empty() {
                    parts.push(clean);
                }
            }
        }
        if !parts.is_empty() {
            visited.remove(&node);
            return (parts.join(" "), NameSource::AriaLabelledBy);
        }
    }

    // Step 2C: Embedded control when traversing inside a label / content.
    if in_content_traversal
        && let Some(embedded) = extract_embedded_control_value(dom, node, role)
        && !embedded.is_empty()
    {
        visited.remove(&node);
        return (embedded, NameSource::Contents);
    }

    // Step 2D: `aria-label` attribute.
    if let Some(al) = dom.get_attribute(node, "aria-label") {
        let trimmed = collapse_whitespace(al);
        if !trimmed.is_empty() {
            visited.remove(&node);
            return (trimmed, NameSource::AriaLabel);
        }
    }

    // Step 2E: Host language native labeling (HTML-AAM / AccName 1.2).
    if let Some((native_name, src)) = compute_native_host_name(dom, node, visited, in_content_traversal)
        && !native_name.is_empty()
    {
        visited.remove(&node);
        return (native_name, src);
    }

    // Step 2F: Name from content.
    let allow_content = in_labelledby
        || in_content_traversal
        || role.supports_name_from_content()
        || dom
            .tag_name(node)
            .is_some_and(|t| matches!(t, "label" | "legend" | "caption" | "figcaption" | "summary"));

    if allow_content {
        let content = collect_subtree_text(dom, node, visited, in_labelledby);
        if !content.is_empty() {
            visited.remove(&node);
            return (content, NameSource::Contents);
        }
    }

    // Placeholder fallback for text inputs / textareas (HTML-AAM §4.1).
    if !in_content_traversal
        && let Some(tag) = dom.tag_name(node)
        && matches!(tag, "input" | "textarea")
        && let Some(ph) = dom
            .get_attribute(node, "placeholder")
            .or_else(|| dom.get_attribute(node, "aria-placeholder"))
    {
        let clean = collapse_whitespace(ph);
        if !clean.is_empty() {
            visited.remove(&node);
            return (clean, NameSource::Placeholder);
        }
    }

    // Step 2I: `title` tooltip fallback.
    if let Some(title) = dom.get_attribute(node, "title") {
        let clean = collapse_whitespace(title);
        if !clean.is_empty() {
            visited.remove(&node);
            return (clean, NameSource::Title);
        }
    }

    visited.remove(&node);
    (String::new(), NameSource::None)
}

/// Extracts the current value of an embedded control when encountered inside a label traversal
/// (W3C AccName 1.2 Step 2E).
fn extract_embedded_control_value(dom: &DomTree, node: NodeId, role: AriaRole) -> Option<String> {
    let tag = dom.tag_name(node)?;
    match tag {
        "input" => {
            let ty = dom
                .get_attribute(node, "type")
                .unwrap_or("text")
                .trim()
                .to_ascii_lowercase();
            match ty.as_str() {
                "text" | "search" | "tel" | "url" | "email" | "number" | "range" | "date"
                | "month" | "week" | "time" | "datetime-local" | "color" => {
                    dom.get_attribute(node, "value").map(collapse_whitespace)
                }
                _ => None,
            }
        }
        "textarea" => {
            if let Some(v) = dom.get_attribute(node, "value") {
                Some(collapse_whitespace(v))
            } else {
                Some(collapse_whitespace(&raw_text_content(dom, node)))
            }
        }
        "select" => {
            // Selected <option> text, or first <option> text if none explicitly selected.
            let mut first_opt: Option<String> = None;
            let mut selected_parts = Vec::new();
            collect_select_option_texts(dom, node, &mut first_opt, &mut selected_parts);
            if !selected_parts.is_empty() {
                Some(selected_parts.join(" "))
            } else {
                first_opt
            }
        }
        _ => match role {
            AriaRole::Textbox | AriaRole::Searchbox | AriaRole::Combobox => {
                dom.get_attribute(node, "value").map(collapse_whitespace)
            }
            AriaRole::Slider | AriaRole::Spinbutton | AriaRole::ProgressBar | AriaRole::Meter => {
                if let Some(vt) = dom.get_attribute(node, "aria-valuetext") {
                    Some(collapse_whitespace(vt))
                } else {
                    dom.get_attribute(node, "aria-valuenow")
                        .map(collapse_whitespace)
                }
            }
            _ => None,
        },
    }
}

fn collect_select_option_texts(
    dom: &DomTree,
    parent: NodeId,
    first_opt: &mut Option<String>,
    selected: &mut Vec<String>,
) {
    for child in dom.children(parent) {
        if let Some(tag) = dom.tag_name(child) {
            if tag == "option" {
                let text = dom
                    .get_attribute(child, "label")
                    .map(collapse_whitespace)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| collapse_whitespace(&raw_text_content(dom, child)));
                if first_opt.is_none() && !text.is_empty() {
                    *first_opt = Some(text.clone());
                }
                if dom.get_attribute(child, "selected").is_some() && !text.is_empty() {
                    selected.push(text);
                }
            } else if tag == "optgroup" {
                collect_select_option_texts(dom, child, first_opt, selected);
            }
        }
    }
}

/// Computes host-language native accessible names (`<label for>`, ancestor `<label>`, `<img alt>`,
/// `<input>` button values, `<fieldset><legend>`, `<table><caption>`, `<figure><figcaption>`, `<svg><title>`).
fn compute_native_host_name(
    dom: &DomTree,
    node: NodeId,
    visited: &mut HashSet<NodeId>,
    in_content_traversal: bool,
) -> Option<(String, NameSource)> {
    let tag = dom.tag_name(node)?;

    // 1. Labelable form controls: check `<label for="id">` and wrapping `<label>`.
    if !in_content_traversal && is_labelable_element(dom, node) {
        let mut label_parts = Vec::new();

        // Check `<label for="...">` matching this control's `id`.
        if let Some(id) = dom.get_attribute(node, "id")
            && !id.is_empty()
        {
            for label_node in find_labels_for_id(dom, id) {
                let (txt, _) = compute_name_step(dom, label_node, visited, false, true);
                let clean = collapse_whitespace(&txt);
                if !clean.is_empty() {
                    label_parts.push(clean);
                }
            }
        }

        // Check enclosing ancestor `<label>` (without a mismatched `for` attribute).
        if let Some(anc_label) = find_enclosing_label(dom, node) {
            let for_attr = dom.get_attribute(anc_label, "for");
            let matches_self = match for_attr {
                None => true,
                Some(f) => dom.get_attribute(node, "id") == Some(f),
            };
            if matches_self && !visited.contains(&anc_label) {
                let (txt, _) = compute_name_step(dom, anc_label, visited, false, true);
                let clean = collapse_whitespace(&txt);
                if !clean.is_empty() && !label_parts.contains(&clean) {
                    label_parts.push(clean);
                }
            }
        }

        if !label_parts.is_empty() {
            return Some((label_parts.join(" "), NameSource::AssociatedLabel));
        }
    }

    match tag {
        "img" | "area" => {
            if let Some(alt) = dom.get_attribute(node, "alt") {
                let clean = collapse_whitespace(alt);
                if !clean.is_empty() {
                    return Some((clean, NameSource::AltAttribute));
                }
            }
        }
        "input" => {
            let ty = dom
                .get_attribute(node, "type")
                .unwrap_or("text")
                .trim()
                .to_ascii_lowercase();
            match ty.as_str() {
                "image" => {
                    if let Some(alt) = dom.get_attribute(node, "alt") {
                        let clean = collapse_whitespace(alt);
                        if !clean.is_empty() {
                            return Some((clean, NameSource::AltAttribute));
                        }
                    }
                    if let Some(val) = dom.get_attribute(node, "value") {
                        let clean = collapse_whitespace(val);
                        if !clean.is_empty() {
                            return Some((clean, NameSource::InputValue));
                        }
                    }
                    return Some(("Submit".to_string(), NameSource::InputValue));
                }
                "button" => {
                    if let Some(val) = dom.get_attribute(node, "value") {
                        let clean = collapse_whitespace(val);
                        if !clean.is_empty() {
                            return Some((clean, NameSource::InputValue));
                        }
                    }
                }
                "submit" => {
                    let text = dom
                        .get_attribute(node, "value")
                        .map(collapse_whitespace)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "Submit".to_string());
                    return Some((text, NameSource::InputValue));
                }
                "reset" => {
                    let text = dom
                        .get_attribute(node, "value")
                        .map(collapse_whitespace)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "Reset".to_string());
                    return Some((text, NameSource::InputValue));
                }
                _ => {}
            }
        }
        "fieldset" => {
            if let Some(legend) = dom.children(node).into_iter().find(|&c| {
                dom.tag_name(c)
                    .is_some_and(|t| t.eq_ignore_ascii_case("legend"))
            }) {
                let (txt, _) = compute_name_step(dom, legend, visited, false, true);
                let clean = collapse_whitespace(&txt);
                if !clean.is_empty() {
                    return Some((clean, NameSource::NativeCaption));
                }
            }
        }
        "table" => {
            if let Some(caption) = dom.children(node).into_iter().find(|&c| {
                dom.tag_name(c)
                    .is_some_and(|t| t.eq_ignore_ascii_case("caption"))
            }) {
                let (txt, _) = compute_name_step(dom, caption, visited, false, true);
                let clean = collapse_whitespace(&txt);
                if !clean.is_empty() {
                    return Some((clean, NameSource::NativeCaption));
                }
            }
        }
        "figure" => {
            if let Some(figcap) = dom.children(node).into_iter().find(|&c| {
                dom.tag_name(c)
                    .is_some_and(|t| t.eq_ignore_ascii_case("figcaption"))
            }) {
                let (txt, _) = compute_name_step(dom, figcap, visited, false, true);
                let clean = collapse_whitespace(&txt);
                if !clean.is_empty() {
                    return Some((clean, NameSource::NativeCaption));
                }
            }
        }
        "svg" => {
            if let Some(title_el) = dom.children(node).into_iter().find(|&c| {
                dom.tag_name(c)
                    .is_some_and(|t| t.eq_ignore_ascii_case("title"))
            }) {
                let clean = collapse_whitespace(&raw_text_content(dom, title_el));
                if !clean.is_empty() {
                    return Some((clean, NameSource::NativeCaption));
                }
            }
        }
        _ => {}
    }

    None
}

fn is_labelable_element(dom: &DomTree, node: NodeId) -> bool {
    let Some(tag) = dom.tag_name(node) else {
        return false;
    };
    match tag {
        "button" | "meter" | "output" | "progress" | "select" | "textarea" => true,
        "input" => !dom
            .get_attribute(node, "type")
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("hidden")),
        _ => false,
    }
}

fn find_labels_for_id(dom: &DomTree, target_id: &str) -> Vec<NodeId> {
    let mut labels = Vec::new();
    let mut stack = vec![dom.root_id()];
    while let Some(id) = stack.pop() {
        if dom.tag_name(id) == Some("label") && dom.get_attribute(id, "for") == Some(target_id) {
            labels.push(id);
        }
        let children = dom.children(id);
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    labels
}

fn find_enclosing_label(dom: &DomTree, node: NodeId) -> Option<NodeId> {
    let mut cur = dom.parent(node);
    while let Some(anc) = cur {
        if dom.tag_name(anc) == Some("label") {
            return Some(anc);
        }
        cur = dom.parent(anc);
    }
    None
}

/// Returns true if an HTML element is block-level (requiring whitespace separation in AccName concatenation).
fn is_block_boundary_tag(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "br"
            | "dd"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "table"
            | "td"
            | "th"
            | "tr"
            | "ul"
    )
}

/// Recursively collects subtree text content for AccName 1.2 Step 2F.
fn collect_subtree_text(
    dom: &DomTree,
    node: NodeId,
    visited: &mut HashSet<NodeId>,
    in_labelledby: bool,
) -> String {
    let mut acc = String::new();
    for child in dom.composed_children(node) {
        let is_block = dom.tag_name(child).is_some_and(is_block_boundary_tag);
        if is_block && !acc.is_empty() && !acc.ends_with(' ') {
            acc.push(' ');
        }
        let (piece, _) = compute_name_step(dom, child, visited, in_labelledby, true);
        if !piece.is_empty() {
            let needs_space = !acc.is_empty()
                && !acc.ends_with(char::is_whitespace)
                && !piece.starts_with(char::is_whitespace)
                && is_block;
            if needs_space {
                acc.push(' ');
            }
            acc.push_str(&piece);
        }
        if is_block && !acc.is_empty() && !acc.ends_with(' ') {
            acc.push(' ');
        }
    }
    collapse_whitespace(&acc)
}

/// Plain text concatenation of descendant text nodes (used for `<textarea>`, `<option>`, `<svg><title>`).
fn raw_text_content(dom: &DomTree, node: NodeId) -> String {
    let mut out = String::new();
    let mut stack = vec![node];
    while let Some(id) = stack.pop() {
        if let Some(n) = dom.get_node(id) {
            match &n.data {
                NodeData::Text(t) => out.push_str(t),
                NodeData::Element(_) | NodeData::Document => {
                    let kids = dom.children(id);
                    for c in kids.into_iter().rev() {
                        stack.push(c);
                    }
                }
                NodeData::Comment(_) => {}
            }
        }
    }
    out
}

/// Computes the W3C AccName 1.2 accessible description for `node`.
fn compute_description_internal(
    dom: &DomTree,
    node: NodeId,
    computed_name: &str,
    name_source: NameSource,
) -> String {
    if dom.node_type(node) != Some(NodeType::Element) {
        return String::new();
    }

    // 1. `aria-describedby` IDREF traversal
    if let Some(dby) = dom.get_attribute(node, "aria-describedby") {
        let mut visited = HashSet::new();
        visited.insert(node);
        let mut parts = Vec::new();
        for id in dby.split_ascii_whitespace() {
            if let Some(target) = find_element_by_id(dom, id) {
                let (part, _) = compute_name_step(dom, target, &mut visited, true, false);
                let clean = collapse_whitespace(&part);
                if !clean.is_empty() {
                    parts.push(clean);
                }
            }
        }
        if !parts.is_empty() {
            return parts.join(" ");
        }
    }

    // 2. `aria-description` attribute (ARIA 1.3 / widely implemented)
    if let Some(desc) = dom.get_attribute(node, "aria-description") {
        let clean = collapse_whitespace(desc);
        if !clean.is_empty() {
            return clean;
        }
    }

    // 3. `placeholder` if it was NOT already used as the accessible name
    if name_source != NameSource::Placeholder
        && let Some(ph) = dom
            .get_attribute(node, "placeholder")
            .or_else(|| dom.get_attribute(node, "aria-placeholder"))
    {
        let clean = collapse_whitespace(ph);
        if !clean.is_empty() && clean != computed_name {
            return clean;
        }
    }

    // 4. `title` tooltip if it was NOT already used as the accessible name
    if name_source != NameSource::Title
        && let Some(title) = dom.get_attribute(node, "title")
    {
        let clean = collapse_whitespace(title);
        if !clean.is_empty() && clean != computed_name {
            return clean;
        }
    }

    // 5. `aria-errormessage` when `aria-invalid` is set
    if let Some(inv) = dom.get_attribute(node, "aria-invalid")
        && AriaInvalid::parse(inv).is_invalid()
        && let Some(err_ids) = dom.get_attribute(node, "aria-errormessage")
    {
        let mut visited = HashSet::new();
        visited.insert(node);
        let mut parts = Vec::new();
        for id in err_ids.split_ascii_whitespace() {
            if let Some(target) = find_element_by_id(dom, id) {
                let (part, _) = compute_name_step(dom, target, &mut visited, true, false);
                let clean = collapse_whitespace(&part);
                if !clean.is_empty() {
                    parts.push(clean);
                }
            }
        }
        if !parts.is_empty() {
            return parts.join(" ");
        }
    }

    String::new()
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_aria_roles_roundtrip_parse() {
        let roles = AriaRole::all_aria_roles();
        assert!(roles.len() >= 85, "expected 85+ ARIA 1.2 roles, got {}", roles.len());
        for &role in roles {
            let s = role.as_str();
            let parsed = AriaRole::from_token(s);
            assert_eq!(parsed, Some(role), "role {s:?} did not roundtrip");
        }
        // Abstract roles must not parse
        assert_eq!(AriaRole::from_token("roletype"), None);
        assert_eq!(AriaRole::from_token("widget"), None);
        assert_eq!(AriaRole::from_token("landmark"), None);
        // Fallback role list selects first recognized concrete role
        assert_eq!(
            AriaRole::parse_role_attr("unknown-role switch button"),
            Some(AriaRole::Switch)
        );
    }

    #[test]
    fn html_aam_header_footer_scoping() {
        let mut dom = DomTree::new();
        let body = dom.create_element("body");
        let top_header = dom.create_element("header");
        let article = dom.create_element("article");
        let nested_header = dom.create_element("header");
        let top_footer = dom.create_element("footer");

        dom.append_child(dom.root_id(), body).unwrap();
        dom.append_child(body, top_header).unwrap();
        dom.append_child(body, article).unwrap();
        dom.append_child(article, nested_header).unwrap();
        dom.append_child(body, top_footer).unwrap();

        assert_eq!(compute_role(&dom, top_header), AriaRole::Banner);
        assert_eq!(compute_role(&dom, nested_header), AriaRole::Generic);
        assert_eq!(compute_role(&dom, top_footer), AriaRole::ContentInfo);
    }

    #[test]
    fn presentational_conflict_resolution_preserves_focusable_button() {
        let mut dom = DomTree::new();
        let btn = dom.create_element("button");
        dom.set_attribute(btn, "role", "presentation").unwrap();
        dom.append_child(dom.root_id(), btn).unwrap();

        // Focusable <button role="presentation"> ignores presentation per ARIA 1.2 §5.2.8.1
        assert_eq!(compute_role(&dom, btn), AriaRole::Button);

        // Non-focusable <div role="presentation"> becomes Presentation
        let div = dom.create_element("div");
        dom.set_attribute(div, "role", "presentation").unwrap();
        dom.append_child(dom.root_id(), div).unwrap();
        assert_eq!(compute_role(&dom, div), AriaRole::Presentation);
    }

    #[test]
    fn accname_labelledby_beats_aria_label_and_content() {
        let mut dom = DomTree::new();
        let lbl = dom.create_element("span");
        dom.set_attribute(lbl, "id", "lbl1").unwrap();
        dom.set_attribute(lbl, "hidden", "").unwrap();
        let lbl_txt = dom.create_text("Billing Address");
        dom.append_child(lbl, lbl_txt).unwrap();

        let btn = dom.create_element("button");
        dom.set_attribute(btn, "aria-labelledby", "lbl1").unwrap();
        dom.set_attribute(btn, "aria-label", "Fallback").unwrap();
        let btn_txt = dom.create_text("Click");
        dom.append_child(btn, btn_txt).unwrap();

        dom.append_child(dom.root_id(), lbl).unwrap();
        dom.append_child(dom.root_id(), btn).unwrap();

        let res = compute_accname_full(&dom, btn);
        assert_eq!(res.name, "Billing Address");
        assert_eq!(res.name_source, NameSource::AriaLabelledBy);
    }
}
