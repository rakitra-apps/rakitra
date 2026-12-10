//! Writes the files made from the checked tokens.

use std::fmt::Write as _;

use super::{Ansi, Tokens, Value};

/// Every ANSI colour: its name in Rust, and what to call it in docs.
const ANSI: [(Ansi, &str, &str); 16] = [
    (Ansi::Black, "Black", "Black"),
    (Ansi::Red, "Red", "Red"),
    (Ansi::Green, "Green", "Green"),
    (Ansi::Yellow, "Yellow", "Yellow"),
    (Ansi::Blue, "Blue", "Blue"),
    (Ansi::Magenta, "Magenta", "Magenta"),
    (Ansi::Cyan, "Cyan", "Cyan"),
    (Ansi::White, "White", "White"),
    (Ansi::BrightBlack, "BrightBlack", "Bright black (grey)"),
    (Ansi::BrightRed, "BrightRed", "Bright red"),
    (Ansi::BrightGreen, "BrightGreen", "Bright green"),
    (Ansi::BrightYellow, "BrightYellow", "Bright yellow"),
    (Ansi::BrightBlue, "BrightBlue", "Bright blue"),
    (Ansi::BrightMagenta, "BrightMagenta", "Bright magenta"),
    (Ansi::BrightCyan, "BrightCyan", "Bright cyan"),
    (Ansi::BrightWhite, "BrightWhite", "Bright white"),
];

fn css_value(value: &Value) -> String {
    match value {
        Value::Hex([r, g, b]) => format!("#{r:02X}{g:02X}{b:02X}"),
        Value::Oklch(text) => text.clone(),
    }
}

/// `web/src/lib/styles/tokens.css`: every colour role as a CSS variable
/// under its shadcn name, for the light (`:root`) and dark (`.dark`)
/// themes, and Tailwind v4's theme built on them.
pub(super) fn css(tokens: &Tokens) -> String {
    let mut out = String::from(
        "/* Made by `cargo xtask tokens` from design/tokens.json; do not edit by hand.\n   \
         The rules for using these are in docs/07-web-ui-design.md. */\n",
    );
    let control = tokens.radius.get("control").copied().unwrap_or_default();
    for (selector, dark) in [(":root", false), (".dark", true)] {
        let _ = writeln!(out, "\n{selector} {{");
        if !dark {
            let _ = writeln!(out, "  --radius: {control}px;");
        }
        for (name, color) in &tokens.colors {
            let value = if dark { &color.dark } else { &color.light };
            let _ = writeln!(out, "  --{name}: {};", css_value(value));
        }
        out.push_str("}\n");
    }
    out.push_str("\n@theme inline {\n");
    for name in tokens.colors.keys() {
        let _ = writeln!(out, "  --color-{name}: var(--{name});");
    }
    let _ = writeln!(
        out,
        "  --font-sans: \"{}\", ui-sans-serif, system-ui, sans-serif;",
        tokens.fonts.sans
    );
    let _ = writeln!(
        out,
        "  --font-mono: \"{}\", ui-monospace, monospace;",
        tokens.fonts.mono
    );
    for (name, style) in &tokens.types {
        let _ = writeln!(out, "  --text-{name}: {}px;", style.size);
        if let Some(line) = style.line_height {
            let _ = writeln!(out, "  --text-{name}--line-height: {line}px;");
        }
        let _ = writeln!(out, "  --text-{name}--font-weight: {};", style.weight);
    }
    let _ = writeln!(out, "  --spacing: {}px;", tokens.spacing);
    for (name, value) in &tokens.radius {
        let _ = writeln!(out, "  --radius-{name}: {value}px;");
    }
    out.push_str("}\n");
    out
}

/// `crates/rakitra-tokens/src/lib.rs`: the terminal's colours, as rustfmt
/// lays them out.
pub(super) fn rust(tokens: &Tokens) -> String {
    let mut out = String::from(
        "//! Rakitra's design tokens for the terminal UI (docs/07-web-ui-design.md#tui).\n\
         //!\n\
         //! Made by `cargo xtask tokens` from design/tokens.json; do not edit by hand.\n\
         //! A colour's truecolour value is its dark-theme value; status is always\n\
         //! written as text too, so it reads without colour (`NO_COLOR=1`).\n\
         \n\
         /// One of the 16 colours every terminal has.\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq)]\n\
         pub enum Ansi {\n",
    );
    for (_, name, doc) in ANSI {
        let _ = writeln!(out, "    /// {doc}.\n    {name},");
    }
    out.push_str(
        "}\n\
         \n\
         /// A colour for the terminal.\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq)]\n\
         pub struct Color {\n    \
         /// Red, green and blue, for truecolour terminals.\n    \
         pub rgb: [u8; 3],\n    \
         /// The colour to use where only the 16 standard ones exist.\n    \
         pub ansi: Ansi,\n\
         }\n",
    );
    for (name, ansi) in &tokens.terminal {
        let Some(color) = tokens.colors.get(name) else {
            continue;
        };
        let Value::Hex([r, g, b]) = color.dark else {
            continue;
        };
        let ansi = ANSI
            .iter()
            .find(|(variant, _, _)| variant == ansi)
            .map_or("Black", |(_, ident, _)| ident);
        let _ = write!(
            out,
            "\n/// {}.\npub const {}: Color = Color {{\n    rgb: [0x{r:02X}, 0x{g:02X}, 0x{b:02X}],\n    ansi: Ansi::{ansi},\n}};\n",
            color.usage,
            name.to_ascii_uppercase().replace('-', "_"),
        );
    }
    out
}
