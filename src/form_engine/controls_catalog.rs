//! Control metadata, state, and layout for the Visual FoxPro 9.0 SP2 form engine.
//!
//! Evidence is the published [VFP 9 SP2 Help] and [Hacker's Guide], with synthetic
//! unit tests. The catalog covers the 26 classes in this form-engine profile.
//! Geometry defaults are layout presets where the Help gives no numeric default.
//! Anchor conflicts are documented as invalid by the Help. Pixel rounding and
//! resize behavior for invalid or degenerate geometry are model conventions.
//!
//! [VFP 9 SP2 Help]: https://vfphelp.com/help/tableofcontents.htm
//! [Hacker's Guide]: https://hackfox.github.io/section4/

#![allow(
    dead_code,
    reason = "the standalone catalog is staged for form runtime integration"
)]

use std::collections::BTreeSet;
use std::ops::RangeInclusive;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PropertyDefault {
    Boolean(bool),
    Integer(i32),
    Number(f64),
    Text(&'static str),
}

use PropertyDefault::{Boolean, Integer, Number, Text};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ControlDefaults {
    pub width: Option<i32>,
    pub height: Option<i32>,
    /// Caption of the first designer instance. Numbered instances use their own names.
    pub caption: Option<&'static str>,
    /// Initial designer visibility. Programmatically created objects start hidden.
    pub visible: Option<bool>,
    pub enabled: Option<bool>,
    pub tab_stop: Option<bool>,
    pub anchor: Option<u8>,
    pub back_style: Option<i32>,
    pub border_style: Option<i32>,
}

impl ControlDefaults {
    const NONE: Self = Self {
        width: None,
        height: None,
        caption: None,
        visible: None,
        enabled: None,
        tab_stop: None,
        anchor: None,
        back_style: None,
        border_style: None,
    };

    const fn visual(width: i32, height: i32) -> Self {
        Self {
            width: Some(width),
            height: Some(height),
            visible: Some(true),
            enabled: Some(true),
            anchor: Some(0),
            ..Self::NONE
        }
    }

    const fn input(width: i32, height: i32) -> Self {
        Self {
            tab_stop: Some(true),
            ..Self::visual(width, height)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlMetadata {
    pub class: BaseControlClass,
    pub name: &'static str,
    pub is_visual: bool,
    pub defaults: ControlDefaults,
    pub additional_defaults: &'static [(&'static str, PropertyDefault)],
    pub events: &'static [&'static str],
}

impl ControlMetadata {
    /// Finds a property default using VFP's case-insensitive member names.
    pub fn default_property(self, name: &str) -> Option<PropertyDefault> {
        let defaults = self.defaults;
        let common = [
            ("Width", defaults.width.map(Integer)),
            ("Height", defaults.height.map(Integer)),
            ("Caption", defaults.caption.map(Text)),
            ("Visible", defaults.visible.map(Boolean)),
            ("Enabled", defaults.enabled.map(Boolean)),
            ("TabStop", defaults.tab_stop.map(Boolean)),
            (
                "Anchor",
                defaults.anchor.map(|value| Integer(i32::from(value))),
            ),
            ("BackStyle", defaults.back_style.map(Integer)),
            ("BorderStyle", defaults.border_style.map(Integer)),
        ];
        common
            .into_iter()
            .find_map(|(key, value)| name.eq_ignore_ascii_case(key).then_some(value).flatten())
            .or_else(|| {
                self.additional_defaults
                    .iter()
                    .find_map(|&(key, value)| name.eq_ignore_ascii_case(key).then_some(value))
            })
    }

    pub fn supports_event(self, name: &str) -> bool {
        self.events
            .iter()
            .any(|event| event.eq_ignore_ascii_case(name))
    }
}

// Shared events from the VFP Help class tables. The exceptions are listed
// explicitly so that a class does not inherit unsupported members.
macro_rules! pointer_events {
    ($($event:literal),* $(,)?) => {
        &[
            "Init", "Error", "Click", "MiddleClick", "MouseDown", "MouseEnter",
            "MouseLeave", "MouseMove", "MouseUp", "MouseWheel", "RightClick",
            "DragDrop", "DragOver", "OLECompleteDrag", "OLEDragDrop", "OLEDragOver",
            "OLEGiveFeedBack", "OLESetData", "OLEStartDrag", $($event),*
        ]
    };
}

macro_rules! input_events {
    ($($event:literal),* $(,)?) => {
        pointer_events!(
            "Destroy", "GotFocus", "LostFocus", "KeyPress", "ErrorMessage",
            "Message", "Valid", "When", $($event),*
        )
    };
}

const DISPLAY_EVENTS: &[&str] = pointer_events!("Destroy", "DblClick", "UIEnable");
const INPUT_CHANGE_EVENTS: &[&str] = input_events!(
    "DblClick",
    "UIEnable",
    "InteractiveChange",
    "ProgrammaticChange"
);
const GROUP_EVENTS: &[&str] = pointer_events!(
    "DblClick",
    "UIEnable",
    "ErrorMessage",
    "Message",
    "Valid",
    "When",
    "InteractiveChange",
    "ProgrammaticChange"
);
const CONTAINER_EVENTS: &[&str] = pointer_events!(
    "Destroy",
    "DblClick",
    "UIEnable",
    "GotFocus",
    "LostFocus",
    "Moved",
    "Resize"
);

macro_rules! control_catalog {
    ($($class:ident, $visual:literal, $defaults:expr, $properties:expr, $events:expr;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum BaseControlClass {
            $($class),*
        }

        impl BaseControlClass {
            pub const ALL: &'static [Self] = &[$(Self::$class),*];

            pub fn from_name(name: &str) -> Option<Self> {
                CONTROL_CATALOG
                    .iter()
                    .find(|entry| entry.name.eq_ignore_ascii_case(name))
                    .map(|entry| entry.class)
            }

            pub const fn metadata(self) -> &'static ControlMetadata {
                &CONTROL_CATALOG[self as usize]
            }
        }

        pub static CONTROL_CATALOG: &[ControlMetadata] = &[$(
            ControlMetadata {
                class: BaseControlClass::$class,
                name: stringify!($class),
                is_visual: $visual,
                defaults: $defaults,
                additional_defaults: $properties,
                events: $events,
            }
        ),*];
    };
}

const DEFAULT_GRID_ROW_HEIGHT: i32 = -1;
const DEFAULT_GRID_HEADER_HEIGHT: i32 = 20;
const DEFAULT_COLUMN_WIDTH: i32 = 100;
const DEFAULT_PAGE_COUNT: i32 = 2;
const DEFAULT_BUTTON_COUNT: i32 = 2;
const DEFAULT_INCREMENT: f64 = 1.0;
const DEFAULT_SPINNER_LOW: f64 = -2_147_483_647.0;
const DEFAULT_SPINNER_HIGH: f64 = 2_147_483_647.0;

control_catalog! {
    Form, true, ControlDefaults {
        caption: Some("Form1"),
        anchor: None,
        border_style: Some(3),
        ..ControlDefaults::input(375, 250)
    }, &[
        ("AutoCenter", Boolean(false)), ("hWnd", Integer(1)), ("ScaleMode", Integer(3)),
        ("ShowTips", Boolean(false)), ("WindowState", Integer(0)),
    ], &[
        "Activate", "AfterDock", "BeforeDock", "Click", "DblClick", "Deactivate",
        "Destroy", "DragDrop", "DragOver", "Error", "GotFocus", "Init", "KeyPress",
        "Load", "LostFocus", "MiddleClick", "MouseDown", "MouseMove", "MouseUp",
        "MouseWheel", "Moved", "OLECompleteDrag", "OLEDragDrop", "OLEDragOver",
        "OLEGiveFeedBack", "OLESetData", "OLEStartDrag", "Paint", "QueryUnload",
        "Resize", "RightClick", "Scrolled", "Undock", "Unload",
    ];
    FormSet, false, ControlDefaults {
        visible: Some(true),
        ..ControlDefaults::NONE
    }, &[("hWnd", Integer(1))], &[
        "Activate", "Deactivate", "Destroy", "Error", "Init", "Load",
        "ReadActivate", "ReadDeactivate", "ReadShow", "ReadValid", "ReadWhen", "Unload",
    ];
    Label, true, ControlDefaults {
        caption: Some("Label1"),
        back_style: Some(1),
        border_style: Some(0),
        ..ControlDefaults::visual(40, 17)
    }, &[("Alignment", Integer(0)), ("AutoSize", Boolean(false))], DISPLAY_EVENTS;
    TextBox, true, ControlDefaults {
        back_style: Some(1),
        border_style: Some(1),
        ..ControlDefaults::input(100, 23)
    }, &[("ControlSource", Text("")), ("ReadOnly", Boolean(false)), ("Value", Text(""))],
       input_events!("DblClick", "UIEnable", "InteractiveChange", "ProgrammaticChange",
           "RangeHigh", "RangeLow");
    EditBox, true, ControlDefaults {
        back_style: Some(1),
        border_style: Some(1),
        ..ControlDefaults::input(100, 50)
    }, &[("ControlSource", Text("")), ("ReadOnly", Boolean(false)), ("Value", Text(""))],
       INPUT_CHANGE_EVENTS;
    CommandButton, true, ControlDefaults {
        caption: Some("Command1"),
        ..ControlDefaults::input(84, 27)
    }, &[("Alignment", Integer(2)), ("Style", Integer(0))], input_events!("UIEnable");
    CommandGroup, true, ControlDefaults {
        back_style: Some(1),
        border_style: Some(1),
        ..ControlDefaults::visual(96, 72)
    }, &[("ButtonCount", Integer(DEFAULT_BUTTON_COUNT)), ("Value", Integer(0))], GROUP_EVENTS;
    OptionGroup, true, ControlDefaults {
        back_style: Some(1),
        border_style: Some(1),
        ..ControlDefaults::visual(96, 50)
    }, &[("ButtonCount", Integer(DEFAULT_BUTTON_COUNT)), ("Value", Integer(0))], GROUP_EVENTS;
    OptionButton, true, ControlDefaults {
        caption: Some("Option1"),
        back_style: Some(1),
        ..ControlDefaults::input(84, 17)
    }, &[("Alignment", Integer(0)), ("Style", Integer(0)), ("Value", Integer(0))],
       input_events!("DblClick");
    CheckBox, true, ControlDefaults {
        caption: Some("Check1"),
        back_style: Some(1),
        ..ControlDefaults::input(84, 17)
    }, &[("Alignment", Integer(0)), ("ReadOnly", Boolean(false)), ("Value", Integer(0))],
       INPUT_CHANGE_EVENTS;
    ComboBox, true, ControlDefaults {
        border_style: Some(1),
        ..ControlDefaults::input(100, 24)
    }, &[
        ("Style", Integer(0)), ("RowSourceType", Integer(0)), ("RowSource", Text("")),
        ("ListIndex", Integer(0)), ("DisplayValue", Text("")), ("Value", Text("")),
        ("ReadOnly", Boolean(false)),
    ], input_events!(
        "DblClick", "UIEnable", "InteractiveChange", "ProgrammaticChange",
        "DropDown", "DownClick", "UpClick", "RangeHigh", "RangeLow",
    );
    ListBox, true, ControlDefaults::input(100, 60), &[
        ("RowSourceType", Integer(0)), ("RowSource", Text("")), ("MultiSelect", Boolean(false)),
        ("ListIndex", Integer(0)), ("TopIndex", Integer(0)),
    ], input_events!(
        "DblClick", "UIEnable", "InteractiveChange", "ProgrammaticChange",
        "OnMoveItem", "RangeHigh", "RangeLow",
    );
    Spinner, true, ControlDefaults {
        border_style: Some(1),
        ..ControlDefaults::input(60, 23)
    }, &[
        ("Value", Number(0.0)), ("Increment", Number(DEFAULT_INCREMENT)),
        ("SpinnerLowValue", Number(DEFAULT_SPINNER_LOW)),
        ("SpinnerHighValue", Number(DEFAULT_SPINNER_HIGH)),
        ("KeyboardLowValue", Number(DEFAULT_SPINNER_LOW)),
        ("KeyboardHighValue", Number(DEFAULT_SPINNER_HIGH)),
        ("ReadOnly", Boolean(false)),
    ], input_events!(
        "DblClick", "UIEnable", "InteractiveChange", "ProgrammaticChange",
        "DownClick", "UpClick", "RangeHigh", "RangeLow",
    );
    Grid, true, ControlDefaults::input(200, 150), &[
        ("RecordSource", Text("")), ("RecordSourceType", Integer(1)), ("ColumnCount", Integer(-1)),
        ("RowHeight", Integer(DEFAULT_GRID_ROW_HEIGHT)),
        ("HeaderHeight", Integer(DEFAULT_GRID_HEADER_HEIGHT)), ("ActiveRow", Integer(0)),
        ("ActiveColumn", Integer(0)), ("DeleteMark", Boolean(true)), ("RecordMark", Boolean(true)),
        ("AllowAddNew", Boolean(false)), ("ReadOnly", Boolean(false)), ("HighlightStyle", Integer(0)),
    ], pointer_events!(
        "Destroy", "DblClick", "UIEnable", "KeyPress", "Valid", "When", "Moved", "Resize",
        "Scrolled", "Deleted", "BeforeRowColChange", "AfterRowColChange",
    );
    Column, true, ControlDefaults {
        width: Some(DEFAULT_COLUMN_WIDTH),
        visible: Some(true),
        enabled: Some(true),
        ..ControlDefaults::NONE
    }, &[
        ("ControlSource", Text("")), ("ReadOnly", Boolean(false)), ("Sparse", Boolean(true)),
        ("DynamicBackColor", Text("")), ("DynamicForeColor", Text("")),
        ("CurrentControl", Text("Text1")), ("Alignment", Integer(3)),
    ], &["Destroy", "Error", "Init", "MouseEnter", "MouseLeave", "MouseMove", "MouseWheel", "Moved", "Resize"];
    Header, true, ControlDefaults {
        caption: Some("Header1"),
        ..ControlDefaults::NONE
    }, &[("Alignment", Integer(0))], &[
        "Click", "DblClick", "Destroy", "Error", "Init", "MiddleClick", "MouseDown",
        "MouseEnter", "MouseLeave", "MouseMove", "MouseUp", "MouseWheel", "RightClick",
    ];
    PageFrame, true, ControlDefaults::input(200, 150), &[
        ("PageCount", Integer(DEFAULT_PAGE_COUNT)), ("ActivePage", Integer(1)),
        ("Tabs", Boolean(true)), ("TabOrientation", Integer(0)), ("TabStretch", Integer(1)),
    ], pointer_events!("Destroy", "DblClick", "UIEnable", "Moved", "Resize");
    Page, true, ControlDefaults {
        caption: Some("Page1"),
        enabled: Some(true),
        tab_stop: Some(true),
        back_style: Some(1),
        ..ControlDefaults::NONE
    }, &[("ToolTipText", Text(""))], pointer_events!("Destroy", "DblClick", "Activate", "Deactivate");
    Container, true, ControlDefaults {
        back_style: Some(1),
        ..ControlDefaults::input(100, 100)
    }, &[], CONTAINER_EVENTS;
    Control, true, ControlDefaults {
        back_style: Some(1),
        ..ControlDefaults::input(100, 100)
    }, &[], CONTAINER_EVENTS;
    Shape, true, ControlDefaults {
        back_style: Some(1),
        border_style: Some(1),
        ..ControlDefaults::visual(50, 50)
    }, &[], DISPLAY_EVENTS;
    Line, true, ControlDefaults {
        border_style: Some(1),
        ..ControlDefaults::visual(50, 0)
    }, &[], DISPLAY_EVENTS;
    Image, true, ControlDefaults {
        back_style: Some(1),
        border_style: Some(0),
        ..ControlDefaults::visual(100, 100)
    }, &[("Picture", Text(""))], DISPLAY_EVENTS;
    Timer, false, ControlDefaults {
        width: Some(23),
        height: Some(23),
        enabled: Some(true),
        ..ControlDefaults::NONE
    }, &[("Interval", Integer(0))], &["Destroy", "Error", "Init", "Timer"];
    Toolbar, true, ControlDefaults {
        caption: Some(""),
        ..ControlDefaults::visual(100, 28)
    }, &[("Left", Integer(0)), ("Top", Integer(0)), ("ControlCount", Integer(0))],
       pointer_events!("Destroy", "AfterDock", "BeforeDock", "Moved", "Resize", "Undock");
    Separator, true, ControlDefaults {
        caption: Some(""),
        ..ControlDefaults::visual(100, 28)
    }, &[("Left", Integer(0)), ("Top", Integer(0))], &["Destroy", "Error", "Init"];
}

pub(super) fn is_text_editor(base_class: &str) -> bool {
    matches!(
        BaseControlClass::from_name(base_class),
        Some(
            BaseControlClass::TextBox
                | BaseControlClass::EditBox
                | BaseControlClass::ComboBox
                | BaseControlClass::Spinner
        )
    )
}

pub(crate) fn is_ole_control(base_class: &str) -> bool {
    ["olecontrol", "oleboundcontrol"]
        .iter()
        .any(|name| base_class.eq_ignore_ascii_case(name))
}

/// Defaults for additional scalar members exposed by the live form host.
pub(super) fn runtime_default(base_class: &str, property: &str) -> Option<PropertyDefault> {
    let class = BaseControlClass::from_name(base_class);
    if let Some(value) = class.and_then(|class| class.metadata().default_property(property)) {
        return Some(value);
    }
    use BaseControlClass::*;
    let ole = is_ole_control(base_class);
    let visual = ole || class.is_some_and(|class| class.metadata().is_visual);
    let form = class == Some(Form);
    let text = matches!(
        class,
        Some(
            Form | Label
                | TextBox
                | EditBox
                | CommandButton
                | OptionButton
                | CheckBox
                | ComboBox
                | ListBox
                | Spinner
                | Grid
                | Column
                | Header
                | PageFrame
                | Page
        )
    );
    let editor = matches!(class, Some(TextBox | EditBox | ComboBox | Spinner));
    let list = matches!(class, Some(ComboBox | ListBox));
    let picture = ole
        || matches!(
            class,
            Some(Image | CommandButton | OptionButton | CheckBox | Header | Page | Form)
        );
    Some(match property {
        "tag" | "comment" => Text(""),
        "left" | "top" if visual || class == Some(Timer) => Integer(0),
        "width" | "height" if visual => Integer(0),
        "enabled" | "visible" if visual => Boolean(true),
        "caption" | "value" if visual => Text(""),
        "anchor" | "helpcontextid" | "mousepointer" | "tabindex" if visual => Integer(0),
        "tabstop" if visual => Boolean(false),
        "themes" if visual => Boolean(true),
        "whatsthishelp" if form => Boolean(false),
        "whatsthishelpid" if visual => Integer(0),
        "tooltiptext" | "statusbartext" if visual => Text(""),
        "forecolor" if visual => Integer(0),
        "backcolor" if visual => Integer(0xff_ffff),
        "fontname" if text => Text("Arial"),
        "fontsize" if text => Integer(9),
        "fontbold" | "fontitalic" | "fontunderline" | "fontstrikethru" | "fontoutline"
        | "fontshadow" | "fontcondense" | "fontextend"
            if text =>
        {
            Boolean(false)
        }
        "disabledforecolor" | "selectedbackcolor" if text => Integer(0x80_8080),
        "disabledbackcolor" | "selectedforecolor" if text => Integer(0xff_ffff),
        "borderwidth" if visual => Integer(1),
        "bordercolor" | "fillcolor" if visual => Integer(0),
        "backstyle" if visual => Integer(1),
        "borderstyle" | "specialeffect" if visual => Integer(0),
        "fillstyle" if matches!(class, Some(Form | Shape)) => Integer(1),
        "currentx" | "currenty" | "drawmode" | "drawstyle" if form => Integer(0),
        "drawwidth" if form => Integer(1),
        "controlbox" | "closable" | "maxbutton" | "minbutton" | "movable" if form => Boolean(true),
        "lockscreen" | "keypreview" | "alwaysontop" | "desktop" | "halfheightcaption"
        | "showtips" | "autoscroll"
            if form =>
        {
            Boolean(false)
        }
        "clipcontrols" if matches!(class, Some(Form | Container | Control | Page)) => Boolean(true),
        "windowtype" | "showwindow" | "maxwidth" | "maxheight" | "minwidth" | "minheight"
        | "viewportleft" | "viewporttop"
            if form =>
        {
            Integer(0)
        }
        "titlebar" | "datasession" | "datasessionid" if form => Integer(1),
        "icon" if form => Text(""),
        "scrollbars" if class == Some(Grid) => Integer(3),
        "scrollbars" if matches!(class, Some(Form | EditBox)) => Integer(0),
        "leftcolumn" if class == Some(Grid) => Integer(1),
        "relativerow" | "relativecolumn" if class == Some(Grid) => Integer(0),
        "picture" | "downpicture" | "disabledpicture" if picture => Text(""),
        "pictureposition" if picture => Integer(0),
        "style" | "alignment" if text => Integer(0),
        "wordwrap" | "autosize" if text => Boolean(false),
        "inputmask" | "format" | "passwordchar" | "seltext" if editor => Text(""),
        "maxlength" | "selstart" | "sellength" if editor => Integer(0),
        "margin" if text => Integer(0),
        "selectonentry" if editor => Boolean(false),
        "controlsource"
            if editor || list || ole || matches!(class, Some(CheckBox | OptionGroup)) =>
        {
            Text("")
        }
        "readonly" if editor || list || ole => Boolean(false),
        "multiselect" if list => Boolean(false),
        "sorted" if ole => Boolean(false),
        "listcount" | "topindex" if list => Integer(0),
        "text" | "displayvalue" if editor => Text(""),
        "displayvalue" if list => Text(""),
        "initialselectedalias" if base_class.eq_ignore_ascii_case("dataenvironment") => Text(""),
        "autoopentables" | "autoclosetables"
            if base_class.eq_ignore_ascii_case("dataenvironment") =>
        {
            Boolean(true)
        }
        "alias" | "database" | "cursorsource" | "order"
            if base_class.eq_ignore_ascii_case("cursor") =>
        {
            Text("")
        }
        "childalias" | "parentalias" | "relationalexpr"
            if base_class.eq_ignore_ascii_case("relation") =>
        {
            Text("")
        }
        _ => return None,
    })
}

/// The eight border flags in the requested 0–255 subset of the VFP Anchor property.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnchorFlags(pub u8);

impl AnchorFlags {
    pub const TOP_ABSOLUTE: u8 = 1;
    pub const LEFT_ABSOLUTE: u8 = 2;
    pub const BOTTOM_ABSOLUTE: u8 = 4;
    pub const RIGHT_ABSOLUTE: u8 = 8;
    pub const TOP_RELATIVE: u8 = 16;
    pub const LEFT_RELATIVE: u8 = 32;
    pub const BOTTOM_RELATIVE: u8 = 64;
    pub const RIGHT_RELATIVE: u8 = 128;

    /// VFP rejects absolute and relative flags on the same edge.
    pub const fn is_valid(self) -> bool {
        self.0 & (self.0 >> 4) == 0
    }
}

#[derive(Clone, Copy)]
enum EdgeAnchor {
    Free,
    Absolute,
    Relative,
}

impl EdgeAnchor {
    fn from_flags(flags: u8, absolute: u8, relative: u8) -> Self {
        if flags & absolute != 0 {
            Self::Absolute
        } else if flags & relative != 0 {
            Self::Relative
        } else {
            Self::Free
        }
    }

    fn margin(self, original: i128, resized: i128, margin: i128) -> i128 {
        if matches!(self, Self::Relative) && original > 0 {
            let scaled = margin * resized;
            (scaled + scaled.signum() * (original / 2)) / original
        } else {
            margin
        }
    }
}

/// Resizes a rectangle from its original parent size and original anchor-time
/// geometry. Positions can lie outside the parent. Width and height are
/// clamped to zero when anchored edges cross.
///
/// Relative margins scale with the parent axis, rounded to the nearest pixel
/// with ties away from zero. A relative margin stays fixed on a zero-sized
/// original axis. For conflicting flags, the absolute flag takes precedence.
/// Use [`AnchorFlags::is_valid`] to reject such values at a property boundary.
pub fn apply_anchor(
    original: (i32, i32),
    rect: (i32, i32, i32, i32),
    anchor: u8,
    resized: (i32, i32),
) -> (i32, i32, i32, i32) {
    let (left, width) = resize_axis(
        original.0,
        resized.0,
        rect.0,
        rect.2,
        EdgeAnchor::from_flags(
            anchor,
            AnchorFlags::LEFT_ABSOLUTE,
            AnchorFlags::LEFT_RELATIVE,
        ),
        EdgeAnchor::from_flags(
            anchor,
            AnchorFlags::RIGHT_ABSOLUTE,
            AnchorFlags::RIGHT_RELATIVE,
        ),
    );
    let (top, height) = resize_axis(
        original.1,
        resized.1,
        rect.1,
        rect.3,
        EdgeAnchor::from_flags(anchor, AnchorFlags::TOP_ABSOLUTE, AnchorFlags::TOP_RELATIVE),
        EdgeAnchor::from_flags(
            anchor,
            AnchorFlags::BOTTOM_ABSOLUTE,
            AnchorFlags::BOTTOM_RELATIVE,
        ),
    );
    (left, top, width, height)
}

fn resize_axis(
    original: i32,
    resized: i32,
    position: i32,
    extent: i32,
    leading: EdgeAnchor,
    trailing: EdgeAnchor,
) -> (i32, i32) {
    let original = i128::from(original.max(0));
    let resized = i128::from(resized.max(0));
    let position = i128::from(position);
    let extent = i128::from(extent.max(0));
    let start = leading.margin(original, resized, position);
    let end = resized - trailing.margin(original, resized, original - position - extent);
    let (start, extent) = match (leading, trailing) {
        (_, EdgeAnchor::Free) => (start, extent),
        (EdgeAnchor::Free, _) => (end - extent, extent),
        _ => (start, (end - start).max(0)),
    };
    (
        start.clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32,
        extent.min(i128::from(i32::MAX)) as i32,
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum RecordSourceType {
    Table = 0,
    #[default]
    Alias = 1,
    Prompt = 2,
    Query = 3,
    SqlStatement = 4,
}

impl RecordSourceType {
    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Table),
            1 => Some(Self::Alias),
            2 => Some(Self::Prompt),
            3 => Some(Self::Query),
            4 => Some(Self::SqlStatement),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum HighlightStyle {
    #[default]
    None = 0,
    CurrentRow = 1,
    Persistent = 2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum HeaderAlignment {
    #[default]
    Left = 0,
    Right = 1,
    Center = 2,
    TopLeft = 4,
    TopRight = 5,
    TopCenter = 6,
    BottomLeft = 7,
    BottomRight = 8,
    BottomCenter = 9,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridHeader {
    pub caption: String,
    pub alignment: HeaderAlignment,
}

impl Default for GridHeader {
    fn default() -> Self {
        Self {
            caption: "Header1".into(),
            alignment: HeaderAlignment::Left,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridColumn {
    pub control_source: String,
    pub width: i32,
    pub read_only: bool,
    pub sparse: bool,
    pub dynamic_back_color: String,
    pub dynamic_fore_color: String,
    pub header: GridHeader,
    pub current_control: String,
}

impl Default for GridColumn {
    fn default() -> Self {
        Self {
            control_source: String::new(),
            width: DEFAULT_COLUMN_WIDTH,
            read_only: false,
            sparse: true,
            dynamic_back_color: String::new(),
            dynamic_fore_color: String::new(),
            header: GridHeader::default(),
            current_control: "Text1".into(),
        }
    }
}

/// A cell in display order. Row and column are both one-based.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridCell {
    pub row: usize,
    pub column: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeforeRowColChange {
    pub current: Option<GridCell>,
    pub target: GridCell,
}

impl BeforeRowColChange {
    /// The nColIndex argument passed before the move.
    pub fn column_index(self) -> usize {
        self.current.map_or(0, |cell| cell.column)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AfterRowColChange {
    pub previous: Option<GridCell>,
    pub current: GridCell,
}

impl AfterRowColChange {
    /// The nColIndex argument passed after the move.
    pub fn column_index(self) -> usize {
        self.current.column
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridTransition {
    pub before: BeforeRowColChange,
    pub after: AfterRowColChange,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridModel {
    pub record_source: String,
    pub record_source_type: RecordSourceType,
    /// A negative height requests the caller's font-derived height.
    pub row_height: i32,
    pub header_height: i32,
    pub delete_mark: bool,
    pub record_mark: bool,
    pub allow_add_new: bool,
    pub read_only: bool,
    pub highlight_style: HighlightStyle,
    /// When true, ColumnCount reports -1 and columns come from the record source.
    pub auto_columns: bool,
    columns: Vec<GridColumn>,
    row_count: usize,
    top_row: usize,
    visible_rows: usize,
    has_focus: bool,
    current_cell: Option<GridCell>,
}

impl Default for GridModel {
    fn default() -> Self {
        Self {
            record_source: String::new(),
            record_source_type: RecordSourceType::Alias,
            row_height: DEFAULT_GRID_ROW_HEIGHT,
            header_height: DEFAULT_GRID_HEADER_HEIGHT,
            delete_mark: true,
            record_mark: true,
            allow_add_new: false,
            read_only: false,
            highlight_style: HighlightStyle::None,
            auto_columns: true,
            columns: Vec::new(),
            row_count: 0,
            top_row: 1,
            visible_rows: usize::MAX,
            has_focus: false,
            current_cell: None,
        }
    }
}

impl GridModel {
    pub const MAX_COLUMNS: usize = 255;

    /// Creates a grid with explicitly configured columns.
    pub fn new(row_count: usize, columns: Vec<GridColumn>) -> Option<Self> {
        (columns.len() <= Self::MAX_COLUMNS).then(|| Self {
            columns,
            row_count,
            auto_columns: false,
            ..Self::default()
        })
    }

    pub fn column_count(&self) -> i32 {
        if self.auto_columns {
            -1
        } else {
            self.columns.len() as i32
        }
    }

    pub fn columns(&self) -> &[GridColumn] {
        &self.columns
    }

    pub fn columns_mut(&mut self) -> &mut [GridColumn] {
        &mut self.columns
    }

    /// Replaces the materialized columns, preserving auto-column mode.
    pub fn set_columns(&mut self, columns: Vec<GridColumn>) -> bool {
        if columns.len() > Self::MAX_COLUMNS {
            return false;
        }
        self.columns = columns;
        if self
            .current_cell
            .is_some_and(|cell| cell.column > self.columns.len())
        {
            self.current_cell = None;
        }
        true
    }

    pub fn row_count(&self) -> usize {
        self.row_count
    }

    pub fn set_row_count(&mut self, row_count: usize) {
        self.row_count = row_count;
        self.top_row = self.top_row.min(row_count.max(1));
        if self.current_cell.is_some_and(|cell| cell.row > row_count) {
            self.current_cell = None;
        }
    }

    pub fn current_cell(&self) -> Option<GridCell> {
        self.current_cell
    }

    pub fn set_focus(&mut self, has_focus: bool) {
        self.has_focus = has_focus;
    }

    /// Returns the one-based row within the visible window, or zero when inactive.
    pub fn active_row(&self) -> usize {
        match (self.has_focus, self.current_cell, self.visible_window()) {
            (true, Some(cell), Some(window)) if window.contains(&cell.row) => {
                cell.row - *window.start() + 1
            }
            _ => 0,
        }
    }

    pub fn active_column(&self) -> usize {
        if self.has_focus {
            self.current_cell.map_or(0, |cell| cell.column)
        } else {
            0
        }
    }

    pub fn set_visible_rows(&mut self, rows: usize) {
        self.visible_rows = rows;
        if let Some(cell) = self.current_cell {
            self.reveal_row(cell.row);
        }
    }

    /// Fits complete data rows beneath the header. Font measurement stays with
    /// the caller for the automatic row height.
    pub fn resize_viewport(&mut self, height: u32, auto_row_height: u32) {
        let header = self.header_height.max(0) as u32;
        let row = u32::try_from(self.row_height).unwrap_or(auto_row_height);
        let rows = height.saturating_sub(header).checked_div(row).unwrap_or(0);
        self.set_visible_rows(rows as usize);
    }

    /// Scrolls without changing the current record.
    pub fn set_top_row(&mut self, row: usize) -> bool {
        if row == 0 || row > self.row_count {
            return false;
        }
        self.top_row = row;
        true
    }

    /// The first and last displayed rows in the record order.
    pub fn visible_window(&self) -> Option<RangeInclusive<usize>> {
        if self.row_count == 0 || self.visible_rows == 0 {
            return None;
        }
        let end = self.top_row.saturating_add(self.visible_rows - 1);
        Some(self.top_row..=end.min(self.row_count))
    }

    pub fn select_row(&mut self, row: usize) -> Option<GridTransition> {
        self.select_cell(GridCell {
            row,
            column: self.current_cell.map_or(1, |cell| cell.column),
        })
    }

    pub fn select_column(&mut self, column: usize) -> Option<GridTransition> {
        self.select_cell(GridCell {
            row: self.current_cell.map_or(1, |cell| cell.row),
            column,
        })
    }

    pub fn move_next_row(&mut self) -> Option<GridTransition> {
        self.select_row(
            self.current_cell
                .map_or(0, |cell| cell.row)
                .checked_add(1)?,
        )
    }

    pub fn move_prev_row(&mut self) -> Option<GridTransition> {
        self.select_row(self.current_cell?.row - 1)
    }

    pub fn select_cell(&mut self, target: GridCell) -> Option<GridTransition> {
        self.try_select_cell(target, |_| true)
    }

    /// Calls the before handler ahead of any state changes. A false return
    /// vetoes the move. The caller can dispatch the returned after event.
    pub fn try_select_cell(
        &mut self,
        target: GridCell,
        before_handler: impl FnOnce(BeforeRowColChange) -> bool,
    ) -> Option<GridTransition> {
        if target.row == 0
            || target.row > self.row_count
            || target.column == 0
            || target.column > self.columns.len()
        {
            return None;
        }
        if self.current_cell == Some(target) {
            self.has_focus = true;
            self.reveal_row(target.row);
            return None;
        }
        let before = BeforeRowColChange {
            current: self.current_cell,
            target,
        };
        if !before_handler(before) {
            return None;
        }
        self.current_cell = Some(target);
        self.has_focus = true;
        self.reveal_row(target.row);
        Some(GridTransition {
            before,
            after: AfterRowColChange {
                previous: before.current,
                current: target,
            },
        })
    }

    fn reveal_row(&mut self, row: usize) {
        if self.visible_rows > 0 {
            self.top_row = self
                .top_row
                .clamp(row.saturating_sub(self.visible_rows - 1).max(1), row);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum TabOrientation {
    #[default]
    Top = 0,
    Bottom = 1,
    Left = 2,
    Right = 3,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum TabStretch {
    Stack = 0,
    #[default]
    Clip = 1,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageModel {
    pub caption: String,
    pub enabled: bool,
    pub tool_tip_text: String,
    /// Child object names within this page.
    pub child_controls: Vec<String>,
}

impl Default for PageModel {
    fn default() -> Self {
        Self {
            caption: "Page1".into(),
            enabled: true,
            tool_tip_text: String::new(),
            child_controls: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageFrameModel {
    pub tabs: bool,
    pub tab_orientation: TabOrientation,
    pub tab_stretch: TabStretch,
    pages: Vec<PageModel>,
    active_page: usize,
}

impl Default for PageFrameModel {
    fn default() -> Self {
        let mut frame = Self {
            tabs: true,
            tab_orientation: TabOrientation::Top,
            tab_stretch: TabStretch::Clip,
            pages: Vec::new(),
            active_page: 0,
        };
        frame.set_page_count(DEFAULT_PAGE_COUNT as usize);
        frame
    }
}

impl PageFrameModel {
    pub const MAX_PAGES: usize = 99;

    pub fn new(pages: Vec<PageModel>) -> Option<Self> {
        if pages.len() > Self::MAX_PAGES {
            return None;
        }
        Some(Self {
            active_page: Self::first_enabled(&pages),
            pages,
            tabs: true,
            tab_orientation: TabOrientation::Top,
            tab_stretch: TabStretch::Clip,
        })
    }

    fn first_enabled(pages: &[PageModel]) -> usize {
        pages
            .iter()
            .position(|page| page.enabled)
            .map_or(0, |index| index + 1)
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn active_page(&self) -> usize {
        self.active_page
    }

    pub fn pages(&self) -> &[PageModel] {
        &self.pages
    }

    pub fn page_mut(&mut self, page: usize) -> Option<&mut PageModel> {
        self.pages.get_mut(page.checked_sub(1)?)
    }

    /// Adds numbered pages or removes pages beyond the new count.
    pub fn set_page_count(&mut self, count: usize) -> bool {
        if count > Self::MAX_PAGES {
            return false;
        }
        let next = self.pages.len() + 1;
        self.pages.truncate(count);
        self.pages.extend((next..=count).map(|page| PageModel {
            caption: format!("Page{page}"),
            ..PageModel::default()
        }));
        if self.active_page == 0 || self.active_page > count {
            self.active_page = Self::first_enabled(&self.pages);
        }
        true
    }

    /// Returns (deactivated page, activated page) for a change. A zero
    /// deactivated page means that no page was previously active.
    pub fn activate_page(&mut self, page: usize) -> Option<(usize, usize)> {
        let target = self.pages.get(page.checked_sub(1)?)?;
        if !target.enabled || page == self.active_page {
            return None;
        }
        Some((std::mem::replace(&mut self.active_page, page), page))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ButtonModel {
    pub name: String,
    pub caption: String,
    pub enabled: bool,
}

macro_rules! button_group {
    ($name:ident, $prefix:literal, $select:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct $name {
            pub enabled: bool,
            buttons: Vec<ButtonModel>,
            value: usize,
        }

        impl Default for $name {
            fn default() -> Self {
                let mut group = Self::new(Vec::new());
                group.set_button_count(DEFAULT_BUTTON_COUNT as usize);
                group
            }
        }

        impl $name {
            pub fn new(buttons: Vec<ButtonModel>) -> Self {
                Self {
                    enabled: true,
                    buttons,
                    value: 0,
                }
            }

            pub fn buttons(&self) -> &[ButtonModel] {
                &self.buttons
            }

            pub fn buttons_mut(&mut self) -> &mut [ButtonModel] {
                &mut self.buttons
            }

            pub fn button_count(&self) -> usize {
                self.buttons.len()
            }

            /// The one-based button number, or zero before a button is chosen.
            pub fn value(&self) -> usize {
                self.value
            }

            pub fn set_button_count(&mut self, count: usize) {
                let next = self.buttons.len() + 1;
                self.buttons.truncate(count);
                self.buttons.extend((next..=count).map(|index| {
                    let name = format!("{}{index}", $prefix);
                    ButtonModel {
                        caption: name.clone(),
                        name,
                        enabled: true,
                    }
                }));
                if self.value > count {
                    self.value = 0;
                }
            }

            pub fn $select(&mut self, button: usize) -> bool {
                let Some(index) = button.checked_sub(1) else {
                    return false;
                };
                if !self.enabled || !self.buttons.get(index).is_some_and(|button| button.enabled) {
                    return false;
                }
                self.value = button;
                true
            }
        }
    };
}

button_group!(OptionGroupModel, "Option", select);
button_group!(CommandGroupModel, "Command", press);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpinnerModel {
    pub value: f64,
    pub spinner_low_value: f64,
    pub spinner_high_value: f64,
    pub keyboard_low_value: f64,
    pub keyboard_high_value: f64,
    pub increment: f64,
}

impl Default for SpinnerModel {
    fn default() -> Self {
        Self {
            value: 0.0,
            spinner_low_value: DEFAULT_SPINNER_LOW,
            spinner_high_value: DEFAULT_SPINNER_HIGH,
            keyboard_low_value: DEFAULT_SPINNER_LOW,
            keyboard_high_value: DEFAULT_SPINNER_HIGH,
            increment: DEFAULT_INCREMENT,
        }
    }
}

impl SpinnerModel {
    pub fn step_up(&mut self) -> f64 {
        self.step(self.increment)
    }

    pub fn step_down(&mut self) -> f64 {
        self.step(-self.increment)
    }

    /// Clamps a proposed keyboard value. NaN and inverted bounds are invalid.
    pub fn clamp(&self, value: f64) -> Option<f64> {
        clamp_spinner(value, self.keyboard_low_value, self.keyboard_high_value)
    }

    /// Keyboard entry is valid only when it is already within its own limits.
    pub fn set_keyboard_value(&mut self, value: f64) -> bool {
        if !value.is_finite() || self.clamp(value) != Some(value) {
            return false;
        }
        self.value = value;
        true
    }

    fn step(&mut self, delta: f64) -> f64 {
        if delta.is_finite()
            && let Some(value) = clamp_spinner(
                self.value + delta,
                self.spinner_low_value,
                self.spinner_high_value,
            )
            && value.is_finite()
        {
            self.value = value;
        }
        self.value
    }
}

fn clamp_spinner(value: f64, low: f64, high: f64) -> Option<f64> {
    (!value.is_nan() && low <= high).then(|| value.clamp(low, high))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ComboBoxStyle {
    #[default]
    DropDownCombo = 0,
    DropDownList = 2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum RowSourceType {
    #[default]
    None = 0,
    Value = 1,
    Alias = 2,
    SqlStatement = 3,
    Query = 4,
    Array = 5,
    Fields = 6,
    Files = 7,
    FieldStructure = 8,
    Popup = 9,
    Collection = 10,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ListValue {
    Text(String),
    Number(f64),
}

impl Default for ListValue {
    fn default() -> Self {
        Self::Text(String::new())
    }
}

/// A resolved row with the first-column display text and its bound value.
#[derive(Clone, Debug, PartialEq)]
pub struct ComboItem {
    pub display_text: String,
    pub value: ListValue,
}

impl From<&str> for ComboItem {
    fn from(text: &str) -> Self {
        Self {
            display_text: text.into(),
            value: ListValue::Text(text.into()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComboBoxModel {
    pub style: ComboBoxStyle,
    pub row_source_type: RowSourceType,
    pub row_source: String,
    items: Vec<ComboItem>,
    list_index: usize,
    display_value: String,
    value: ListValue,
}

impl ComboBoxModel {
    pub fn new(style: ComboBoxStyle, items: Vec<ComboItem>) -> Self {
        Self {
            style,
            items,
            ..Self::default()
        }
    }

    pub fn items(&self) -> &[ComboItem] {
        &self.items
    }

    pub fn set_items(&mut self, items: Vec<ComboItem>) {
        self.items = items;
        self.select(0);
    }

    pub fn list_index(&self) -> usize {
        self.list_index
    }

    pub fn display_value(&self) -> &str {
        &self.display_value
    }

    pub fn value(&self) -> &ListValue {
        &self.value
    }

    /// Selects a one-based item. Zero clears the selection and display.
    pub fn select(&mut self, index: usize) -> bool {
        if index == 0 {
            self.list_index = 0;
            self.display_value.clear();
            self.value = ListValue::default();
        } else if let Some(item) = self.items.get(index - 1) {
            self.list_index = index;
            self.display_value.clone_from(&item.display_text);
            self.value.clone_from(&item.value);
        } else {
            return false;
        }
        true
    }

    /// Accepts editable combo text. An exact text match chooses the first such row.
    /// Unmatched text is displayed with ListIndex zero and an empty Value.
    pub fn input_text(&mut self, text: &str) -> bool {
        if self.style != ComboBoxStyle::DropDownCombo {
            return false;
        }
        if let Some(index) = self.items.iter().position(|item| item.display_text == text) {
            return self.select(index + 1);
        }
        self.select(0);
        self.display_value.push_str(text);
        true
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListBoxModel {
    pub row_source_type: RowSourceType,
    pub row_source: String,
    multi_select: bool,
    items: Vec<String>,
    selected: BTreeSet<usize>,
    list_index: usize,
    top_index: usize,
}

impl ListBoxModel {
    pub fn new(items: Vec<String>) -> Self {
        Self {
            top_index: usize::from(!items.is_empty()),
            items,
            ..Self::default()
        }
    }

    pub fn items(&self) -> &[String] {
        &self.items
    }

    pub fn set_items(&mut self, items: Vec<String>) {
        self.items = items;
        self.selected.clear();
        self.list_index = 0;
        self.top_index = usize::from(!self.items.is_empty());
    }

    pub fn multi_select(&self) -> bool {
        self.multi_select
    }

    pub fn set_multi_select(&mut self, multi_select: bool) {
        if self.multi_select && !multi_select {
            self.list_index = if self.selected.contains(&self.list_index) {
                self.list_index
            } else {
                self.selected.first().copied().unwrap_or(0)
            };
            self.selected.retain(|index| *index == self.list_index);
        }
        self.multi_select = multi_select;
    }

    /// The one-based selection border position, or zero when no item has it.
    pub fn list_index(&self) -> usize {
        self.list_index
    }

    pub fn top_index(&self) -> usize {
        self.top_index
    }

    pub fn set_top_index(&mut self, index: usize) -> bool {
        if index == 0 || index > self.items.len() {
            return false;
        }
        self.top_index = index;
        true
    }

    pub fn selected(&self, index: usize) -> bool {
        self.selected.contains(&index)
    }

    pub fn selected_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.selected.iter().copied()
    }

    /// Chooses a one-based item and moves the selection border to it. Passing
    /// zero clears the selection and border.
    pub fn select(&mut self, index: usize) -> bool {
        if index == 0 {
            self.selected.clear();
        } else if !self.set_selected(index, true) {
            return false;
        }
        self.list_index = index;
        true
    }

    /// Sets one highlight. In multi-selection mode, this preserves ListIndex.
    pub fn set_selected(&mut self, index: usize, selected: bool) -> bool {
        if index == 0 || index > self.items.len() {
            return false;
        }
        if selected {
            if !self.multi_select {
                self.selected.clear();
                self.list_index = index;
            }
            self.selected.insert(index);
        } else {
            self.selected.remove(&index);
            if !self.multi_select && self.list_index == index {
                self.list_index = 0;
            }
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimerModel {
    /// Milliseconds between ticks. Zero suppresses Timer events.
    pub interval: u32,
    pub enabled: bool,
}

impl Default for TimerModel {
    fn default() -> Self {
        Self {
            interval: 0,
            enabled: true,
        }
    }
}

impl TimerModel {
    /// Elapsed time is measured from activation or the most recent tick.
    pub fn should_fire(&self, elapsed_ms: u64) -> bool {
        self.enabled && self.interval > 0 && elapsed_ms >= u64::from(self.interval)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! class_case {
        ($test:ident, $class:ident, $event:literal, $property:literal, $value:expr) => {
            #[test]
            fn $test() {
                let class = BaseControlClass::$class;
                let name = stringify!($class);
                let metadata = class.metadata();
                assert_eq!(
                    BaseControlClass::from_name(&name.to_ascii_lowercase()),
                    Some(class)
                );
                assert_eq!(metadata.class, class);
                assert_eq!(metadata.name, name);
                assert!(metadata.supports_event($event));
                assert_eq!(metadata.default_property($property), Some($value));
            }
        };
    }

    class_case!(catalog_form, Form, "queryunload", "BorderStyle", Integer(3));
    class_case!(
        catalog_form_set,
        FormSet,
        "ReadActivate",
        "Visible",
        Boolean(true)
    );
    class_case!(catalog_label, Label, "Click", "Caption", Text("Label1"));
    class_case!(
        catalog_text_box,
        TextBox,
        "InteractiveChange",
        "Value",
        Text("")
    );
    class_case!(
        catalog_edit_box,
        EditBox,
        "ProgrammaticChange",
        "tabstop",
        Boolean(true)
    );
    class_case!(
        catalog_command_button,
        CommandButton,
        "Valid",
        "Alignment",
        Integer(2)
    );
    class_case!(
        catalog_command_group,
        CommandGroup,
        "When",
        "ButtonCount",
        Integer(2)
    );
    class_case!(
        catalog_option_group,
        OptionGroup,
        "InteractiveChange",
        "BackStyle",
        Integer(1)
    );
    class_case!(
        catalog_option_button,
        OptionButton,
        "GotFocus",
        "Caption",
        Text("Option1")
    );
    class_case!(
        catalog_check_box,
        CheckBox,
        "LostFocus",
        "Anchor",
        Integer(0)
    );
    class_case!(catalog_combo_box, ComboBox, "DropDown", "Style", Integer(0));
    class_case!(
        catalog_list_box,
        ListBox,
        "OnMoveItem",
        "MultiSelect",
        Boolean(false)
    );
    class_case!(
        catalog_spinner,
        Spinner,
        "UpClick",
        "Increment",
        Number(1.0)
    );
    class_case!(
        catalog_grid,
        Grid,
        "BeforeRowColChange",
        "ColumnCount",
        Integer(-1)
    );
    class_case!(
        catalog_column,
        Column,
        "Resize",
        "CurrentControl",
        Text("Text1")
    );
    class_case!(
        catalog_header,
        Header,
        "DblClick",
        "Caption",
        Text("Header1")
    );
    class_case!(
        catalog_page_frame,
        PageFrame,
        "Resize",
        "TabStretch",
        Integer(1)
    );
    class_case!(catalog_page, Page, "Deactivate", "Enabled", Boolean(true));
    class_case!(catalog_container, Container, "Moved", "Width", Integer(100));
    class_case!(catalog_control, Control, "GotFocus", "Height", Integer(100));
    class_case!(catalog_shape, Shape, "MouseDown", "BorderStyle", Integer(1));
    class_case!(catalog_line, Line, "MouseEnter", "BorderStyle", Integer(1));
    class_case!(catalog_image, Image, "DblClick", "Picture", Text(""));
    class_case!(catalog_timer, Timer, "Timer", "Interval", Integer(0));

    #[test]
    fn catalog_covers_unique_classes_and_members() {
        assert_eq!(CONTROL_CATALOG.len(), 26);
        assert_eq!(BaseControlClass::ALL.len(), CONTROL_CATALOG.len());
        let mut names = BTreeSet::new();
        for (&class, entry) in BaseControlClass::ALL.iter().zip(CONTROL_CATALOG) {
            assert!(std::ptr::eq(class.metadata(), entry));
            assert!(names.insert(entry.name.to_ascii_lowercase()));
            assert!(entry.supports_event("Init"));
            let events: BTreeSet<_> = entry
                .events
                .iter()
                .map(|name| name.to_ascii_lowercase())
                .collect();
            assert_eq!(events.len(), entry.events.len(), "{}", entry.name);
        }
        assert!(BaseControlClass::from_name("Unknown").is_none());
    }

    #[test]
    fn catalog_distinguishes_visual_and_nonvisual_objects() {
        let nonvisual: Vec<_> = CONTROL_CATALOG
            .iter()
            .filter(|entry| !entry.is_visual)
            .map(|entry| entry.class)
            .collect();
        assert_eq!(
            nonvisual,
            [BaseControlClass::FormSet, BaseControlClass::Timer]
        );
        assert_eq!(
            BaseControlClass::Timer
                .metadata()
                .default_property("Visible"),
            None
        );
        assert_eq!(
            BaseControlClass::Header
                .metadata()
                .default_property("Height"),
            None
        );
        assert_eq!(
            BaseControlClass::Label
                .metadata()
                .default_property("TabStop"),
            None
        );
    }

    #[test]
    fn catalog_exposes_class_specific_events() {
        assert!(
            !BaseControlClass::Form
                .metadata()
                .supports_event("BeforeRowColChange")
        );
        assert!(
            BaseControlClass::Grid
                .metadata()
                .supports_event("AfterRowColChange")
        );
        assert!(BaseControlClass::Page.metadata().supports_event("Activate"));
        assert!(
            !BaseControlClass::CommandButton
                .metadata()
                .supports_event("DblClick")
        );
        assert!(!BaseControlClass::Timer.metadata().supports_event("Click"));
        assert!(!BaseControlClass::Label.metadata().supports_event("When"));
    }

    const ORIGINAL: (i32, i32) = (100, 80);
    const RECT: (i32, i32, i32, i32) = (20, 15, 30, 25);
    const RESIZED: (i32, i32) = (160, 120);

    macro_rules! anchor_case {
        ($name:ident, $flags:literal, $expected:expr) => {
            #[test]
            fn $name() {
                assert_eq!(apply_anchor(ORIGINAL, RECT, $flags, RESIZED), $expected);
            }
        };
    }

    anchor_case!(anchor_none, 0, RECT);
    anchor_case!(anchor_top_absolute, 1, RECT);
    anchor_case!(anchor_left_absolute, 2, RECT);
    anchor_case!(anchor_bottom_absolute, 4, (20, 55, 30, 25));
    anchor_case!(anchor_right_absolute, 8, (80, 15, 30, 25));
    anchor_case!(anchor_vertical_stretch, 5, (20, 15, 30, 65));
    anchor_case!(anchor_horizontal_stretch, 10, (20, 15, 90, 25));
    anchor_case!(anchor_bottom_right_absolute, 12, (80, 55, 30, 25));
    anchor_case!(anchor_all_absolute, 15, (20, 15, 90, 65));
    anchor_case!(anchor_top_relative, 16, (20, 23, 30, 25));
    anchor_case!(anchor_left_relative, 32, (32, 15, 30, 25));
    anchor_case!(anchor_bottom_relative, 64, (20, 35, 30, 25));
    anchor_case!(anchor_right_relative, 128, (50, 15, 30, 25));
    anchor_case!(anchor_mixed_axes, 135, (20, 15, 60, 65));
    anchor_case!(anchor_horizontal_relative, 160, (32, 15, 48, 25));
    anchor_case!(anchor_bottom_right_relative, 192, (50, 35, 30, 25));
    anchor_case!(anchor_all_relative, 240, (32, 23, 48, 37));

    #[test]
    fn anchor_all_256_masks_match_edge_cases() {
        // Each matrix is indexed by the leading and trailing edge modes
        // (free, absolute, relative). Conflicting bits use the absolute entry.
        let horizontal = [
            [(10, 30), (110, 30), (50, 30)],
            [(10, 30), (10, 130), (10, 70)],
            [(20, 30), (20, 120), (20, 60)],
        ];
        let vertical = [
            [(15, 25), (215, 25), (95, 25)],
            [(15, 25), (15, 225), (15, 105)],
            [(45, 25), (45, 195), (45, 75)],
        ];
        let edge_mode = |mask: u8, bit: u32| {
            let absolute = (mask >> bit) & 1;
            let relative = (mask >> (bit + 4)) & 1;
            [0, 1, 2, 1][usize::from(absolute + 2 * relative)]
        };
        for mask in 0..=u8::MAX {
            let (x, width) = horizontal[edge_mode(mask, 1)][edge_mode(mask, 3)];
            let (y, height) = vertical[edge_mode(mask, 0)][edge_mode(mask, 2)];
            assert_eq!(
                apply_anchor((100, 100), (10, 15, 30, 25), mask, (200, 300)),
                (x, y, width, height),
                "Anchor={mask}",
            );
            assert_eq!(
                apply_anchor(ORIGINAL, RECT, mask, ORIGINAL),
                RECT,
                "Anchor={mask}"
            );
        }
    }

    #[test]
    fn anchor_validates_opposing_and_conflicting_bits() {
        let valid = (0..=u8::MAX)
            .filter(|&mask| AnchorFlags(mask).is_valid())
            .count();
        assert_eq!(valid, 81);
        assert!(AnchorFlags(240).is_valid());
        assert!(AnchorFlags(135).is_valid());
        assert!(!AnchorFlags(17).is_valid());
        assert!(!AnchorFlags(255).is_valid());
    }

    #[test]
    fn anchor_clamps_crossing_edges_to_zero() {
        assert_eq!(apply_anchor(ORIGINAL, RECT, 15, (40, 30)), (20, 15, 0, 0));
        assert_eq!(apply_anchor(ORIGINAL, RECT, 240, (0, 0)), (0, 0, 0, 0));
    }

    #[test]
    fn anchor_honors_trailing_margin_outside_parent() {
        assert_eq!(
            apply_anchor(ORIGINAL, RECT, 12, (50, 20)),
            (-30, -45, 30, 25)
        );
    }

    #[test]
    fn anchor_preserves_relative_center_ratio() {
        assert_eq!(
            apply_anchor((100, 100), (35, 40, 30, 20), 240, (200, 50)),
            (70, 20, 60, 10),
        );
    }

    #[test]
    fn anchor_ties_round_away_from_zero() {
        assert_eq!(
            apply_anchor((10, 10), (-1, 1, 2, 2), 48, (5, 5)),
            (-1, 1, 2, 2)
        );
    }

    #[test]
    fn anchor_zero_original_axis_keeps_relative_margins() {
        assert_eq!(
            apply_anchor((0, 0), (2, 3, 10, 20), 240, (50, 40)),
            (2, 3, 60, 60)
        );
    }

    #[test]
    fn anchor_negative_dimensions_normalize_to_zero() {
        assert_eq!(
            apply_anchor((100, 100), (2, 3, -4, -5), 0, (-1, -1)),
            (2, 3, 0, 0)
        );
        assert_eq!(apply_anchor(ORIGINAL, RECT, 15, (-1, -1)), (20, 15, 0, 0));
    }

    #[test]
    fn anchor_extreme_coordinates_saturate() {
        assert_eq!(
            apply_anchor((1, 1), (i32::MAX, i32::MIN, 1, 1), 48, (i32::MAX, i32::MAX)),
            (i32::MAX, i32::MIN, 1, 1),
        );
        assert_eq!(
            apply_anchor((0, 0), (0, 0, i32::MAX, i32::MAX), 15, (i32::MAX, i32::MAX)),
            (0, 0, i32::MAX, i32::MAX),
        );
    }

    fn grid() -> GridModel {
        GridModel::new(12, vec![GridColumn::default(); 3]).unwrap()
    }

    #[test]
    fn grid_default_uses_alias_and_auto_columns() {
        let grid = GridModel::default();
        assert_eq!(grid.record_source_type, RecordSourceType::Alias);
        assert_eq!(grid.column_count(), -1);
        assert!(grid.columns().is_empty());
        assert!(grid.delete_mark && grid.record_mark);
        assert!(!grid.allow_add_new && !grid.read_only);
        assert_eq!(grid.highlight_style, HighlightStyle::None);
    }

    #[test]
    fn grid_record_source_type_codes_round_trip() {
        let codes = [
            RecordSourceType::Table,
            RecordSourceType::Alias,
            RecordSourceType::Prompt,
            RecordSourceType::Query,
            RecordSourceType::SqlStatement,
        ];
        for (index, expected) in codes.into_iter().enumerate() {
            assert_eq!(expected as usize, index);
            assert_eq!(RecordSourceType::from_code(index as u8), Some(expected));
        }
        assert_eq!(RecordSourceType::from_code(5), None);
    }

    #[test]
    fn grid_column_has_header_and_default_current_control() {
        let mut grid = grid();
        let column = &mut grid.columns_mut()[0];
        assert_eq!(column.header.caption, "Header1");
        assert_eq!(column.header.alignment, HeaderAlignment::Left);
        assert_eq!(column.current_control, "Text1");
        assert!(column.sparse);
        column.control_source = "orders.name".into();
        column.dynamic_fore_color = "RGB(10, 20, 30)".into();
        column.dynamic_back_color = "RGB(30, 20, 10)".into();
        column.header.alignment = HeaderAlignment::Center;
        assert_eq!(grid.columns()[0].control_source, "orders.name");
        assert_eq!(grid.columns()[0].header.alignment as u8, 2);
    }

    #[test]
    fn grid_row_selection_emits_before_and_after() {
        let mut grid = grid();
        let target = GridCell { row: 3, column: 1 };
        let change = grid.select_row(3).unwrap();
        assert_eq!(
            change.before,
            BeforeRowColChange {
                current: None,
                target
            }
        );
        assert_eq!(
            change.after,
            AfterRowColChange {
                previous: None,
                current: target
            }
        );
        assert_eq!(
            (change.before.column_index(), change.after.column_index()),
            (0, 1)
        );
        assert_eq!(grid.active_row(), 3);
        assert_eq!(grid.active_column(), 1);
        assert!(grid.select_row(3).is_none());
    }

    #[test]
    fn grid_column_selection_preserves_row() {
        let mut grid = grid();
        grid.select_row(3);
        let change = grid.select_column(2).unwrap();
        assert_eq!(change.before.current, Some(GridCell { row: 3, column: 1 }));
        assert_eq!(change.after.current, GridCell { row: 3, column: 2 });
        assert_eq!(
            (change.before.column_index(), change.after.column_index()),
            (1, 2)
        );
    }

    #[test]
    fn grid_single_transition_can_change_both_coordinates() {
        let mut grid = grid();
        let old = GridCell { row: 3, column: 1 };
        let new = GridCell { row: 5, column: 3 };
        grid.select_cell(old);
        let change = grid.select_cell(new).unwrap();
        assert_eq!(
            change.before,
            BeforeRowColChange {
                current: Some(old),
                target: new
            }
        );
        assert_eq!(
            change.after,
            AfterRowColChange {
                previous: Some(old),
                current: new
            }
        );
    }

    #[test]
    fn grid_before_handler_can_veto_navigation() {
        let mut grid = grid();
        grid.set_visible_rows(2);
        grid.select_row(1);
        let snapshot = grid.clone();
        let target = GridCell { row: 12, column: 3 };
        let mut called = false;
        let change = grid.try_select_cell(target, |event| {
            called = true;
            assert_eq!(event.target, target);
            assert_eq!(event.column_index(), 1);
            false
        });
        assert!(called);
        assert!(change.is_none());
        assert_eq!(grid, snapshot);
    }

    #[test]
    fn grid_invalid_cells_do_not_fire_events() {
        let mut grid = grid();
        for target in [
            GridCell { row: 0, column: 1 },
            GridCell { row: 13, column: 1 },
            GridCell { row: 1, column: 0 },
            GridCell { row: 1, column: 4 },
        ] {
            assert!(
                grid.try_select_cell(target, |_| panic!("invalid cell event"))
                    .is_none()
            );
        }
        assert!(grid.current_cell().is_none());
    }

    #[test]
    fn grid_next_and_previous_stop_at_record_boundaries() {
        let mut grid = grid();
        assert!(grid.move_prev_row().is_none());
        assert_eq!(grid.move_next_row().unwrap().after.current.row, 1);
        assert!(grid.move_prev_row().is_none());
        assert_eq!(grid.move_next_row().unwrap().after.current.row, 2);
        assert_eq!(grid.move_prev_row().unwrap().after.current.row, 1);
        grid.select_row(12);
        assert!(grid.move_next_row().is_none());
    }

    #[test]
    fn grid_window_scrolls_in_each_direction() {
        let mut grid = grid();
        grid.set_visible_rows(3);
        assert_eq!(grid.visible_window(), Some(1..=3));
        grid.select_row(8);
        assert_eq!(grid.visible_window(), Some(6..=8));
        assert_eq!(grid.active_row(), 3);
        grid.select_row(3);
        assert_eq!(grid.visible_window(), Some(3..=5));
        assert_eq!(grid.active_row(), 1);
        assert!(grid.set_top_row(11));
        assert_eq!(grid.current_cell().unwrap().row, 3);
        assert_eq!(grid.active_row(), 0);
        assert_eq!(grid.visible_window(), Some(11..=12));
    }

    #[test]
    fn grid_focus_controls_active_properties() {
        let mut grid = grid();
        grid.select_column(2);
        grid.set_focus(false);
        assert_eq!((grid.active_row(), grid.active_column()), (0, 0));
        assert!(grid.current_cell().is_some());
        assert!(grid.select_column(2).is_none());
        assert_eq!((grid.active_row(), grid.active_column()), (1, 2));
    }

    #[test]
    fn grid_viewport_uses_header_and_fixed_or_auto_row_heights() {
        let mut grid = grid();
        grid.header_height = 12;
        grid.resize_viewport(33, 10);
        assert_eq!(grid.visible_window(), Some(1..=2));
        grid.row_height = 7;
        grid.resize_viewport(33, 10);
        assert_eq!(grid.visible_window(), Some(1..=3));
        grid.resize_viewport(10, 10);
        assert_eq!(grid.visible_window(), None);
        grid.row_height = 0;
        grid.resize_viewport(33, 10);
        assert_eq!(grid.visible_window(), None);
    }

    #[test]
    fn grid_empty_records_or_columns_have_no_active_cell() {
        let mut grid = GridModel::default();
        assert!(grid.move_next_row().is_none());
        assert_eq!(grid.visible_window(), None);
        grid.set_row_count(12);
        assert_eq!(grid.row_count(), 12);
        assert!(grid.move_next_row().is_none());
        assert!(grid.set_columns(vec![GridColumn::default()]));
        assert_eq!(grid.column_count(), -1);
        assert!(grid.move_next_row().is_some());
    }

    #[test]
    fn grid_count_changes_clear_out_of_range_selection() {
        let mut grid = grid();
        grid.select_cell(GridCell { row: 11, column: 2 });
        grid.set_row_count(10);
        assert!(grid.current_cell().is_none());
        grid.select_column(3);
        assert!(grid.set_columns(vec![GridColumn::default()]));
        assert!(grid.current_cell().is_none());
        assert_eq!(grid.column_count(), 1);
    }

    #[test]
    fn grid_enforces_column_limit() {
        let mut grid = grid();
        let oversized = vec![GridColumn::default(); 256];
        assert!(!grid.set_columns(oversized.clone()));
        assert_eq!(grid.column_count(), 3);
        assert!(GridModel::new(1, oversized).is_none());
        assert!(grid.set_columns(vec![GridColumn::default(); 255]));
        assert_eq!(grid.column_count(), 255);
    }

    #[test]
    fn grid_record_and_viewport_arithmetic_does_not_overflow() {
        let mut grid = grid();
        grid.set_row_count(usize::MAX);
        grid.select_row(usize::MAX);
        assert!(grid.move_next_row().is_none());
        assert!(grid.set_top_row(usize::MAX));
        assert_eq!(grid.visible_window(), Some(usize::MAX..=usize::MAX));
        assert_eq!(grid.active_row(), 1);
    }

    #[test]
    fn page_frame_defaults_to_the_first_page() {
        let frame = PageFrameModel::default();
        assert_eq!((frame.page_count(), frame.active_page()), (2, 1));
        assert!(frame.tabs);
        assert_eq!(frame.tab_orientation, TabOrientation::Top);
        assert_eq!(frame.tab_stretch, TabStretch::Clip);
        assert_eq!(frame.pages()[1].caption, "Page2");
    }

    #[test]
    fn page_frame_returns_deactivate_activate_in_order() {
        let mut frame = PageFrameModel::default();
        assert_eq!(frame.activate_page(2), Some((1, 2)));
        assert_eq!(frame.active_page(), 2);
        assert_eq!(frame.activate_page(1), Some((2, 1)));
    }

    #[test]
    fn page_frame_keeps_active_page_on_invalid_switches() {
        let mut frame = PageFrameModel::default();
        frame.page_mut(2).unwrap().enabled = false;
        assert_eq!(frame.activate_page(2), None);
        assert_eq!(frame.activate_page(0), None);
        assert_eq!(frame.activate_page(3), None);
        assert_eq!(frame.activate_page(1), None);
        assert_eq!(frame.active_page(), 1);
    }

    #[test]
    fn page_frame_starts_on_the_first_enabled_page() {
        let disabled = PageModel {
            enabled: false,
            ..PageModel::default()
        };
        let frame = PageFrameModel::new(vec![disabled, PageModel::default()]).unwrap();
        assert_eq!(frame.active_page(), 2);
    }

    #[test]
    fn page_frame_can_activate_from_no_active_page() {
        let disabled = PageModel {
            enabled: false,
            ..PageModel::default()
        };
        let mut frame = PageFrameModel::new(vec![disabled]).unwrap();
        assert_eq!(frame.active_page(), 0);
        frame.page_mut(1).unwrap().enabled = true;
        assert_eq!(frame.activate_page(1), Some((0, 1)));
    }

    #[test]
    fn page_frame_count_changes_preserve_remaining_controls() {
        let mut frame = PageFrameModel::default();
        let page = frame.page_mut(1).unwrap();
        page.child_controls.push("Search".into());
        page.tool_tip_text = "Search inventory".into();
        assert!(frame.set_page_count(3));
        assert_eq!(frame.pages()[2].caption, "Page3");
        frame.activate_page(3);
        assert!(frame.set_page_count(1));
        assert_eq!(frame.active_page(), 1);
        assert_eq!(frame.pages()[0].child_controls, ["Search"]);
        assert_eq!(frame.pages()[0].tool_tip_text, "Search inventory");
    }

    #[test]
    fn page_frame_supports_zero_pages_and_enforces_maximum() {
        let mut frame = PageFrameModel::default();
        assert!(frame.set_page_count(0));
        assert_eq!(frame.active_page(), 0);
        assert!(frame.activate_page(1).is_none());
        assert!(frame.set_page_count(99));
        assert!(!frame.set_page_count(100));
        assert_eq!(frame.page_count(), 99);
        assert_eq!(frame.active_page(), 1);
        assert!(PageFrameModel::new(vec![PageModel::default(); 100]).is_none());
    }

    #[test]
    fn page_frame_tab_modes_have_vfp_codes() {
        assert_eq!(TabOrientation::Top as u8, 0);
        assert_eq!(TabOrientation::Bottom as u8, 1);
        assert_eq!(TabOrientation::Left as u8, 2);
        assert_eq!(TabOrientation::Right as u8, 3);
        assert_eq!(TabStretch::Stack as u8, 0);
        assert_eq!(TabStretch::Clip as u8, 1);
    }

    #[test]
    fn option_group_uses_one_based_button_values() {
        let mut group = OptionGroupModel::default();
        assert_eq!(group.button_count(), 2);
        assert_eq!(group.value(), 0);
        assert!(group.select(2));
        assert_eq!(group.value(), 2);
        assert!(!group.select(0));
        assert!(!group.select(3));
        assert_eq!(group.value(), 2);
    }

    #[test]
    fn option_group_rejects_disabled_buttons_and_groups() {
        let mut group = OptionGroupModel::default();
        group.buttons_mut()[0].enabled = false;
        assert!(!group.select(1));
        assert!(group.select(2));
        group.enabled = false;
        assert!(!group.select(2));
        assert_eq!(group.value(), 2);
    }

    #[test]
    fn option_group_removing_selected_button_clears_its_value() {
        let mut group = OptionGroupModel::default();
        group.buttons_mut()[0].caption = "First".into();
        group.set_button_count(3);
        assert_eq!(group.buttons()[2].name, "Option3");
        assert_eq!(group.buttons()[0].caption, "First");
        assert!(group.select(3));
        group.set_button_count(1);
        assert_eq!(group.value(), 0);
    }

    #[test]
    fn command_group_remembers_the_last_button_pressed() {
        let mut group = CommandGroupModel::default();
        assert_eq!(group.buttons()[0].name, "Command1");
        assert!(group.press(1));
        assert!(group.press(1));
        assert_eq!(group.value(), 1);
        assert!(group.press(2));
        assert_eq!(group.value(), 2);
    }

    #[test]
    fn command_group_handles_empty_and_growing_button_collections() {
        let mut group = CommandGroupModel::new(Vec::new());
        assert!(!group.press(1));
        group.set_button_count(3);
        assert_eq!(group.buttons()[2].caption, "Command3");
        assert!(group.press(3));
        group.set_button_count(0);
        assert_eq!(group.value(), 0);
    }

    #[test]
    fn spinner_defaults_step_by_one() {
        let mut spinner = SpinnerModel::default();
        assert_eq!(spinner.step_up(), 1.0);
        assert_eq!(spinner.step_down(), 0.0);
        assert_eq!(spinner.clamp(42.0), Some(42.0));
    }

    #[test]
    fn spinner_supports_fractional_increments() {
        let mut spinner = SpinnerModel {
            increment: 0.25,
            ..SpinnerModel::default()
        };
        assert_eq!(spinner.step_up(), 0.25);
        assert_eq!(spinner.step_down(), 0.0);
        assert_eq!(spinner.step_down(), -0.25);
    }

    #[test]
    fn spinner_arrows_stop_at_both_limits() {
        let mut spinner = SpinnerModel {
            spinner_low_value: -2.0,
            spinner_high_value: 2.0,
            increment: 3.0,
            ..SpinnerModel::default()
        };
        assert_eq!(spinner.step_up(), 2.0);
        assert_eq!(spinner.step_up(), 2.0);
        assert_eq!(spinner.step_down(), -1.0);
        assert_eq!(spinner.step_down(), -2.0);
        assert_eq!(spinner.step_down(), -2.0);
    }

    #[test]
    fn spinner_keyboard_and_arrow_ranges_are_independent() {
        let mut spinner = SpinnerModel {
            spinner_low_value: 0.0,
            spinner_high_value: 5.0,
            keyboard_low_value: -10.0,
            keyboard_high_value: 10.0,
            ..SpinnerModel::default()
        };
        assert!(spinner.set_keyboard_value(7.0));
        assert_eq!(spinner.value, 7.0);
        assert_eq!(spinner.step_up(), 5.0);
        assert!(!spinner.set_keyboard_value(11.0));
        assert_eq!(spinner.value, 5.0);
    }

    #[test]
    fn spinner_keyboard_clamps_to_inclusive_bounds() {
        let spinner = SpinnerModel {
            keyboard_low_value: -3.0,
            keyboard_high_value: 8.0,
            ..SpinnerModel::default()
        };
        assert_eq!(spinner.clamp(-5.0), Some(-3.0));
        assert_eq!(spinner.clamp(12.0), Some(8.0));
        assert_eq!(spinner.clamp(1.25), Some(1.25));
    }

    #[test]
    fn spinner_rejects_inverted_or_nan_bounds() {
        let mut spinner = SpinnerModel {
            keyboard_low_value: f64::NAN,
            spinner_low_value: 2.0,
            spinner_high_value: 1.0,
            ..SpinnerModel::default()
        };
        assert_eq!(spinner.clamp(3.0), None);
        assert_eq!(spinner.step_up(), 0.0);
        assert!(!spinner.set_keyboard_value(1.0));
    }

    #[test]
    fn spinner_rejects_nonfinite_keyboard_entry_and_increment() {
        let mut spinner = SpinnerModel {
            increment: f64::INFINITY,
            ..SpinnerModel::default()
        };
        assert_eq!(spinner.step_down(), 0.0);
        assert!(!spinner.set_keyboard_value(f64::NAN));
        assert!(!spinner.set_keyboard_value(f64::INFINITY));
        assert_eq!(spinner.clamp(f64::NAN), None);
    }

    fn combo(style: ComboBoxStyle) -> ComboBoxModel {
        ComboBoxModel::new(
            style,
            vec![
                ComboItem::from("Rose"),
                ComboItem {
                    display_text: "Tulip".into(),
                    value: ListValue::Number(42.0),
                },
            ],
        )
    }

    #[test]
    fn combo_box_defaults_to_editable_and_unselected() {
        let combo = ComboBoxModel::default();
        assert_eq!(combo.style, ComboBoxStyle::DropDownCombo);
        assert_eq!(combo.row_source_type, RowSourceType::None);
        assert_eq!(combo.list_index(), 0);
        assert_eq!(combo.display_value(), "");
        assert_eq!(combo.value(), &ListValue::default());
    }

    #[test]
    fn combo_box_display_and_bound_value_are_distinct() {
        let mut combo = combo(ComboBoxStyle::DropDownList);
        assert!(combo.select(2));
        assert_eq!(combo.list_index(), 2);
        assert_eq!(combo.display_value(), "Tulip");
        assert_eq!(combo.value(), &ListValue::Number(42.0));
    }

    #[test]
    fn combo_box_list_style_rejects_typing() {
        let mut combo = combo(ComboBoxStyle::DropDownList);
        assert_eq!(combo.style as u8, 2);
        assert!(combo.select(1));
        assert!(!combo.input_text("Tulip"));
        assert_eq!(combo.list_index(), 1);
        assert_eq!(combo.display_value(), "Rose");
    }

    #[test]
    fn combo_box_editable_style_matches_typed_item() {
        let mut combo = combo(ComboBoxStyle::DropDownCombo);
        assert_eq!(combo.style as u8, 0);
        assert!(combo.input_text("Tulip"));
        assert_eq!(combo.list_index(), 2);
        assert_eq!(combo.value(), &ListValue::Number(42.0));
    }

    #[test]
    fn combo_box_unmatched_text_has_empty_value() {
        let mut combo = combo(ComboBoxStyle::DropDownCombo);
        combo.select(1);
        assert!(combo.input_text("Daisy"));
        assert_eq!(combo.list_index(), 0);
        assert_eq!(combo.display_value(), "Daisy");
        assert_eq!(combo.value(), &ListValue::default());
    }

    #[test]
    fn combo_box_rejects_out_of_range_without_mutating_selection() {
        let mut combo = combo(ComboBoxStyle::DropDownCombo);
        combo.select(1);
        assert!(!combo.select(3));
        assert_eq!(combo.value(), &ListValue::Text("Rose".into()));
        assert!(combo.select(0));
        assert_eq!(combo.list_index(), 0);
        assert_eq!(combo.display_value(), "");
    }

    #[test]
    fn combo_box_replacing_bound_items_clears_selection() {
        let mut combo = combo(ComboBoxStyle::DropDownList);
        combo.row_source_type = RowSourceType::Fields;
        combo.row_source = "plants.name,id".into();
        combo.select(2);
        combo.set_items(vec![ComboItem::from("Iris")]);
        assert_eq!(combo.items().len(), 1);
        assert_eq!(combo.list_index(), 0);
        assert_eq!(combo.row_source, "plants.name,id");
        assert!(combo.select(1));
        assert_eq!(combo.display_value(), "Iris");
    }

    fn list() -> ListBoxModel {
        ListBoxModel::new(["Rose", "Tulip", "Iris"].map(String::from).into())
    }

    #[test]
    fn list_box_top_index_starts_at_one_when_populated() {
        let empty = ListBoxModel::default();
        let list = list();
        assert_eq!(empty.top_index(), 0);
        assert_eq!(list.top_index(), 1);
        assert_eq!(list.list_index(), 0);
        assert!(!list.multi_select());
    }

    #[test]
    fn list_box_single_selection_replaces_previous_item() {
        let mut list = list();
        assert!(list.select(1));
        assert!(list.select(3));
        assert_eq!(list.list_index(), 3);
        assert!(list.selected(3));
        assert!(!list.selected(1));
    }

    #[test]
    fn list_box_multi_select_preserves_other_highlights() {
        let mut list = list();
        list.set_multi_select(true);
        assert!(list.select(3));
        assert!(list.select(1));
        assert_eq!(list.list_index(), 1);
        assert_eq!(list.selected_indices().collect::<Vec<_>>(), [1, 3]);
    }

    #[test]
    fn list_box_highlight_is_separate_from_multi_select_border() {
        let mut list = list();
        list.set_multi_select(true);
        list.select(2);
        assert!(list.set_selected(1, true));
        assert!(list.set_selected(2, false));
        assert_eq!(list.list_index(), 2);
        assert_eq!(list.selected_indices().collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn list_box_switching_to_single_select_retains_focused_highlight() {
        let mut list = list();
        list.set_multi_select(true);
        list.select(1);
        list.select(3);
        list.set_multi_select(false);
        assert_eq!(list.list_index(), 3);
        assert_eq!(list.selected_indices().collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn list_box_rejects_invalid_selection_and_scroll() {
        let mut list = list();
        assert!(list.set_top_index(2));
        assert!(!list.set_top_index(0));
        assert!(!list.set_top_index(4));
        assert!(!list.select(4));
        assert!(!list.set_selected(0, true));
        assert_eq!(list.top_index(), 2);
        assert_eq!(list.list_index(), 0);
    }

    #[test]
    fn list_box_can_deselect_the_current_item() {
        let mut list = list();
        list.select(3);
        assert!(list.set_selected(3, false));
        assert_eq!(list.list_index(), 0);
        assert!(!list.selected(3));
        list.select(2);
        assert!(list.select(0));
        assert_eq!(list.selected_indices().count(), 0);
    }

    #[test]
    fn list_box_replacing_items_resets_selected_and_scroll_indices() {
        let mut list = list();
        list.set_top_index(3);
        list.select(3);
        list.set_items(vec!["New".into()]);
        assert_eq!(list.items(), ["New"]);
        assert_eq!(list.top_index(), 1);
        assert_eq!(list.list_index(), 0);
        assert_eq!(list.selected_indices().count(), 0);
        list.set_items(Vec::new());
        assert_eq!(list.top_index(), 0);
    }

    #[test]
    fn timer_default_interval_suppresses_ticks() {
        let timer = TimerModel::default();
        assert!(timer.enabled);
        assert_eq!(timer.interval, 0);
        assert!(!timer.should_fire(u64::MAX));
    }

    #[test]
    fn timer_disabled_suppresses_ticks() {
        let timer = TimerModel {
            interval: 100,
            enabled: false,
        };
        assert!(!timer.should_fire(200));
    }

    #[test]
    fn timer_fires_at_and_past_interval() {
        let timer = TimerModel {
            interval: 100,
            enabled: true,
        };
        assert!(!timer.should_fire(0));
        assert!(!timer.should_fire(99));
        assert!(timer.should_fire(100));
        assert!(timer.should_fire(101));
    }

    #[test]
    fn timer_accepts_large_elapsed_values() {
        let timer = TimerModel {
            interval: u32::MAX,
            enabled: true,
        };
        assert!(!timer.should_fire(u64::from(u32::MAX) - 1));
        assert!(timer.should_fire(u64::from(u32::MAX)));
        assert!(timer.should_fire(u64::MAX));
    }
}
