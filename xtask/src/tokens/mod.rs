//! `xtask tokens`: checks `design/tokens.json`, the one source of the design
//! tokens (docs/07-web-ui-design.md#design-token), and writes what is made
//! from it: the web's CSS variables and the terminal UI's colours.
//!
//! The check refuses a token file that misses a role shadcn-svelte needs,
//! points a role at one that does not exist or at itself, holds a malformed
//! value, or pairs text with a background below its WCAG 2.x contrast
//! minimum. Every problem is listed, not just the first.

mod render;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use serde::Deserialize;

use crate::Outcome;
use crate::error::Error;

/// The token file, relative to the workspace root.
pub(crate) const SOURCE: &str = "design/tokens.json";

/// The web's CSS variables, made from [`SOURCE`].
pub(crate) const CSS: &str = "web/src/lib/styles/tokens.css";

/// The terminal UI's colours, made from [`SOURCE`].
pub(crate) const RUST: &str = "crates/rakitra-tokens/src/lib.rs";

/// Colour roles that must exist: every one shadcn-svelte reads, and
/// Rakitra's status and brand colours.
const REQUIRED_COLORS: &[&str] = &[
    "background",
    "foreground",
    "card",
    "card-foreground",
    "popover",
    "popover-foreground",
    "primary",
    "primary-foreground",
    "secondary",
    "secondary-foreground",
    "muted",
    "muted-foreground",
    "accent",
    "accent-foreground",
    "destructive",
    "destructive-foreground",
    "border",
    "input",
    "ring",
    "chart-1",
    "chart-2",
    "chart-3",
    "chart-4",
    "chart-5",
    "sidebar",
    "sidebar-foreground",
    "sidebar-primary",
    "sidebar-primary-foreground",
    "sidebar-accent",
    "sidebar-accent-foreground",
    "sidebar-border",
    "sidebar-ring",
    "status-online",
    "status-warning",
    "status-offline",
    "status-info",
    "brand-symbol",
    "charcoal",
    "white",
];

/// The radii docs/07-web-ui-design.md names.
const REQUIRED_RADII: &[&str] = &["control", "card", "panel", "badge"];

/// The type styles docs/07-web-ui-design.md names.
const REQUIRED_TYPES: &[&str] = &["title", "section", "body", "label", "mono"];

/// The token file as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Source {
    #[serde(rename = "$comment")]
    _comment: String,
    colors: BTreeMap<String, ColorToken>,
    #[serde(rename = "chart-source")]
    _charts_from: String,
    contrast: Vec<Pair>,
    terminal: BTreeMap<String, Ansi>,
    fonts: Fonts,
    #[serde(rename = "type")]
    types: BTreeMap<String, TypeStyle>,
    spacing: Vec<u32>,
    radius: BTreeMap<String, u32>,
}

/// A colour role: a value per theme, or the same as another role.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ColorToken {
    Themed(Themed),
    Same(Same),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Themed {
    light: String,
    dark: String,
    #[serde(rename = "use")]
    usage: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Same {
    #[serde(rename = "same-as")]
    same_as: String,
    #[serde(rename = "use")]
    usage: String,
}

/// Text (or a UI part) that is shown on each of `on`, in both themes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    text: String,
    on: Vec<String>,
    kind: Kind,
}

/// How much contrast a pair needs (WCAG 2.2 AA).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    /// Text: 4.5:1.
    Text,
    /// A UI part that must be seen, such as a focus ring: 3:1.
    Ui,
    /// A line that only decorates; reported, not checked.
    Decorative,
}

impl Kind {
    /// The lowest ratio allowed.
    const fn minimum(self) -> Option<f64> {
        match self {
            Self::Text => Some(4.5),
            Self::Ui => Some(3.0),
            Self::Decorative => None,
        }
    }
}

/// One of the 16 colours every terminal has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Ansi {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    White,
    BrightBlack,
    BrightRed,
    BrightGreen,
    BrightYellow,
    BrightBlue,
    BrightMagenta,
    BrightCyan,
    BrightWhite,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fonts {
    sans: String,
    mono: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum FontRole {
    Sans,
    Mono,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct TypeStyle {
    /// Applied by components through Tailwind's `font-sans`/`font-mono`;
    /// a type style in CSS has no font family of its own.
    #[serde(rename = "font")]
    _font: FontRole,
    weight: u16,
    size: u32,
    line_height: Option<u32>,
    #[serde(rename = "use")]
    _usage: String,
}

/// A colour value as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Value {
    /// `#RRGGBB`.
    Hex([u8; 3]),
    /// `oklch(L C H)`, kept as written; only shadcn's chart colours use it.
    Oklch(String),
}

/// Both themes' values of one role, after following `same-as`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resolved {
    light: Value,
    dark: Value,
    usage: String,
}

/// A checked token file, ready to render.
#[derive(Debug)]
pub(crate) struct Tokens {
    colors: BTreeMap<String, Resolved>,
    contrast: Vec<Measured>,
    terminal: BTreeMap<String, Ansi>,
    fonts: Fonts,
    types: BTreeMap<String, TypeStyle>,
    spacing: u32,
    radius: BTreeMap<String, u32>,
}

/// One pair's contrast in one theme.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Measured {
    text: String,
    on: String,
    theme: &'static str,
    ratio: f64,
    kind: Kind,
}

/// Parses `#RRGGBB` (either case) or `oklch(L C H)` with `0 <= L <= 1` and
/// non-negative `C` and `H`.
pub(crate) fn parse_value(text: &str) -> Option<Value> {
    if let Some(hex) = text.strip_prefix('#') {
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let channel = |at: usize| u8::from_str_radix(hex.get(at..at.saturating_add(2))?, 16).ok();
        return Some(Value::Hex([channel(0)?, channel(2)?, channel(4)?]));
    }
    let inner = text.strip_prefix("oklch(")?.strip_suffix(')')?;
    let numbers: Vec<f64> = inner
        .split(' ')
        .map(|part| {
            part.parse::<f64>()
                .ok()
                .filter(|n| n.is_finite() && *n >= 0.0 && !part.starts_with('+'))
        })
        .collect::<Option<_>>()?;
    match numbers.as_slice() {
        [l, _, _] if *l <= 1.0 => Some(Value::Oklch(text.to_owned())),
        _ => None,
    }
}

/// WCAG 2.x relative luminance of an sRGB colour.
fn luminance(rgb: [u8; 3]) -> f64 {
    let [r, g, b] = rgb.map(|channel| {
        let c = f64::from(channel) / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    0.0722_f64.mul_add(b, 0.2126_f64.mul_add(r, 0.7152 * g))
}

/// WCAG 2.x contrast ratio between two colours, from 1 to 21.
pub(crate) fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Checks `source` and returns the tokens ready to render, or every problem
/// found.
pub(crate) fn check(source: Source) -> Result<Tokens, Vec<String>> {
    let mut problems = Vec::new();
    check_text(&source, &mut problems);
    for name in REQUIRED_COLORS {
        if !source.colors.contains_key(*name) {
            problems.push(format!("color `{name}` is missing"));
        }
    }
    let colors = resolve(&source.colors, &mut problems);
    let measured = measure(&source.contrast, &colors, &mut problems);
    for name in source.terminal.keys() {
        hex_of(&colors, name, "dark", "terminal", &mut problems);
    }
    check_types(&source.types, &mut problems);
    let spacing = check_spacing(&source.spacing, &mut problems);
    for name in REQUIRED_RADII {
        if !source.radius.contains_key(*name) {
            problems.push(format!("radius `{name}` is missing"));
        }
    }
    for (name, value) in &source.radius {
        if *value == 0 {
            problems.push(format!("radius `{name}` must be above 0"));
        }
    }

    if problems.is_empty() {
        Ok(Tokens {
            colors,
            contrast: measured,
            terminal: source.terminal,
            fonts: source.fonts,
            types: source.types,
            spacing,
            radius: source.radius,
        })
    } else {
        Err(problems)
    }
}

/// Names and text are written into CSS and Rust as they are, so they are
/// held to what can stand there without quoting.
fn check_text(source: &Source, problems: &mut Vec<String>) {
    let names = [
        ("color", source.colors.keys().collect::<Vec<_>>()),
        ("type", source.types.keys().collect()),
        ("radius", source.radius.keys().collect()),
    ];
    for (part, keys) in names {
        for name in keys.into_iter().filter(|name| !is_name(name)) {
            problems.push(format!(
                "{part} `{name}`: a name is lowercase words of letters and digits joined by '-'"
            ));
        }
    }
    for (name, token) in &source.colors {
        let usage = match token {
            ColorToken::Themed(themed) => &themed.usage,
            ColorToken::Same(same) => &same.usage,
        };
        if usage.is_empty() || usage.chars().any(char::is_control) {
            problems.push(format!(
                "color `{name}`: `use` must be one line of printable text"
            ));
        }
    }
    for (role, family) in [("sans", &source.fonts.sans), ("mono", &source.fonts.mono)] {
        if family.is_empty()
            || !family
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b' ' || b == b'-')
        {
            problems.push(format!(
                "font `{role}`: a family name is letters, digits, spaces and '-'"
            ));
        }
    }
}

/// Every pair's contrast in both themes; a pair below its minimum is a
/// problem.
fn measure(
    pairs: &[Pair],
    colors: &BTreeMap<String, Resolved>,
    problems: &mut Vec<String>,
) -> Vec<Measured> {
    let mut measured = Vec::new();
    for pair in pairs {
        for on in &pair.on {
            for theme in ["light", "dark"] {
                let text = hex_of(colors, &pair.text, theme, "contrast", problems);
                let back = hex_of(colors, on, theme, "contrast", problems);
                let (Some(text), Some(back)) = (text, back) else {
                    continue;
                };
                let ratio = contrast(text, back);
                if let Some(minimum) = pair.kind.minimum()
                    && !meets(ratio, minimum)
                {
                    problems.push(format!(
                        "contrast: `{}` on `{on}` ({theme}) is {}, below the {} minimum of {}",
                        pair.text,
                        ratio_text(ratio),
                        kind_name(pair.kind),
                        ratio_text(minimum),
                    ));
                }
                measured.push(Measured {
                    text: pair.text.clone(),
                    on: on.clone(),
                    theme,
                    ratio,
                    kind: pair.kind,
                });
            }
        }
    }
    measured
}

fn check_types(types: &BTreeMap<String, TypeStyle>, problems: &mut Vec<String>) {
    for name in REQUIRED_TYPES {
        if !types.contains_key(*name) {
            problems.push(format!("type `{name}` is missing"));
        }
    }
    for (name, style) in types {
        if style.size == 0 {
            problems.push(format!("type `{name}`: size must be above 0"));
        }
        if style.line_height.is_some_and(|line| line < style.size) {
            problems.push(format!("type `{name}`: line-height is below the size"));
        }
        if !(100..=900).contains(&style.weight) || style.weight % 100 != 0 {
            problems.push(format!(
                "type `{name}`: weight must be 100, 200, ... 900, not {}",
                style.weight
            ));
        }
    }
}

/// Whether `name` is lowercase words of ASCII letters and digits joined by
/// single '-', the first starting with a letter: a CSS name as it is, and a
/// Rust name once upper-cased with '-' as '_'.
fn is_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// The scale steps up by its first value, which Tailwind's `--spacing` is.
fn check_spacing(spacing: &[u32], problems: &mut Vec<String>) -> u32 {
    let Some(&unit) = spacing.first() else {
        problems.push("spacing: the scale is empty".to_owned());
        return 0;
    };
    if unit == 0 {
        problems.push("spacing: steps must be above 0".to_owned());
        return 0;
    }
    if spacing.windows(2).any(|w| matches!(w, [a, b] if a >= b)) {
        problems.push("spacing: the scale must grow step by step".to_owned());
    }
    if spacing.iter().any(|step| step.checked_rem(unit) != Some(0)) {
        problems.push(format!("spacing: every step must be a multiple of {unit}"));
    }
    unit
}

/// Follows `same-as` to a value for every role, reporting unknown targets,
/// cycles and malformed values.
fn resolve(
    colors: &BTreeMap<String, ColorToken>,
    problems: &mut Vec<String>,
) -> BTreeMap<String, Resolved> {
    let mut resolved = BTreeMap::new();
    for (name, token) in colors {
        let mut seen = BTreeSet::from([name.as_str()]);
        let mut current = token;
        let usage = match token {
            ColorToken::Themed(themed) => &themed.usage,
            ColorToken::Same(same) => &same.usage,
        };
        // A chain without a circle visits each role at most once, so the
        // bound is never what ends it.
        let mut themed = None;
        for _ in 0..=colors.len() {
            match current {
                ColorToken::Themed(found) => {
                    themed = Some(found);
                    break;
                }
                ColorToken::Same(same) => {
                    let Some(next) = colors.get(&same.same_as) else {
                        problems.push(format!(
                            "color `{name}`: same-as `{}`, which does not exist",
                            same.same_as
                        ));
                        break;
                    };
                    if !seen.insert(same.same_as.as_str()) {
                        problems.push(format!("color `{name}`: same-as goes round in a circle"));
                        break;
                    }
                    current = next;
                }
            }
        }
        let Some(themed) = themed else { continue };
        // A role named through same-as reports its value under its own name.
        let values = [("light", &themed.light), ("dark", &themed.dark)].map(|(theme, text)| {
            let value = parse_value(text);
            if value.is_none() && !matches!(token, ColorToken::Same(_)) {
                problems.push(format!(
                    "color `{name}` ({theme}): `{text}` is neither #RRGGBB nor oklch(L C H)"
                ));
            }
            value
        });
        if let [Some(light), Some(dark)] = values {
            resolved.insert(
                name.clone(),
                Resolved {
                    light,
                    dark,
                    usage: usage.clone(),
                },
            );
        }
    }
    resolved
}

/// The `#RRGGBB` value of `name` in `theme`, or a problem: contrast and the
/// terminal need sRGB.
fn hex_of(
    colors: &BTreeMap<String, Resolved>,
    name: &str,
    theme: &str,
    part: &str,
    problems: &mut Vec<String>,
) -> Option<[u8; 3]> {
    let Some(resolved) = colors.get(name) else {
        let problem = format!("{part}: color `{name}` does not exist or has no value");
        if !problems.contains(&problem) {
            problems.push(problem);
        }
        return None;
    };
    match if theme == "light" {
        &resolved.light
    } else {
        &resolved.dark
    } {
        Value::Hex(rgb) => Some(*rgb),
        Value::Oklch(_) => {
            problems.push(format!("{part}: color `{name}` ({theme}) must be #RRGGBB"));
            None
        }
    }
}

const fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Text => "text",
        Kind::Ui => "UI",
        Kind::Decorative => "decorative",
    }
}

/// Whether `ratio` reaches `minimum`; WCAG's minimums are inclusive.
fn meets(ratio: f64, minimum: f64) -> bool {
    ratio >= minimum
}

/// A ratio as `7.21:1`, rounded down so a ratio just below a minimum never
/// prints as reaching it.
fn ratio_text(ratio: f64) -> String {
    format!("{:.2}:1", (ratio * 100.0).floor() / 100.0)
}

/// Runs `xtask tokens [--check]`.
///
/// Both forms check the token file and print each pair's contrast. Without
/// arguments the made files are written; with `--check` the command only
/// reports whether the committed ones are current.
pub(crate) fn command(args: &[&str], root: &Path, out: &mut dyn Write) -> Result<Outcome, Error> {
    let write = match args {
        [] => true,
        ["--check"] => false,
        _ => return Err(Error::Usage("tokens takes only --check".into())),
    };
    let text = fs::read_to_string(root.join(SOURCE))
        .map_err(|e| Error::io(format!("reading {SOURCE}"), e))?;
    let source: Source = serde_json::from_str(&text)?;
    let mut report = String::new();
    let outcome = match check(source) {
        Err(problems) => {
            for problem in &problems {
                let _ = writeln!(report, "{SOURCE}: {problem}");
            }
            let _ = writeln!(report, "{} problems in {SOURCE}", problems.len());
            Outcome::Failed
        }
        Ok(tokens) => {
            for m in &tokens.contrast {
                let _ = writeln!(
                    report,
                    "{:<24}on {:<12}{:<6}{:>8}  {}",
                    m.text,
                    m.on,
                    m.theme,
                    ratio_text(m.ratio),
                    kind_name(m.kind)
                );
            }
            let mut outcome = Outcome::Passed;
            for (path, made) in [(CSS, render::css(&tokens)), (RUST, render::rust(&tokens))] {
                let target = root.join(path);
                let current = match fs::read_to_string(&target) {
                    Ok(text) => Some(text),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                    Err(e) => return Err(Error::io(format!("reading {path}"), e)),
                };
                if current.as_deref() == Some(made.as_str()) {
                    let _ = writeln!(report, "{path} is up to date");
                } else if write {
                    if let Some(dir) = target.parent() {
                        fs::create_dir_all(dir)
                            .map_err(|e| Error::io(format!("creating the folder of {path}"), e))?;
                    }
                    fs::write(&target, made)
                        .map_err(|e| Error::io(format!("writing {path}"), e))?;
                    let _ = writeln!(report, "wrote {path}");
                } else {
                    let _ = writeln!(report, "{path} is out of date; run `cargo xtask tokens`");
                    outcome = Outcome::Failed;
                }
            }
            outcome
        }
    };
    out.write_all(report.as_bytes())
        .map_err(|e| Error::io("writing output", e))?;
    Ok(outcome)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
