//! Wire-level names and offsets: core request names, the body offsets that
//! carry a resource id or an atom, extension minor opcodes, and the predefined
//! atoms.  This is the data [`crate::relay`] and [`crate::judge`] key on.
//!
//! Reference implementation: <https://github.com/a-d-j-i/x11_filter> (MIT).
//!
//! The tables are copied from the original's module-level dictionaries and
//! frozen as `match`es so a name that is not here is a compile-time unknown,
//! reported as `None` rather than silently skipped.

/// The core request name for an opcode, or `None` for a gap in the protocol.
pub fn core_name(opcode: u8) -> Option<&'static str> {
    Some(match opcode {
        1 => "CreateWindow",
        2 => "ChangeWindowAttributes",
        3 => "GetWindowAttributes",
        4 => "DestroyWindow",
        5 => "DestroySubwindows",
        6 => "ChangeSaveSet",
        7 => "ReparentWindow",
        8 => "MapWindow",
        9 => "MapSubwindows",
        10 => "UnmapWindow",
        11 => "UnmapSubwindows",
        12 => "ConfigureWindow",
        13 => "CirculateWindow",
        14 => "GetGeometry",
        15 => "QueryTree",
        16 => "InternAtom",
        17 => "GetAtomName",
        18 => "ChangeProperty",
        19 => "DeleteProperty",
        20 => "GetProperty",
        21 => "ListProperties",
        22 => "SetSelectionOwner",
        23 => "GetSelectionOwner",
        24 => "ConvertSelection",
        25 => "SendEvent",
        26 => "GrabPointer",
        27 => "UngrabPointer",
        28 => "GrabButton",
        29 => "UngrabButton",
        30 => "ChangeActivePointerGrab",
        31 => "GrabKeyboard",
        32 => "UngrabKeyboard",
        33 => "GrabKey",
        34 => "UngrabKey",
        35 => "AllowEvents",
        36 => "GrabServer",
        37 => "UngrabServer",
        38 => "QueryPointer",
        39 => "GetMotionEvents",
        40 => "TranslateCoordinates",
        41 => "WarpPointer",
        42 => "SetInputFocus",
        43 => "GetInputFocus",
        44 => "QueryKeymap",
        45 => "OpenFont",
        46 => "CloseFont",
        47 => "QueryFont",
        48 => "QueryTextExtents",
        49 => "ListFonts",
        50 => "ListFontsWithInfo",
        51 => "SetFontPath",
        52 => "GetFontPath",
        53 => "CreatePixmap",
        54 => "FreePixmap",
        55 => "CreateGC",
        56 => "ChangeGC",
        57 => "CopyGC",
        58 => "SetDashes",
        59 => "SetClipRectangles",
        60 => "FreeGC",
        61 => "ClearArea",
        62 => "CopyArea",
        63 => "CopyPlane",
        64 => "PolyPoint",
        65 => "PolyLine",
        66 => "PolySegment",
        67 => "PolyRectangle",
        68 => "PolyArc",
        69 => "FillPoly",
        70 => "PolyFillRectangle",
        71 => "PolyFillArc",
        72 => "PutImage",
        73 => "GetImage",
        74 => "PolyText8",
        75 => "PolyText16",
        76 => "ImageText8",
        77 => "ImageText16",
        78 => "CreateColormap",
        79 => "FreeColormap",
        80 => "CopyColormapAndFree",
        81 => "InstallColormap",
        82 => "UninstallColormap",
        83 => "ListInstalledColormaps",
        84 => "AllocColor",
        85 => "AllocNamedColor",
        86 => "AllocColorCells",
        87 => "AllocColorPlanes",
        88 => "FreeColors",
        89 => "StoreColors",
        90 => "StoreNamedColor",
        91 => "QueryColors",
        92 => "LookupColor",
        93 => "CreateCursor",
        94 => "CreateGlyphCursor",
        95 => "FreeCursor",
        96 => "RecolorCursor",
        97 => "QueryBestSize",
        98 => "QueryExtension",
        99 => "ListExtensions",
        100 => "ChangeKeyboardMapping",
        101 => "GetKeyboardMapping",
        102 => "ChangeKeyboardControl",
        103 => "GetKeyboardControl",
        104 => "Bell",
        105 => "ChangePointerControl",
        106 => "GetPointerControl",
        107 => "SetScreenSaver",
        108 => "GetScreenSaver",
        109 => "ChangeHosts",
        110 => "ListHosts",
        111 => "SetAccessControl",
        112 => "SetCloseDownMode",
        113 => "KillClient",
        114 => "RotateProperties",
        115 => "ForceScreenSaver",
        116 => "SetPointerMapping",
        117 => "GetPointerMapping",
        118 => "SetModifierMapping",
        119 => "GetModifierMapping",
        127 => "NoOperation",
        _ => return None,
    })
}

/// The reverse lookup: core request name -> opcode.  Used to write allowlists
/// as request names rather than a wall of opcode numbers.
pub fn core_opcode(name: &str) -> Option<u8> {
    // Kept in lock-step with core_name by a single table, so the two cannot
    // drift.  Opcode 0 is never a valid name.
    (1u8..=127).find(|&opcode| core_name(opcode) == Some(name))
}

/// Body offsets (past the 4-byte request header) that carry a resource id a
/// policy would rule on, keyed by core opcode.  Each entry is `(field name,
/// byte offset)`.  Only the requests a policy cares about are listed: drawing
/// requests name the client's own drawables and are uninteresting here.
pub fn resource_fields(opcode: u8) -> &'static [(&'static str, usize)] {
    match opcode {
        2 => &[("window", 0)],
        3 => &[("window", 0)],
        14 => &[("drawable", 0)],
        15 => &[("window", 0)],
        18 => &[("window", 0)],
        19 => &[("window", 0)],
        20 => &[("window", 0)],
        21 => &[("window", 0)],
        22 => &[("owner", 0)],
        24 => &[("requestor", 0)],
        25 => &[("destination", 0)],
        26 => &[("grab-window", 0)],
        28 => &[("grab-window", 0)],
        31 => &[("grab-window", 0)],
        33 => &[("grab-window", 0)],
        42 => &[("focus", 0)],
        61 => &[("window", 0)],
        62 => &[("src", 0), ("dst", 4)],
        63 => &[("src", 0), ("dst", 4)],
        72 => &[("drawable", 0)],
        73 => &[("drawable", 0)],
        114 => &[("window", 0)],
        _ => &[],
    }
}

/// The body offset of the interesting *atom* for a core request -- which
/// selection, which property.  This is what a policy keys on:
/// `ConvertSelection(CLIPBOARD)` and `ConvertSelection(_XSETTINGS_S0)` are the
/// same request and want opposite answers.
pub fn atom_field(opcode: u8) -> Option<usize> {
    match opcode {
        18 => Some(4), // ChangeProperty     -> property
        19 => Some(4), // DeleteProperty     -> property
        20 => Some(4), // GetProperty        -> property
        22 => Some(4), // SetSelectionOwner  -> selection
        23 => Some(0), // GetSelectionOwner  -> selection
        24 => Some(4), // ConvertSelection   -> selection
        _ => None,
    }
}

/// The minor opcode name for an extension's sub-request, or `None` for a minor
/// the tables have not catalogued (reported by number).
pub fn ext_minor_name(ext: &str, minor: u8) -> Option<&'static str> {
    match ext {
        "RENDER" => render_minor(minor),
        "XFIXES" => xfixes_minor(minor),
        "XKEYBOARD" => xkb_minor(minor),
        "RANDR" => randr_minor(minor),
        "SHAPE" => shape_minor(minor),
        "MIT-SHM" => mit_shm_minor(minor),
        _ => None,
    }
}

fn render_minor(minor: u8) -> Option<&'static str> {
    Some(match minor {
        0 => "QueryVersion",
        1 => "QueryPictFormats",
        2 => "QueryPictIndexValues",
        4 => "CreatePicture",
        5 => "ChangePicture",
        6 => "SetPictureClipRectangles",
        7 => "FreePicture",
        8 => "Composite",
        10 => "Trapezoids",
        11 => "Triangles",
        12 => "TriStrip",
        13 => "TriFan",
        17 => "CreateGlyphSet",
        18 => "ReferenceGlyphSet",
        19 => "FreeGlyphSet",
        20 => "AddGlyphs",
        22 => "FreeGlyphs",
        23 => "CompositeGlyphs8",
        24 => "CompositeGlyphs16",
        25 => "CompositeGlyphs32",
        26 => "FillRectangles",
        27 => "CreateCursor",
        28 => "SetPictureTransform",
        29 => "QueryFilters",
        30 => "SetPictureFilter",
        31 => "CreateAnimCursor",
        32 => "AddTraps",
        33 => "CreateSolidFill",
        34 => "CreateLinearGradient",
        35 => "CreateRadialGradient",
        36 => "CreateConicalGradient",
        _ => return None,
    })
}

fn xfixes_minor(minor: u8) -> Option<&'static str> {
    Some(match minor {
        0 => "QueryVersion",
        1 => "ChangeSaveSet",
        2 => "SelectSelectionInput",
        3 => "SelectCursorInput",
        4 => "GetCursorImage",
        5 => "CreateRegion",
        10 => "DestroyRegion",
        11 => "SetRegion",
        12 => "CopyRegion",
        13 => "UnionRegion",
        14 => "IntersectRegion",
        15 => "SubtractRegion",
        16 => "InvertRegion",
        17 => "TranslateRegion",
        18 => "RegionExtents",
        19 => "FetchRegion",
        20 => "SetGCClipRegion",
        21 => "SetWindowShapeRegion",
        22 => "SetPictureClipRegion",
        23 => "SetCursorName",
        24 => "GetCursorName",
        25 => "GetCursorImageAndName",
        26 => "ChangeCursor",
        27 => "ChangeCursorByName",
        29 => "HideCursor",
        30 => "ShowCursor",
        _ => return None,
    })
}

fn xkb_minor(minor: u8) -> Option<&'static str> {
    Some(match minor {
        0 => "UseExtension",
        1 => "SelectEvents",
        3 => "Bell",
        4 => "GetState",
        5 => "LatchLockState",
        6 => "GetControls",
        7 => "SetControls",
        8 => "GetMap",
        9 => "SetMap",
        10 => "GetCompatMap",
        11 => "SetCompatMap",
        12 => "GetIndicatorState",
        13 => "GetIndicatorMap",
        14 => "SetIndicatorMap",
        15 => "GetNamedIndicator",
        16 => "SetNamedIndicator",
        17 => "GetNames",
        18 => "SetNames",
        19 => "GetGeometry",
        20 => "SetGeometry",
        21 => "PerClientFlags",
        22 => "ListComponents",
        23 => "GetKbdByName",
        24 => "GetDeviceInfo",
        25 => "SetDeviceInfo",
        101 => "SetDebuggingFlags",
        _ => return None,
    })
}

fn randr_minor(minor: u8) -> Option<&'static str> {
    Some(match minor {
        0 => "QueryVersion",
        2 => "SetScreenConfig",
        4 => "SelectInput",
        5 => "GetScreenInfo",
        6 => "GetScreenSizeRange",
        7 => "SetScreenSize",
        8 => "GetScreenResources",
        9 => "GetOutputInfo",
        10 => "ListOutputProperties",
        11 => "QueryOutputProperty",
        12 => "ConfigureOutputProperty",
        13 => "ChangeOutputProperty",
        14 => "DeleteOutputProperty",
        15 => "GetOutputProperty",
        16 => "CreateMode",
        17 => "DestroyMode",
        18 => "AddOutputMode",
        19 => "DeleteOutputMode",
        20 => "GetCrtcInfo",
        21 => "SetCrtcConfig",
        22 => "GetCrtcGammaSize",
        23 => "GetCrtcGamma",
        24 => "SetCrtcGamma",
        25 => "GetScreenResourcesCurrent",
        26 => "SetCrtcTransform",
        27 => "GetCrtcTransform",
        28 => "GetPanning",
        29 => "SetPanning",
        30 => "SetOutputPrimary",
        31 => "GetOutputPrimary",
        32 => "GetProviders",
        33 => "GetProviderInfo",
        34 => "SetProviderOffloadSink",
        35 => "SetProviderOutputSource",
        36 => "ListProviderProperties",
        37 => "QueryProviderProperty",
        38 => "ConfigureProviderProperty",
        39 => "ChangeProviderProperty",
        40 => "DeleteProviderProperty",
        41 => "GetProviderProperty",
        42 => "GetMonitors",
        43 => "SetMonitor",
        44 => "DeleteMonitor",
        45 => "CreateLease",
        46 => "FreeLease",
        _ => return None,
    })
}

fn shape_minor(minor: u8) -> Option<&'static str> {
    Some(match minor {
        0 => "QueryVersion",
        1 => "Rectangles",
        2 => "Mask",
        3 => "Combine",
        4 => "Offset",
        5 => "QueryExtents",
        6 => "SelectInput",
        7 => "InputSelected",
        8 => "GetRectangles",
        _ => return None,
    })
}

fn mit_shm_minor(minor: u8) -> Option<&'static str> {
    Some(match minor {
        0 => "QueryVersion",
        1 => "Attach",
        2 => "Detach",
        3 => "PutImage",
        4 => "GetImage",
        5 => "CreatePixmap",
        6 => "AttachFd",
        7 => "CreateSegment",
        _ => return None,
    })
}

/// Atoms 1..68 exist without ever being interned, so no InternAtom reply will
/// ever name them (X11/Xatom.h).
pub fn predefined_atom(atom: u32) -> Option<&'static str> {
    if atom == 0 || atom as usize > 68 {
        return None;
    }
    let name = PREDEFINED_ATOMS[atom as usize];
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

const PREDEFINED_ATOMS: [&str; 69] = [
    "",
    "PRIMARY",
    "SECONDARY",
    "ARC",
    "ATOM",
    "BITMAP",
    "CARDINAL",
    "COLORMAP",
    "CURSOR",
    "CUT_BUFFER0",
    "CUT_BUFFER1",
    "CUT_BUFFER2",
    "CUT_BUFFER3",
    "CUT_BUFFER4",
    "CUT_BUFFER5",
    "CUT_BUFFER6",
    "CUT_BUFFER7",
    "DRAWABLE",
    "FONT",
    "INTEGER",
    "PIXMAP",
    "POINT",
    "RECTANGLE",
    "RESOURCE_MANAGER",
    "RGB_COLOR_MAP",
    "RGB_BEST_MAP",
    "RGB_BLUE_MAP",
    "RGB_DEFAULT_MAP",
    "RGB_GRAY_MAP",
    "RGB_GREEN_MAP",
    "RGB_RED_MAP",
    "STRING",
    "VISUALID",
    "WINDOW",
    "WM_COMMAND",
    "WM_HINTS",
    "WM_CLIENT_MACHINE",
    "WM_ICON_NAME",
    "WM_ICON_SIZE",
    "WM_NAME",
    "WM_NORMAL_HINTS",
    "WM_SIZE_HINTS",
    "WM_ZOOM_HINTS",
    "MIN_SPACE",
    "NORM_SPACE",
    "MAX_SPACE",
    "END_SPACE",
    "SUPERSCRIPT_X",
    "SUPERSCRIPT_Y",
    "SUBSCRIPT_X",
    "SUBSCRIPT_Y",
    "UNDERLINE_POSITION",
    "UNDERLINE_THICKNESS",
    "STRIKEOUT_ASCENT",
    "STRIKEOUT_DESCENT",
    "ITALIC_ANGLE",
    "X_HEIGHT",
    "QUAD_WIDTH",
    "WEIGHT",
    "POINT_SIZE",
    "RESOLUTION",
    "COPYRIGHT",
    "NOTICE",
    "FONT_NAME",
    "FAMILY_NAME",
    "FULL_NAME",
    "CAP_HEIGHT",
    "WM_CLASS",
    "WM_TRANSIENT_FOR",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_opcodes_are_inverse() {
        assert_eq!(core_name(1), Some("CreateWindow"));
        assert_eq!(core_name(127), Some("NoOperation"));
        assert_eq!(core_name(0), None);
        assert_eq!(core_name(120), None);
        assert_eq!(core_opcode("GetImage"), Some(73));
        assert_eq!(core_opcode("NoSuchRequest"), None);
    }

    #[test]
    fn resource_offsets_are_stable() {
        assert_eq!(resource_fields(62), &[("src", 0), ("dst", 4)]);
        assert_eq!(resource_fields(73), &[("drawable", 0)]);
        assert_eq!(resource_fields(1), &[]);
    }

    #[test]
    fn predefined_atoms_match_the_header() {
        assert_eq!(predefined_atom(1), Some("PRIMARY"));
        assert_eq!(predefined_atom(39), Some("WM_NAME"));
        assert_eq!(predefined_atom(68), Some("WM_TRANSIENT_FOR"));
        assert_eq!(predefined_atom(69), None);
        assert_eq!(predefined_atom(0), None);
    }

    #[test]
    fn extension_minors_are_catalogued() {
        assert_eq!(ext_minor_name("XVideo", 8), None); // not in the name table
        assert_eq!(ext_minor_name("RENDER", 8), Some("Composite"));
        assert_eq!(ext_minor_name("XFIXES", 4), Some("GetCursorImage"));
    }
}
