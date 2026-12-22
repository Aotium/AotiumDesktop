//! The Minecraft fork's policy tables, translated from the original's
//! module-level constants.  Pure data: the allowlists that make the policy
//! default-deny, the foreign-resource offsets the judges gate on, and the
//! extension allowlists / reply tables.  [`crate::judge`] consumes these.
//!
//! Reference implementation: <https://github.com/a-d-j-i/x11_filter> (MIT).

use std::collections::HashSet;

/// Extensions the *game* path needs, passed through untouched.  This is the
/// deliberate hole the fork opens: rendering, buffer sharing and presentation
/// are what a GL client lives on, and none of them can capture a foreign
/// window by itself.
pub const PASSTHROUGH_EXTENSIONS: &[&str] = &["GLX"];

/// Extensions advertised as present while their requests are still judged.
///
/// `MIT-SHM` has to answer `QueryExtension` truthfully: Mesa's lavapipe (the
/// CPU Vulkan device) decides during instance creation whether an X11 WSI
/// exists from this answer alone. Told "absent", it never initialises its xcb
/// connection, yet the loader still forwards
/// `vkGetPhysicalDeviceXlibPresentationSupportKHR` to it, and the function
/// dereferences the null connection -- SIGSEGV in `libvulkan_lvp.so` with
/// `si_addr=0x1`. Advertising it and judging every request keeps the read path
/// shut while a client can still size its WSI against a real server.
pub const ADVERTISED_ONLY_EXTENSIONS: &[&str] = &["MIT-SHM"];

/// Extensions explicitly named as dangerous and refused.  Default-deny does
/// the refusing; this list names the out-of-band capture/extraction channels
/// so their denial is a positive, auditable statement.
pub const KNOWN_DENIED_EXTENSIONS: &[&str] = &[
    "XTEST",
    "RECORD",
    "SECURITY",
    "MIT-SHM",
    "Composite",
    "DAMAGE",
    "XFree86-VidModeExtension",
    "XFree86-DGA",
    "DPMS",
];

/// Extension name -> the judge method that inspects its requests.  "Allowed"
/// and "inspected" are the same fact: there is no way to admit an extension
/// without an inspector.
pub const EXTENSION_INSPECTORS: &[(&str, &str)] = &[
    ("DRI3", "judge_dri3"),
    ("Present", "judge_present"),
    ("XVideo", "judge_xvideo"),
    ("RENDER", "judge_render"),
    ("XFIXES", "judge_xfixes"),
    ("XInputExtension", "judge_xinput"),
    ("SHAPE", "judge_shape"),
    ("XKEYBOARD", "judge_xkb"),
    ("RANDR", "judge_randr"),
    ("SYNC", "judge_sync"),
    ("DOUBLE-BUFFER", "judge_dbe"),
    ("XC-MISC", "judge_xcmisc"),
    ("XINERAMA", "judge_xinerama"),
    ("Generic Event Extension", "judge_generic_event"),
    ("BIG-REQUESTS", "judge_big_requests"),
];

/// Whether an extension name is on the allowlist (inspected or pass-through).
pub fn extension_allowed(name: &str) -> bool {
    PASSTHROUGH_EXTENSIONS.contains(&name)
        || ADVERTISED_ONLY_EXTENSIONS.contains(&name)
        || EXTENSION_INSPECTORS.iter().any(|(n, _)| *n == name)
}

/// Core requests safe to pass as-is.  Written as opcodes; resolve the names
/// against [`crate::protocol::core_opcode`] in the judge for logging only.
pub fn safe_core(opcode: u8) -> bool {
    matches!(
        opcode,
        // colormaps and colors (read-only on true-colour visuals)
        80      // CopyColormapAndFree
        | 84    // AllocColor
        | 85    // AllocNamedColor
        | 86    // AllocColorCells
        | 87    // AllocColorPlanes
        | 91    // QueryColors
        | 92    // LookupColor
        // fonts (SetFontPath is absent: server-global)
        | 45    // OpenFont
        | 47    // QueryFont
        | 48    // QueryTextExtents
        | 49    // ListFonts
        | 50    // ListFontsWithInfo
        | 52    // GetFontPath
        // atoms, extensions, harmless config reads
        | 16    // InternAtom
        | 17    // GetAtomName
        | 99    // ListExtensions
        | 101   // GetKeyboardMapping
        | 119   // GetModifierMapping
        | 106   // GetPointerControl
        | 117   // GetPointerMapping
        | 108   // GetScreenSaver
        // releasing a grab (name only a timestamp)
        | 27    // UngrabPointer
        | 32    // UngrabKeyboard
        // misc harmless
        | 104   // Bell
        | 127   // NoOperation
        | 35    // AllowEvents
        | 112 // SetCloseDownMode
    )
}

/// Requests that name a resource by an id the client states.  X checks no
/// ownership on these: a client may free a resource it never created or
/// scribble on another application's window.  Each named id gets the foreign
/// gate.  Value is the body offsets that must not be foreign.
///
/// Keyed by opcode; offsets are past the 4-byte request header.
pub fn foreign_resource_fields(opcode: u8) -> &'static [usize] {
    match opcode {
        46 => &[0],    // CloseFont
        60 => &[0],    // FreeGC
        54 => &[0],    // FreePixmap
        79 => &[0],    // FreeColormap
        95 => &[0],    // FreeCursor
        88 => &[0],    // FreeColors
        56 => &[0],    // ChangeGC
        57 => &[0, 4], // CopyGC
        58 => &[0],    // SetDashes
        59 => &[0],    // SetClipRectangles
        96 => &[0],    // RecolorCursor
        61 => &[0],    // ClearArea
        64 => &[0],    // PolyPoint
        65 => &[0],    // PolyLine
        66 => &[0],    // PolySegment
        67 => &[0],    // PolyRectangle
        68 => &[0],    // PolyArc
        69 => &[0],    // FillPoly
        70 => &[0],    // PolyFillRectangle
        71 => &[0],    // PolyFillArc
        72 => &[0],    // PutImage
        74 => &[0],    // PolyText8
        75 => &[0],    // PolyText16
        76 => &[0],    // ImageText8
        77 => &[0],    // ImageText16
        81 => &[0],    // InstallColormap
        82 => &[0],    // UninstallColormap
        89 => &[0],    // StoreColors
        90 => &[0],    // StoreNamedColor
        _ => &[],
    }
}

/// Requests that name a drawable/window only to pick a screen and a depth.
/// No data flows from it; a root (the ordinary target) is allowed through
/// `is_foreign_window`.
pub fn screen_reference_fields(opcode: u8) -> &'static [usize] {
    match opcode {
        55 => &[4], // CreateGC
        53 => &[4], // CreatePixmap
        78 => &[4], // CreateColormap
        _ => &[],
    }
}

/// The same, for requests that answer something and so cannot be dropped.
pub fn screen_reference_reply_fields(opcode: u8) -> &'static [usize] {
    match opcode {
        97 => &[0], // QueryBestSize
        83 => &[0], // ListInstalledColormaps
        _ => &[],
    }
}

/// Cursor sources: pixmaps and fonts, so no root exception.
pub fn cursor_source_fields(opcode: u8) -> &'static [usize] {
    match opcode {
        93 => &[4, 8], // CreateCursor
        94 => &[4, 8], // CreateGlyphCursor
        _ => &[],
    }
}

/// Core requests that expect a reply, so a denial has to answer something.
/// (The relay holds a copy; this is the policy's own view for the forward
/// path's reply-vs-NoOperation decision.)
pub fn reply_required(opcode: u8) -> bool {
    // Import the relay's table rather than duplicating it.
    crate::relay::REPLY_REQUESTS.contains(&opcode)
}

/// Requests that modify a window rather than read it.  On a foreign window each
/// is a one-line denial of service, or a reparent that adopts another
/// application's window and its input.
pub fn window_write(opcode: u8) -> bool {
    matches!(
        opcode,
        4..=13 // CirculateWindow
    )
}

// -- value-mask bits -------------------------------------------------------

/// ChangeWindowAttributes value-mask bits that are per-*client* state.  Only
/// the event mask is; everything else is an attribute of the window itself.
pub const CW_PER_CLIENT: u32 = 0x800;
pub const CW_EVENT_MASK: u32 = 0x800;
pub const CW_SIBLING: u32 = 0x20;
pub const CW_OVERRIDE_REDIRECT: u32 = 0x200;
pub const CONFIGURE_WIDTH: u32 = 0x4;
pub const CONFIGURE_HEIGHT: u32 = 0x8;

/// A window counts as "fullscreen" once it covers this fraction of its screen
/// in both dimensions.
pub const FULLSCREEN_FRACTION: f64 = 0.9;

// -- event masks ----------------------------------------------------------

/// Event-mask bits that turn a window into an input tap.
pub const INPUT_EVENT_BITS: u32 = 0x1
    | 0x2
    | 0x4
    | 0x8
    | 0x10
    | 0x20
    | 0x40
    | 0x80
    | 0x100
    | 0x200
    | 0x400
    | 0x800
    | 0x1000
    | 0x2000
    | 0x4000;

/// SubstructureNotify (enumeration) and SubstructureRedirect (window manager)
/// on the root.
pub const SUBSTRUCTURE_EVENT_BITS: u32 = 0x80000 | 0x100000;

pub const FOREIGN_EVENT_BITS: u32 = INPUT_EVENT_BITS | SUBSTRUCTURE_EVENT_BITS | 0x200000;

/// What a client may select on a window it does NOT own: only PropertyChange.
pub const FOREIGN_EVENT_MASK_ALLOW: u32 = 0x400000;

/// Event codes (not mask bits) that carry forged input via SendEvent.
pub fn synthetic_input_code(code: u8) -> bool {
    matches!(code, 2..=6)
}

/// Core events that carry a keystroke.
pub fn key_event_code(code: u8) -> bool {
    matches!(code, 2 | 3)
}

/// Core events that carry the pointer's position (all five share one layout).
pub fn pointer_event_code(code: u8) -> bool {
    matches!(code, 4..=8)
}

// -- selections / EWMH ----------------------------------------------------

pub const GATED_SELECTIONS: &[&str] = &["CLIPBOARD", "PRIMARY", "SECONDARY"];

/// What GetSelectionOwner answers about a gated selection somebody else holds.
pub const SELECTION_OWNER_STANDIN: u32 = 0xFFFF_FFFF;

/// Properties on other clients' windows that may still be read: theming,
/// settings, window-manager negotiation.  `_NET_ACTIVE_WINDOW` and
/// `_NET_CLIENT_LIST` are deliberately absent.
pub fn foreign_property_allowed(name: &str) -> bool {
    matches!(
        name,
        "RESOURCE_MANAGER"
            | "_XSETTINGS_SETTINGS"
            | "_NET_SUPPORTED"
            | "_NET_SUPPORTING_WM_CHECK"
            | "_WIN_SUPPORTING_WM_CHECK"
            | "_NET_CURRENT_DESKTOP"
            | "_NET_WORKAREA"
            | "_NET_DESKTOP_GEOMETRY"
            | "_NET_DESKTOP_VIEWPORT"
            | "_NET_NUMBER_OF_DESKTOPS"
            | "_GTK_WORKAREAS_D4"
            | "_GTK_FRAME_EXTENTS"
            | "_NET_FRAME_EXTENTS"
            | "GDK_VISUALS"
    )
}

/// ClientMessages a client may send to the root window.
pub fn ewmh_message(name: &str) -> bool {
    matches!(
        name,
        "_NET_WM_STATE"
            | "_NET_ACTIVE_WINDOW"
            | "_NET_CLOSE_WINDOW"
            | "_NET_WM_MOVERESIZE"
            | "_NET_MOVERESIZE_WINDOW"
            | "_NET_RESTACK_WINDOW"
            | "_NET_CURRENT_DESKTOP"
            | "_NET_WM_DESKTOP"
            | "_NET_REQUEST_FRAME_EXTENTS"
            | "_NET_WM_FULLSCREEN_MONITORS"
            | "WM_PROTOCOLS"
            | "_NET_SHOWING_DESKTOP"
            | "MANAGER"
            | "_XSETTINGS_S0"
            | "WM_CHANGE_STATE"
            | "_NET_WM_ICON_GEOMETRY"
    )
}

/// EWMH messages that act on a window named *inside* the message rather than
/// in a request field the policy inspects.
pub fn ewmh_window_target(name: &str) -> bool {
    matches!(
        name,
        "_NET_CLOSE_WINDOW"
            | "_NET_ACTIVE_WINDOW"
            | "_NET_MOVERESIZE_WINDOW"
            | "_NET_RESTACK_WINDOW"
            | "WM_CHANGE_STATE"
            | "_NET_WM_STATE"
            | "_NET_WM_MOVERESIZE"
            | "_NET_WM_DESKTOP"
            | "_NET_WM_FULLSCREEN_MONITORS"
    )
}

pub const NET_WM_STATE: &str = "_NET_WM_STATE";
pub const NET_WM_STATE_FULLSCREEN: &str = "_NET_WM_STATE_FULLSCREEN";

/// Properties an application sets on its own windows that say who it is.
pub const IDENTITY_PROPERTIES: &[(&str, &str)] = &[
    ("WM_CLASS", "class"),
    ("_NET_WM_NAME", "name"),
    ("WM_NAME", "name"),
    ("_NET_WM_PID", "pid"),
    ("WM_CLIENT_MACHINE", "host"),
];

/// Whether a property name maps to an identity field.
pub fn identity_field(atom_name: &str) -> Option<&'static str> {
    IDENTITY_PROPERTIES
        .iter()
        .find(|(prop, _)| *prop == atom_name)
        .map(|(_, field)| *field)
}

// -- protocol constants ----------------------------------------------------

/// A valid atom nobody owns as a selection, used to make the server refuse a
/// gated ConvertSelection on our behalf (MIN_SPACE).
pub const UNOWNED_ATOM: u32 = 43;
pub const NOOP: u8 = 127;
pub const GET_INPUT_FOCUS: u8 = 43;
pub const BAD_ACCESS: u8 = 10;
pub const BAD_REQUEST: u8 = 1;

// -- extension allowlists ---------------------------------------------------

/// An allowlist of minors, or the whole extension's policy.
pub type MinorSet = HashSet<u8>;

fn set(items: &[u8]) -> MinorSet {
    items.iter().copied().collect()
}

pub fn xkb_allowed() -> MinorSet {
    set(&[0, 1, 3, 4, 6, 8, 10, 12, 13, 15, 17, 19, 21, 22, 24])
}
pub fn xkb_replies() -> MinorSet {
    set(&[23, 101])
}
pub fn xkb_event_allowed(subtype: u8) -> bool {
    matches!(subtype, 0 | 1)
}
pub const XKB_DEVICE_INDICATORS: u16 = 0x1C;

pub fn randr_allowed() -> MinorSet {
    set(&[
        0, 4, 5, 6, 8, 9, 10, 11, 15, 20, 22, 23, 25, 27, 28, 31, 32, 33, 36, 37, 41, 42,
    ])
}
pub fn randr_replies() -> MinorSet {
    set(&[2, 16, 21, 29, 45])
}

pub fn render_allowed() -> MinorSet {
    set(&[
        0, 1, 2, 4, 5, 6, 7, 8, 10, 11, 12, 13, 17, 18, 19, 20, 22, 23, 24, 25, 26, 27, 28, 29, 30,
        31, 32, 33, 34, 35, 36,
    ])
}
pub fn render_replies() -> MinorSet {
    set(&[3])
}
/// RENDER minors that name a Picture or GlyphSet the client may not own.
pub fn render_foreign(minor: u8) -> &'static [usize] {
    match minor {
        5 => &[0],
        6 => &[0],
        7 => &[0],
        8 => &[4, 8, 12],
        10 => &[4, 8],
        11 => &[4, 8],
        12 => &[4, 8],
        13 => &[4, 8],
        18 => &[4],
        19 => &[0],
        20 => &[0],
        22 => &[0],
        23 => &[4, 8, 16],
        24 => &[4, 8, 16],
        25 => &[4, 8, 16],
        26 => &[4],
        27 => &[4],
        28 => &[0],
        30 => &[0],
        32 => &[0],
        _ => &[],
    }
}

pub fn xfixes_allowed() -> MinorSet {
    set(&[
        0, 1, 2, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 26, 27,
        28, 30, 31, 32,
    ])
}
pub fn xfixes_replies() -> MinorSet {
    set(&[19, 24])
}
pub fn xfixes_foreign(minor: u8) -> &'static [usize] {
    match minor {
        1 => &[4],
        6 => &[4],
        7 => &[4],
        8 => &[4],
        9 => &[4],
        10 => &[0],
        11 => &[0],
        12 => &[0, 4],
        13 => &[0, 4, 8],
        14 => &[0, 4, 8],
        15 => &[0, 4, 8],
        16 => &[0, 12],
        17 => &[0],
        18 => &[0, 4],
        19 => &[0],
        20 => &[0, 4],
        22 => &[0, 4],
        23 => &[0],
        24 => &[0],
        26 => &[0, 4],
        27 => &[0],
        28 => &[0, 4],
        30 => &[0],
        31 => &[4],
        32 => &[0],
        _ => &[],
    }
}

pub fn xi_allowed() -> MinorSet {
    set(&[
        1, 2, 3, 4, 6, 7, 8, 9, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 24, 26, 28, 32, 34, 36, 39,
        40, 41, 42, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 59, 60, 61,
    ])
}
pub fn xi_replies() -> MinorSet {
    set(&[5, 10, 11, 12, 27, 29, 30, 33, 35])
}
pub fn xi_foreign_window_read(minor: u8) -> bool {
    matches!(minor, 7 | 9 | 45)
}

pub fn shape_allowed() -> MinorSet {
    set(&[0, 1, 2, 3, 4, 5, 6, 7, 8])
}
pub fn shape_replies() -> MinorSet {
    set(&[0, 5, 7, 8])
}
pub fn shape_window_write(minor: u8) -> bool {
    matches!(minor, 1..=4)
}
pub fn shape_source_drawable(minor: u8) -> bool {
    matches!(minor, 2 | 3)
}
pub fn shape_window_read(minor: u8) -> bool {
    matches!(minor, 5 | 7 | 8)
}

pub fn sync_allowed() -> MinorSet {
    set(&[
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19,
    ])
}
pub fn sync_replies() -> MinorSet {
    set(&[0, 1, 5, 10, 13, 18])
}
pub fn sync_foreign(minor: u8) -> &'static [usize] {
    match minor {
        3 => &[0],
        4 => &[0],
        6 => &[0],
        9 => &[0],
        11 => &[0],
        12 => &[0],
        15 => &[0],
        16 => &[0],
        17 => &[0],
        _ => &[],
    }
}
pub fn sync_foreign_read(minor: u8) -> &'static [usize] {
    match minor {
        5 => &[0],
        10 => &[0],
        13 => &[0],
        18 => &[0],
        _ => &[],
    }
}

pub fn dbe_allowed() -> MinorSet {
    set(&[0, 1, 2, 3, 4, 5, 6, 7])
}
pub fn dbe_replies() -> MinorSet {
    set(&[0, 6, 7])
}

pub fn xinerama_allowed() -> MinorSet {
    set(&[0, 1, 2, 3, 4, 5])
}

/// MIT-SHM minors that carry a reply and are refused on their own:
/// `ShmGetImage` (4) reads a drawable this connection may not own, and
/// `ShmCreateSegment` (7) hands out a shareable segment. The rest -- query,
/// attach, detach, put-image, create-pixmap, attach-fd -- are the client's own
/// buffer transport and pass.
pub fn mit_shm_replies() -> MinorSet {
    set(&[4, 7])
}
pub fn xcmisc_allowed() -> MinorSet {
    set(&[0, 1, 2])
}
pub fn generic_event_allowed() -> MinorSet {
    set(&[0])
}
pub fn big_requests_allowed() -> MinorSet {
    set(&[0])
}

/// Generic (XGE) events the proxy forwards; everything else is dropped.
/// The value is `"all"` for an extension whose every event is judged safe, or
/// a set of allowed evtypes otherwise.
pub fn generic_event_allow(ext: &str, evtype: u16) -> Option<bool> {
    match ext {
        "XInputExtension" => Some(matches!(
            evtype,
            1 | 2
                | 3
                | 4
                | 5
                | 6
                | 11
                | 12
                | 15
                | 16
                | 17
                | 22
                | 23
                | 24
                | 18
                | 19
                | 20
                | 21
                | 25
                | 26
                | 27
                | 28
                | 29
                | 30
        )),
        "Present" => Some(true),
        "DAMAGE" => Some(true),
        _ => None,
    }
}

// -- XInput2 event masks ---------------------------------------------------

pub const XI_TAP_MASK: u32 = (1 << 2)
    | (1 << 3)
    | (1 << 4)
    | (1 << 5)
    | (1 << 6)
    | (1 << 13)
    | (1 << 14)
    | (1 << 15)
    | (1 << 16)
    | (1 << 17)
    | (1 << 18)
    | (1 << 19)
    | (1 << 20)
    | (1 << 22)
    | (1 << 23)
    | (1 << 24);
pub const XI_CROSSING_FOCUS_MASK: u32 = (1 << 7) | (1 << 8) | (1 << 9) | (1 << 10);
pub const XI_RAW_MOTION_MASK: u32 = 1 << 17;
pub const XI_TAP_EXCEPT_RAW_MOTION: u32 = XI_TAP_MASK & !XI_RAW_MOTION_MASK;
pub const XI_KEY_TAP_MASK: u32 = (1 << 2) | (1 << 3) | (1 << 13) | (1 << 14);
pub const XI_FOREIGN_EVENT_MASK: u32 = XI_TAP_MASK | XI_CROSSING_FOCUS_MASK;

// -- DRI3 ------------------------------------------------------------------

/// DRI3 minors naming a pixmap as *input* and getting a dmabuf back.
pub fn dri3_pixmap_arg(minor: u8) -> bool {
    matches!(minor, 2 | 3 | 7 | 8)
}
pub fn dri3_replies(minor: u8) -> bool {
    matches!(minor, 0 | 3 | 5 | 6 | 8)
}
