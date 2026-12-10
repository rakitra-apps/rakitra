//! Rakitra's design tokens for the terminal UI (docs/07-web-ui-design.md#tui).
//!
//! Made by `cargo xtask tokens` from design/tokens.json; do not edit by hand.
//! A colour's truecolour value is its dark-theme value; status is always
//! written as text too, so it reads without colour (`NO_COLOR=1`).

/// One of the 16 colours every terminal has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ansi {
    /// Black.
    Black,
    /// Red.
    Red,
    /// Green.
    Green,
    /// Yellow.
    Yellow,
    /// Blue.
    Blue,
    /// Magenta.
    Magenta,
    /// Cyan.
    Cyan,
    /// White.
    White,
    /// Bright black (grey).
    BrightBlack,
    /// Bright red.
    BrightRed,
    /// Bright green.
    BrightGreen,
    /// Bright yellow.
    BrightYellow,
    /// Bright blue.
    BrightBlue,
    /// Bright magenta.
    BrightMagenta,
    /// Bright cyan.
    BrightCyan,
    /// Bright white.
    BrightWhite,
}

/// A colour for the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    /// Red, green and blue, for truecolour terminals.
    pub rgb: [u8; 3],
    /// The colour to use where only the 16 standard ones exist.
    pub ansi: Ansi,
}

/// Secondary text: descriptions, small labels, metadata.
pub const MUTED_FOREGROUND: Color = Color {
    rgb: [0xB3, 0xBA, 0xC8],
    ansi: Ansi::BrightBlack,
};

/// Main action: primary button, active element.
pub const PRIMARY: Color = Color {
    rgb: [0xFF, 0x91, 0x00],
    ansi: Ansi::BrightYellow,
};

/// Information.
pub const STATUS_INFO: Color = Color {
    rgb: [0xA5, 0xC9, 0xFF],
    ansi: Ansi::Blue,
};

/// Offline, failed, destructive.
pub const STATUS_OFFLINE: Color = Color {
    rgb: [0xFF, 0xA2, 0xA7],
    ansi: Ansi::Red,
};

/// Online, healthy, succeeded.
pub const STATUS_ONLINE: Color = Color {
    rgb: [0x86, 0xE3, 0xAC],
    ansi: Ansi::Green,
};

/// Needs attention.
pub const STATUS_WARNING: Color = Color {
    rgb: [0xF8, 0xD9, 0x75],
    ansi: Ansi::Yellow,
};
