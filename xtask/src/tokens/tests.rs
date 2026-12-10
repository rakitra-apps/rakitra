use std::path::PathBuf;

use serde_json::{Value as Json, json};

use super::*;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_owned()
}

/// The committed token file as JSON, to change one thing at a time.
fn committed() -> Json {
    serde_json::from_str(&fs::read_to_string(repo().join(SOURCE)).unwrap()).unwrap()
}

fn problems(json: &Json) -> Vec<String> {
    let source: Source = serde_json::from_value(json.clone()).unwrap();
    check(source).unwrap_err()
}

fn check_json(json: &Json) -> Result<Tokens, Vec<String>> {
    check(serde_json::from_value(json.clone()).unwrap())
}

fn tokens() -> Tokens {
    check(serde_json::from_value(committed()).unwrap()).unwrap()
}

fn assert_has(problems: &[String], expected: &str) {
    assert!(
        problems.iter().any(|p| p == expected),
        "{expected:?} not in {problems:#?}"
    );
}

// values

#[test]
fn hex_and_oklch_values_parse() {
    assert_eq!(parse_value("#FF9100"), Some(Value::Hex([0xFF, 0x91, 0x00])));
    assert_eq!(parse_value("#ff9100"), Some(Value::Hex([0xFF, 0x91, 0x00])));
    assert_eq!(parse_value("#000000"), Some(Value::Hex([0, 0, 0])));
    for text in [
        "oklch(0.646 0.222 41.116)",
        "oklch(0 0 0)",
        "oklch(1 0.4 360)",
    ] {
        assert_eq!(
            parse_value(text),
            Some(Value::Oklch(text.to_owned())),
            "{text}"
        );
    }
}

#[test]
fn malformed_values_are_refused() {
    for text in [
        "",
        "#",
        "FF9100",
        "#FFF",
        "#FF91000",
        "#FF910",
        "#GG9100",
        "#ＦＦ9100",
        "# FF910",
        "rgb(255, 145, 0)",
        "oklch(0.6 0.1)",
        "oklch(0.6 0.1 40 1)",
        "oklch(1.1 0.1 40)",
        "oklch(-0.1 0.1 40)",
        "oklch(0.6 -0.1 40)",
        "oklch(+0.6 0.1 40)",
        "oklch(0.6  0.1 40)",
        "oklch(0.6 0.1 40",
        "oklch(NaN 0.1 40)",
        "oklch(inf 0.1 40)",
        "oklch(0.6,0.1,40)",
        "OKLCH(0.6 0.1 40)",
    ] {
        assert_eq!(parse_value(text), None, "{text:?}");
    }
}

#[test]
fn contrast_has_its_known_extremes_and_is_symmetric() {
    let (black, white) = ([0, 0, 0], [255, 255, 255]);

    assert!((contrast(black, white) - 21.0).abs() < 1e-9);
    assert!((contrast(white, white) - 1.0).abs() < 1e-9);
    assert!(
        (contrast([0xFF, 0x91, 0x00], black) - contrast(black, [0xFF, 0x91, 0x00])).abs() < 1e-12
    );
    // Below the 0.04045 knee (linear part) and above it (the power curve),
    // against values worked out by hand from the WCAG formula.
    assert!((contrast([0x0A, 0x0A, 0x0A], black) - 1.060_705).abs() < 1e-5);
    assert!((contrast([0x80, 0x80, 0x80], black) - 5.317_210).abs() < 1e-5);
}

#[test]
fn a_ratio_at_the_minimum_meets_it() {
    assert!(meets(4.5, 4.5));
    assert!(meets(4.51, 4.5));
    assert!(!meets(4.499_999, 4.5));
}

#[test]
fn a_line_height_equal_to_the_size_is_fine() {
    let mut json = committed();
    json["type"]["body"]["line-height"] = json!(14);

    assert!(check_json(&json).is_ok());
}

#[test]
fn ratios_print_rounded_down() {
    assert_eq!(ratio_text(4.499_999), "4.49:1");
    assert_eq!(ratio_text(4.5), "4.50:1");
    assert_eq!(ratio_text(21.0), "21.00:1");
}

// the committed file

#[test]
fn the_committed_tokens_pass_with_the_documented_contrast() {
    // docs/07-web-ui-design.md#kontras-terukur, to one decimal.
    let documented = [
        ("foreground", "background", 15.2, 16.6),
        ("foreground", "card", 16.3, 14.9),
        ("foreground", "muted", 14.3, 13.0),
        ("muted-foreground", "background", 6.2, 9.3),
        ("muted-foreground", "card", 6.6, 8.4),
        ("muted-foreground", "muted", 5.8, 7.3),
        ("primary-foreground", "primary", 7.2, 7.2),
        ("ring", "background", 5.4, 9.8),
        ("ring", "card", 5.8, 8.8),
        ("status-online", "card", 7.1, 10.5),
        ("status-warning", "card", 6.7, 11.8),
        ("status-offline", "card", 7.6, 8.5),
        ("status-info", "card", 7.2, 9.6),
        ("destructive-foreground", "destructive", 7.6, 8.5),
        ("border", "background", 1.3, 1.9),
        ("border", "card", 1.4, 1.7),
    ];
    let tokens = tokens();

    assert_eq!(tokens.contrast.len(), documented.len() * 2);
    for (text, on, light, dark) in documented {
        for (theme, expected) in [("light", light), ("dark", dark)] {
            let measured = tokens
                .contrast
                .iter()
                .find(|m| m.text == text && m.on == on && m.theme == theme)
                .unwrap();
            assert!(
                (measured.ratio - expected).abs() < 0.06,
                "{text} on {on} ({theme}): {} vs {expected}",
                measured.ratio
            );
        }
    }
}

#[test]
fn every_derived_role_has_its_sources_value() {
    let tokens = tokens();
    for (derived, source) in [
        ("card-foreground", "foreground"),
        ("popover", "card"),
        ("secondary", "muted"),
        ("input", "border"),
        ("destructive", "status-offline"),
        ("sidebar-primary-foreground", "primary-foreground"),
        ("sidebar-accent", "muted"),
        ("sidebar-ring", "ring"),
    ] {
        let (d, s) = (&tokens.colors[derived], &tokens.colors[source]);
        assert_eq!((&d.light, &d.dark), (&s.light, &s.dark), "{derived}");
        assert_ne!(d.usage, s.usage, "{derived} keeps its own use");
    }
}

#[test]
fn the_committed_files_are_current() {
    let mut out = Vec::new();

    let outcome = command(&["--check"], &repo(), &mut out).unwrap();

    let text = String::from_utf8(out).unwrap();
    assert!(matches!(outcome, Outcome::Passed), "{text}");
    assert!(
        text.ends_with(&format!("{CSS} is up to date\n{RUST} is up to date\n")),
        "{text}"
    );
}

// problems

#[test]
fn a_missing_role_and_everything_pointing_at_it_are_reported() {
    let mut json = committed();
    json["colors"].as_object_mut().unwrap().remove("card");

    let problems = problems(&json);

    assert_has(&problems, "color `card` is missing");
    assert_has(
        &problems,
        "color `popover`: same-as `card`, which does not exist",
    );
    assert_has(
        &problems,
        "contrast: color `card` does not exist or has no value",
    );
}

#[test]
fn same_as_cycles_are_reported() {
    let mut json = committed();
    json["colors"]["muted"] = json!({ "same-as": "secondary", "use": "x" });
    json["colors"]["white"] = json!({ "same-as": "white", "use": "x" });

    let problems = problems(&json);

    assert_has(&problems, "color `muted`: same-as goes round in a circle");
    assert_has(
        &problems,
        "color `secondary`: same-as goes round in a circle",
    );
    assert_has(&problems, "color `white`: same-as goes round in a circle");
}

#[test]
fn malformed_values_and_names_are_reported() {
    let mut json = committed();
    json["colors"]["primary"]["dark"] = json!("#FF91");
    json["colors"]["Primary Two"] = json!({ "light": "#000000", "dark": "#000000", "use": "x" });

    let problems = problems(&json);

    assert_has(
        &problems,
        "color `primary` (dark): `#FF91` is neither #RRGGBB nor oklch(L C H)",
    );
    assert_has(
        &problems,
        "color `Primary Two`: a name is lowercase words of letters and digits joined by '-'",
    );
}

#[test]
fn names_that_are_not_plain_words_are_problems() {
    for name in [
        "", "1st", "-a", "a-", "a--b", "a_b", "a.b", "a b", "a;b", "ａ", "a\nb",
    ] {
        let mut json = committed();
        json["colors"][name] = json!({ "light": "#000000", "dark": "#000000", "use": "x" });
        json["type"][name] = json["type"]["body"].clone();
        json["radius"][name] = json!(4);

        let problems = problems(&json);

        for part in ["color", "type", "radius"] {
            assert_has(
                &problems,
                &format!(
                    "{part} `{name}`: a name is lowercase words of letters and digits joined by '-'"
                ),
            );
        }
    }
    for name in ["a", "a1", "chart-1", "x-2y-z"] {
        let mut json = committed();
        json["colors"][name] = json!({ "light": "#000000", "dark": "#000000", "use": "x" });
        assert!(check_json(&json).is_ok(), "{name}");
    }
}

#[test]
fn text_written_into_the_made_files_is_plain() {
    // A line break in a description would end the Rust doc comment it is
    // written into; a quote or ';' in a font name would end its CSS string.
    for usage in [
        "",
        "two\nlines",
        "cr\rhere",
        "tab\there",
        "nul\u{0}",
        "bell\u{7}",
        "del\u{7f}",
    ] {
        let mut json = committed();
        json["colors"]["primary"]["use"] = json!(usage);

        let problems = problems(&json);

        assert_has(
            &problems,
            "color `primary`: `use` must be one line of printable text",
        );
    }
    for font in [
        "", "In\"ter", "Inter;", "Inter\\", "a\nb", "Inter'", "Inter*/",
    ] {
        let mut json = committed();
        json["fonts"]["sans"] = json!(font);

        let problems = problems(&json);

        assert_has(
            &problems,
            "font `sans`: a family name is letters, digits, spaces and '-'",
        );
    }
    let mut json = committed();
    json["fonts"]["mono"] = json!("Fira Code-2");
    json["colors"]["primary"]["use"] = json!("Primary: buttons, links (focus) — é ✓");
    assert!(check_json(&json).is_ok());
}

#[test]
fn pairs_below_their_minimum_are_reported_but_decorative_ones_never() {
    let mut json = committed();
    json["colors"]["muted-foreground"]["light"] = json!("#AAAAAA");
    json["colors"]["ring"]["dark"] = json!("#1F2024");
    json["colors"]["border"]["light"] = json!("#FFFFFF");

    let problems = problems(&json);

    assert_has(
        &problems,
        "contrast: `muted-foreground` on `card` (light) is 2.32:1, below the text minimum of 4.50:1",
    );
    assert_has(
        &problems,
        "contrast: `ring` on `card` (dark) is 1.00:1, below the UI minimum of 3.00:1",
    );
    assert!(
        !problems.iter().any(|p| p.contains("`border`")),
        "{problems:#?}"
    );
}

#[test]
fn contrast_and_the_terminal_need_srgb_and_known_roles() {
    let mut json = committed();
    json["contrast"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "text": "chart-1", "on": ["nowhere"], "kind": "text" }));
    json["terminal"]["chart-2"] = json!("green");
    json["terminal"]["unknown"] = json!("red");

    let problems = problems(&json);

    assert_has(
        &problems,
        "contrast: color `chart-1` (light) must be #RRGGBB",
    );
    assert_has(
        &problems,
        "contrast: color `nowhere` does not exist or has no value",
    );
    assert_has(
        &problems,
        "terminal: color `chart-2` (dark) must be #RRGGBB",
    );
    assert_has(
        &problems,
        "terminal: color `unknown` does not exist or has no value",
    );
}

#[test]
fn type_styles_are_checked() {
    let mut json = committed();
    json["type"].as_object_mut().unwrap().remove("label");
    json["type"]["body"]["line-height"] = json!(12);
    json["type"]["title"]["weight"] = json!(450);
    json["type"]["mono"]["size"] = json!(0);
    json["type"]["section"]["weight"] = json!(1000);

    let problems = problems(&json);

    assert_has(&problems, "type `label` is missing");
    assert_has(&problems, "type `body`: line-height is below the size");
    assert_has(
        &problems,
        "type `title`: weight must be 100, 200, ... 900, not 450",
    );
    assert_has(
        &problems,
        "type `section`: weight must be 100, 200, ... 900, not 1000",
    );
    assert_has(&problems, "type `mono`: size must be above 0");
}

#[test]
fn the_spacing_scale_is_checked() {
    for (scale, expected) in [
        (json!([]), "spacing: the scale is empty"),
        (json!([0, 4]), "spacing: steps must be above 0"),
        (
            json!([4, 8, 8]),
            "spacing: the scale must grow step by step",
        ),
        (
            json!([4, 12, 8]),
            "spacing: the scale must grow step by step",
        ),
        (
            json!([4, 8, 10]),
            "spacing: every step must be a multiple of 4",
        ),
    ] {
        let mut json = committed();
        json["spacing"] = scale;
        assert_has(&problems(&json), expected);
    }
}

#[test]
fn radii_are_checked() {
    let mut json = committed();
    json["radius"].as_object_mut().unwrap().remove("panel");
    json["radius"]["badge"] = json!(0);

    let problems = problems(&json);

    assert_has(&problems, "radius `panel` is missing");
    assert_has(&problems, "radius `badge` must be above 0");
}

#[test]
fn unknown_fields_and_values_are_refused_when_reading() {
    for change in [
        json!({ "extra": true }),
        json!({ "terminal": { "primary": "orange" } }),
        json!({ "contrast": [{ "text": "ring", "on": ["card"], "kind": "large-text" }] }),
        json!({ "colors": { "primary": { "light": "#000000", "use": "x" } } }),
        json!({ "colors": { "primary": { "same-as": "ring", "light": "#000000", "use": "x" } } }),
        json!({ "type": { "body": { "font": "serif", "weight": 400, "size": 14, "use": "x" } } }),
    ] {
        let mut json = committed();
        for (key, value) in change.as_object().unwrap() {
            if json[key].is_object() && value.is_object() {
                for (inner, v) in value.as_object().unwrap() {
                    json[key][inner] = v.clone();
                }
            } else {
                json[key] = value.clone();
            }
        }
        assert!(serde_json::from_value::<Source>(json).is_err(), "{change}");
    }
}

// rendering

#[test]
fn the_css_has_both_themes_and_the_tailwind_theme() {
    let css = render::css(&tokens());

    for line in [
        ":root {\n  --radius: 8px;\n  --accent: #EEF0F4;",
        "  --primary: #FF9100;\n",
        "  --chart-1: oklch(0.646 0.222 41.116);\n",
        "  --card-foreground: #1F2024;\n",
        "\n.dark {\n  --accent: #292B31;",
        "  --chart-1: oklch(0.488 0.243 264.376);\n",
        "  --card-foreground: #F4F5F8;\n",
        "\n@theme inline {\n  --color-accent: var(--accent);",
        "  --color-status-online: var(--status-online);\n",
        "  --font-sans: \"Inter\", ui-sans-serif, system-ui, sans-serif;\n",
        "  --font-mono: \"IBM Plex Mono\", ui-monospace, monospace;\n",
        "  --text-title: 32px;\n  --text-title--line-height: 40px;\n  --text-title--font-weight: 600;\n",
        "  --text-label: 14px;\n  --text-label--font-weight: 600;\n",
        "  --spacing: 4px;\n",
        "  --radius-badge: 999px;\n  --radius-card: 12px;\n  --radius-control: 8px;\n  --radius-panel: 16px;\n}\n",
    ] {
        assert!(css.contains(line), "{line:?} not in\n{css}");
    }
    // `.dark` repeats every role, and --radius is set once.
    assert_eq!(css.matches("  --primary: ").count(), 2);
    assert_eq!(css.matches("--radius: ").count(), 1);
}

#[test]
fn the_rust_module_has_the_dark_values_and_their_fallbacks() {
    let rust = render::rust(&tokens());

    for item in [
        "pub const PRIMARY: Color = Color {\n    rgb: [0xFF, 0x91, 0x00],\n    ansi: Ansi::BrightYellow,\n};",
        "pub const MUTED_FOREGROUND: Color = Color {\n    rgb: [0xB3, 0xBA, 0xC8],\n    ansi: Ansi::BrightBlack,\n};",
        "pub const STATUS_ONLINE: Color = Color {\n    rgb: [0x86, 0xE3, 0xAC],\n    ansi: Ansi::Green,\n};",
        "pub const STATUS_INFO: Color = Color {\n    rgb: [0xA5, 0xC9, 0xFF],\n    ansi: Ansi::Blue,\n};",
        "    /// Bright black (grey).\n    BrightBlack,\n",
    ] {
        assert!(rust.contains(item), "{item:?} not in\n{rust}");
    }
    assert_eq!(rust.matches("pub const ").count(), 6);
}

// the command

/// A workspace with the committed token file, and nothing made yet.
fn workspace(json: &Json) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("design")).unwrap();
    fs::write(dir.path().join(SOURCE), json.to_string()).unwrap();
    dir
}

fn run(args: &[&str], root: &Path) -> (Result<Outcome, Error>, String) {
    let mut out = Vec::new();
    let result = command(args, root, &mut out);
    (result, String::from_utf8(out).unwrap())
}

#[test]
fn writing_makes_both_files_then_they_are_current() {
    let dir = workspace(&committed());

    let (first, written) = run(&[], dir.path());
    let (second, current) = run(&["--check"], dir.path());

    assert!(matches!(first, Ok(Outcome::Passed)), "{written}");
    assert!(
        written.ends_with(&format!("wrote {CSS}\nwrote {RUST}\n")),
        "{written}"
    );
    assert!(
        written.starts_with("foreground              on background  light  15.19:1  text\n"),
        "{written}"
    );
    assert!(matches!(second, Ok(Outcome::Passed)), "{current}");
    assert_eq!(
        fs::read_to_string(dir.path().join(CSS)).unwrap(),
        fs::read_to_string(repo().join(CSS)).unwrap()
    );
}

#[test]
fn a_changed_token_makes_the_check_fail_until_written() {
    let dir = workspace(&committed());
    run(&[], dir.path()).0.unwrap();
    let mut json = committed();
    json["colors"]["ring"]["light"] = json!("#8A3E00");
    fs::write(dir.path().join(SOURCE), json.to_string()).unwrap();

    let (checked, text) = run(&["--check"], dir.path());

    assert!(matches!(checked, Ok(Outcome::Failed)), "{text}");
    assert!(
        text.contains(&format!("{CSS} is out of date; run `cargo xtask tokens`\n")),
        "{text}"
    );
    assert!(text.contains(&format!("{RUST} is up to date\n")), "{text}");
}

#[test]
fn problems_fail_the_command_and_nothing_is_written() {
    let mut json = committed();
    json["colors"]["primary"]["light"] = json!("orange");
    let dir = workspace(&json);

    let (result, text) = run(&[], dir.path());

    assert!(matches!(result, Ok(Outcome::Failed)), "{text}");
    assert_eq!(
        text,
        "design/tokens.json: color `primary` (light): `orange` is neither #RRGGBB nor oklch(L C H)\n\
         design/tokens.json: contrast: color `primary` does not exist or has no value\n\
         design/tokens.json: terminal: color `primary` does not exist or has no value\n\
         3 problems in design/tokens.json\n"
    );
    assert!(!dir.path().join(CSS).exists());
}

#[test]
fn usage_and_reading_errors_are_errors() {
    let dir = workspace(&committed());
    assert!(matches!(
        run(&["--write"], dir.path()).0,
        Err(Error::Usage(_))
    ));
    assert!(matches!(
        run(&["--check", "x"], dir.path()).0,
        Err(Error::Usage(_))
    ));

    let empty = tempfile::tempdir().unwrap();
    assert!(matches!(run(&[], empty.path()).0, Err(Error::Io { .. })));

    fs::write(dir.path().join(SOURCE), "{").unwrap();
    assert!(matches!(run(&[], dir.path()).0, Err(Error::Json(_))));
}

#[test]
fn unreadable_and_unwritable_targets_are_errors() {
    use std::os::unix::fs::PermissionsExt;

    // A folder where a made file should be: it cannot be read as text.
    let dir = workspace(&committed());
    fs::create_dir_all(dir.path().join(CSS)).unwrap();
    let (result, _) = run(&["--check"], dir.path());
    assert!(
        matches!(&result, Err(Error::Io { context, .. }) if context == &format!("reading {CSS}")),
        "{result:?}"
    );

    // A read-only folder where a made file goes.
    let dir = workspace(&committed());
    let styles = dir.path().join("web/src/lib/styles");
    fs::create_dir_all(&styles).unwrap();
    fs::set_permissions(&styles, fs::Permissions::from_mode(0o500)).unwrap();
    let (result, _) = run(&[], dir.path());
    fs::set_permissions(&styles, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        matches!(&result, Err(Error::Io { context, .. }) if context == &format!("writing {CSS}")),
        "{result:?}"
    );

    // A file where a made file's folder should be: reading it fails first.
    let dir = workspace(&committed());
    fs::write(dir.path().join("web"), "").unwrap();
    let (result, _) = run(&[], dir.path());
    assert!(
        matches!(&result, Err(Error::Io { context, .. }) if context == &format!("reading {CSS}")),
        "{result:?}"
    );

    // A read-only folder above the missing folder of a made file.
    let dir = workspace(&committed());
    let lib = dir.path().join("web/src/lib");
    fs::create_dir_all(&lib).unwrap();
    fs::set_permissions(&lib, fs::Permissions::from_mode(0o500)).unwrap();
    let (result, _) = run(&[], dir.path());
    fs::set_permissions(&lib, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        matches!(&result, Err(Error::Io { context, .. }) if context == &format!("creating the folder of {CSS}")),
        "{result:?}"
    );
}

#[test]
fn a_closed_output_is_an_error() {
    struct Closed;
    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let dir = workspace(&committed());

    let result = command(&["--check"], dir.path(), &mut Closed);

    assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");
}
