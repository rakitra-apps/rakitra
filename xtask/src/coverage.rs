//! Coverage gate: every crate, and the workspace as a whole, must reach the
//! minimum line, region, function and branch coverage
//! (docs/dev/testing.md#coverage). Branches are counted only by
//! `cargo llvm-cov --branch`, which needs a nightly compiler; without it the
//! report has none, and the branch column reads `n/a`.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use serde::Deserialize;

use crate::Outcome;
use crate::error::Error;

/// Default minimum coverage, in percent.
pub(crate) const DEFAULT_MIN: u8 = 95;

/// The metrics a report holds, as `--only` names them.
const METRICS: [&str; 4] = ["lines", "regions", "functions", "branches"];

/// How many of a kind of thing exist and how many ran under test.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub(crate) struct Counts {
    count: u64,
    covered: u64,
}

/// Line, region, function and branch counts for one crate or for the
/// workspace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub(crate) struct Totals {
    lines: Counts,
    regions: Counts,
    functions: Counts,
    /// Missing from reports older than llvm-cov's branch support.
    #[serde(default)]
    branches: Counts,
}

#[derive(Deserialize)]
struct Export {
    data: Vec<Data>,
}

#[derive(Deserialize)]
struct Data {
    files: Vec<FileEntry>,
}

#[derive(Deserialize)]
struct FileEntry {
    filename: String,
    summary: Totals,
}

/// Runs `coverage <llvm-cov.json> [--min <percent>] [--only <metric>]`.
/// `--only` checks one metric; the table still shows them all.
pub(crate) fn command(args: &[&str], root: &Path, out: &mut dyn Write) -> Result<Outcome, Error> {
    let (path, min, only) = parse_args(args)?;
    let json = std::fs::read_to_string(path)
        .map_err(|e| Error::io(format!("reading coverage report {path}"), e))?;
    let crates = per_crate(&json, root)?;
    let (text, outcome) = render(&crates, min, only);
    out.write_all(text.as_bytes())
        .map_err(|e| Error::io("writing output", e))?;
    Ok(outcome)
}

fn parse_args<'a>(args: &[&'a str]) -> Result<(&'a str, u8, Option<&'static str>), Error> {
    let (path, min, only) = match args {
        [path] => (*path, None, None),
        [path, "--min", min] => (*path, Some(*min), None),
        [path, "--only", only] => (*path, None, Some(*only)),
        [path, "--min", min, "--only", only] => (*path, Some(*min), Some(*only)),
        _ => {
            return Err(Error::Usage(
                "coverage needs <llvm-cov.json> [--min <percent>] [--only <metric>]".into(),
            ));
        }
    };
    let min = match min.map(str::parse::<u8>) {
        None => DEFAULT_MIN,
        Some(Ok(min @ 1..=100)) => min,
        Some(_) => {
            return Err(Error::Usage(format!(
                "--min must be a whole number from 1 to 100, got `{}`",
                min.unwrap_or_default()
            )));
        }
    };
    let only = match only {
        None => None,
        Some(name) => Some(
            METRICS
                .into_iter()
                .find(|metric| *metric == name)
                .ok_or_else(|| {
                    Error::Usage(format!(
                        "--only must be one of {}, got `{name}`",
                        METRICS.join(", ")
                    ))
                })?,
        ),
    };
    Ok((path, min, only))
}

/// Sums the per-file counts of an llvm-cov JSON export into one entry per crate.
///
/// # Errors
///
/// [`Error::Json`] if the report is not llvm-cov JSON, and
/// [`Error::OutsideWorkspace`] if it names a file that belongs to no crate,
/// so a misconfigured run cannot silently skip code.
pub(crate) fn per_crate(json: &str, root: &Path) -> Result<BTreeMap<String, Totals>, Error> {
    let export: Export = serde_json::from_str(json)?;
    let mut crates = BTreeMap::<String, Totals>::new();
    for file in export.data.into_iter().flat_map(|d| d.files) {
        let path = Path::new(&file.filename);
        let name = crate_of(path, root).ok_or_else(|| Error::OutsideWorkspace(path.to_owned()))?;
        crates.entry(name).or_default().add(file.summary);
    }
    Ok(crates)
}

/// Names the crate a source file belongs to: `crates/<name>`, `bins/<name>`, `tools/<name>`,
/// or the top-level directory (`xtask`).
pub(crate) fn crate_of(file: &Path, root: &Path) -> Option<String> {
    let mut parts = file
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|c| c.as_os_str().to_str());
    let top = parts.next()??;
    let next = parts.next()??;
    // `next` must not be the file itself: a crate is a directory.
    parts.next()?;
    Some(if matches!(top, "crates" | "bins" | "tools") {
        format!("{top}/{next}")
    } else {
        top.to_owned()
    })
}

/// Formats coverage with two truncated decimals, or `n/a` when nothing exists.
pub(crate) fn percent(c: Counts) -> String {
    let Some(basis_points) = u128::from(c.covered)
        .saturating_mul(10_000)
        .checked_div(u128::from(c.count))
    else {
        return "n/a".to_owned();
    };
    format!("{}.{:02}", basis_points / 100, basis_points % 100)
}

/// Whether `c` reaches `min` percent; nothing to cover counts as reached.
pub(crate) fn meets(c: Counts, min: u8) -> bool {
    u128::from(c.covered).saturating_mul(100) >= u128::from(min).saturating_mul(u128::from(c.count))
}

impl Counts {
    fn add(&mut self, other: Self) {
        self.count = self.count.saturating_add(other.count);
        self.covered = self.covered.saturating_add(other.covered);
    }
}

impl Totals {
    fn add(&mut self, other: Self) {
        self.lines.add(other.lines);
        self.regions.add(other.regions);
        self.functions.add(other.functions);
        self.branches.add(other.branches);
    }

    fn metrics(self) -> [(&'static str, Counts); 4] {
        [
            ("lines", self.lines),
            ("regions", self.regions),
            ("functions", self.functions),
            ("branches", self.branches),
        ]
    }
}

/// Renders the coverage table and any failures. The outcome is `Failed` when
/// a crate or the total is below `min` in a checked metric (every one, or
/// only `only`), or when the report lists no files.
fn render(crates: &BTreeMap<String, Totals>, min: u8, only: Option<&str>) -> (String, Outcome) {
    if crates.is_empty() {
        return (
            "FAIL coverage report lists no workspace files\n".to_owned(),
            Outcome::Failed,
        );
    }
    let mut total = Totals::default();
    for totals in crates.values() {
        total.add(*totals);
    }
    let rows = crates
        .iter()
        .map(|(name, t)| (name.as_str(), *t))
        .chain([("total", total)]);

    let mut lines = vec![row("crate", METRICS.map(str::to_owned))];
    let mut failures = Vec::new();
    for (name, totals) in rows {
        lines.push(row(name, totals.metrics().map(|(_, c)| percent(c))));
        failures.extend(
            totals
                .metrics()
                .into_iter()
                .filter(|(metric, c)| only.is_none_or(|only| only == *metric) && !meets(*c, min))
                .map(|(metric, c)| format!("FAIL {name}: {metric} {} % < {min} %", percent(c))),
        );
    }
    let outcome = if failures.is_empty() {
        lines.push(match only {
            None => format!("coverage ok (minimum {min} %)"),
            Some(metric) => format!("coverage ok (minimum {min} %, {metric} only)"),
        });
        Outcome::Passed
    } else {
        lines.append(&mut failures);
        Outcome::Failed
    };
    (lines.join("\n") + "\n", outcome)
}

fn row(name: &str, [lines, regions, functions, branches]: [String; 4]) -> String {
    format!("{name:<36}{lines:>9}  {regions:>9}  {functions:>9}  {branches:>9}")
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn counts(count: u64, covered: u64) -> Counts {
        Counts { count, covered }
    }

    fn file(name: &str, lines: (u64, u64), regions: (u64, u64), functions: (u64, u64)) -> String {
        file_with_branches(name, lines, regions, functions, (0, 0))
    }

    /// A file as `cargo llvm-cov --branch` reports it. Without `--branch`
    /// the branch counts are zero.
    fn file_with_branches(
        name: &str,
        lines: (u64, u64),
        regions: (u64, u64),
        functions: (u64, u64),
        branches: (u64, u64),
    ) -> String {
        format!(
            r#"{{"filename":"{name}","summary":{{
                "branches":{{"count":{},"covered":{},"notcovered":0,"percent":0}},
                "lines":{{"count":{},"covered":{},"percent":0}},
                "regions":{{"count":{},"covered":{},"notcovered":0,"percent":0}},
                "functions":{{"count":{},"covered":{},"percent":0}},
                "instantiations":{{"count":0,"covered":0,"percent":0}}}}}}"#,
            branches.0,
            branches.1,
            lines.0,
            lines.1,
            regions.0,
            regions.1,
            functions.0,
            functions.1
        )
    }

    fn report(files: &[String]) -> String {
        format!(
            r#"{{"type":"llvm.coverage.json.export","version":"2.0.1",
                "data":[{{"files":[{}],"totals":{{}}}}]}}"#,
            files.join(",")
        )
    }

    fn run_command(args: &[&str], root: &Path) -> (Result<Outcome, Error>, String) {
        let mut out = Vec::new();
        let result = command(args, root, &mut out);
        (result, String::from_utf8(out).unwrap())
    }

    // crate_of

    #[test]
    fn crate_of_crates_dir_uses_two_components() {
        let root = Path::new("/repo");
        assert_eq!(
            crate_of(Path::new("/repo/crates/rakitra-ipc/src/frame.rs"), root).as_deref(),
            Some("crates/rakitra-ipc")
        );
    }

    #[test]
    fn crate_of_bins_dir_uses_two_components() {
        let root = Path::new("/repo");
        assert_eq!(
            crate_of(Path::new("/repo/bins/rakitrad/src/main.rs"), root).as_deref(),
            Some("bins/rakitrad")
        );
    }

    #[test]
    fn crate_of_tools_dir_uses_two_components() {
        let root = Path::new("/repo");
        assert_eq!(
            crate_of(Path::new("/repo/tools/budget/src/lib.rs"), root).as_deref(),
            Some("tools/budget")
        );
    }

    #[test]
    fn crate_of_top_level_crate_uses_one_component() {
        let root = Path::new("/repo");
        assert_eq!(
            crate_of(Path::new("/repo/xtask/src/lib.rs"), root).as_deref(),
            Some("xtask")
        );
    }

    #[test]
    fn crate_of_file_outside_root_is_none() {
        assert_eq!(
            crate_of(
                Path::new("/rustc/abc/library/core/src/lib.rs"),
                Path::new("/repo")
            ),
            None
        );
    }

    #[test]
    fn crate_of_file_directly_in_root_is_none() {
        assert_eq!(
            crate_of(Path::new("/repo/build.rs"), Path::new("/repo")),
            None
        );
    }

    #[test]
    fn crate_of_crates_dir_without_crate_name_is_none() {
        assert_eq!(
            crate_of(Path::new("/repo/crates/lib.rs"), Path::new("/repo")),
            None
        );
    }

    #[test]
    fn crate_of_sibling_with_root_as_prefix_is_none() {
        assert_eq!(
            crate_of(Path::new("/repo2/xtask/src/lib.rs"), Path::new("/repo")),
            None
        );
    }

    // percent

    #[test]
    fn percent_full_is_one_hundred() {
        assert_eq!(percent(counts(7, 7)), "100.00");
    }

    #[test]
    fn percent_truncates_to_two_decimals() {
        assert_eq!(percent(counts(3, 2)), "66.66");
    }

    #[test]
    fn percent_pads_fraction_with_zero() {
        assert_eq!(percent(counts(100, 5)), "5.00");
        assert_eq!(percent(counts(1000, 951)), "95.10");
        assert_eq!(percent(counts(10000, 9501)), "95.01");
    }

    #[test]
    fn percent_none_covered_is_zero() {
        assert_eq!(percent(counts(4, 0)), "0.00");
    }

    #[test]
    fn percent_nothing_to_cover_is_not_applicable() {
        assert_eq!(percent(counts(0, 0)), "n/a");
    }

    #[test]
    fn percent_huge_counts_do_not_overflow() {
        assert_eq!(percent(counts(u64::MAX, u64::MAX)), "100.00");
    }

    // meets

    #[test]
    fn meets_exactly_at_threshold_passes() {
        assert!(meets(counts(100, 95), 95));
    }

    #[test]
    fn meets_just_below_threshold_fails() {
        assert!(!meets(counts(1000, 949), 95));
    }

    #[test]
    fn meets_nothing_to_cover_passes() {
        assert!(meets(counts(0, 0), 95));
    }

    #[test]
    fn meets_huge_counts_do_not_overflow() {
        assert!(meets(counts(u64::MAX, u64::MAX), 100));
        assert!(!meets(counts(u64::MAX, u64::MAX - 1), 100));
    }

    // per_crate

    #[test]
    fn per_crate_sums_files_of_the_same_crate() {
        let json = report(&[
            file("/repo/xtask/src/a.rs", (10, 9), (20, 18), (2, 2)),
            file("/repo/xtask/src/b.rs", (5, 5), (4, 3), (1, 0)),
            file("/repo/crates/core/src/lib.rs", (3, 3), (3, 3), (1, 1)),
        ]);

        let crates = per_crate(&json, Path::new("/repo")).unwrap();

        assert_eq!(crates.len(), 2);
        assert_eq!(
            crates["xtask"],
            Totals {
                lines: counts(15, 14),
                regions: counts(24, 21),
                functions: counts(3, 2),
                branches: counts(0, 0)
            }
        );
        assert_eq!(
            crates["crates/core"],
            Totals {
                lines: counts(3, 3),
                regions: counts(3, 3),
                functions: counts(1, 1),
                branches: counts(0, 0)
            }
        );
    }

    #[test]
    fn per_crate_file_outside_workspace_is_error() {
        let json = report(&[file("/rustc/x/lib.rs", (1, 1), (1, 1), (1, 1))]);

        let err = per_crate(&json, Path::new("/repo")).unwrap_err();

        assert!(matches!(err, Error::OutsideWorkspace(p) if p == Path::new("/rustc/x/lib.rs")));
    }

    #[test]
    fn per_crate_invalid_json_is_error() {
        assert!(matches!(
            per_crate("{", Path::new("/repo")),
            Err(Error::Json(_))
        ));
    }

    #[test]
    fn per_crate_wrong_shape_is_error() {
        assert!(matches!(
            per_crate(r#"{"data":[{}]}"#, Path::new("/repo")),
            Err(Error::Json(_))
        ));
    }

    #[test]
    fn per_crate_empty_report_has_no_crates() {
        assert!(
            per_crate(&report(&[]), Path::new("/repo"))
                .unwrap()
                .is_empty()
        );
    }

    // command

    fn write_report(dir: &Path, files: &[String]) -> String {
        let path = dir.join("cov.json");
        std::fs::write(&path, report(files)).unwrap();
        path.to_str().unwrap().to_owned()
    }

    #[test]
    fn command_all_above_threshold_passes_and_prints_table() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let report_path = write_report(
            root,
            &[
                file(
                    &format!("{}/xtask/src/a.rs", root.display()),
                    (100, 96),
                    (100, 95),
                    (10, 10),
                ),
                file(
                    &format!("{}/crates/c/src/lib.rs", root.display()),
                    (0, 0),
                    (0, 0),
                    (0, 0),
                ),
            ],
        );

        let (result, out) = run_command(&[&report_path], root);

        assert!(matches!(result, Ok(Outcome::Passed)));
        assert_eq!(
            out,
            "crate                                   lines    regions  functions   branches\n\
             crates/c                                  n/a        n/a        n/a        n/a\n\
             xtask                                   96.00      95.00     100.00        n/a\n\
             total                                   96.00      95.00     100.00        n/a\n\
             coverage ok (minimum 95 %)\n"
        );
    }

    #[test]
    fn command_crate_below_threshold_fails_and_names_metric() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let report_path = write_report(
            root,
            &[
                file(
                    &format!("{}/xtask/src/a.rs", root.display()),
                    (100, 100),
                    (100, 100),
                    (10, 10),
                ),
                file(
                    &format!("{}/crates/c/src/lib.rs", root.display()),
                    (10, 9),
                    (10, 10),
                    (2, 1),
                ),
            ],
        );

        let (result, out) = run_command(&[&report_path], root);

        assert!(matches!(result, Ok(Outcome::Failed)));
        assert!(
            out.contains("FAIL crates/c: lines 90.00 % < 95 %\n"),
            "{out}"
        );
        assert!(
            out.contains("FAIL crates/c: functions 50.00 % < 95 %\n"),
            "{out}"
        );
        assert!(!out.contains("FAIL crates/c: regions"), "{out}");
        assert!(!out.contains("FAIL xtask"), "{out}");
        // total functions: 11 of 12 = 91.66 %
        assert!(
            out.contains("FAIL total: functions 91.66 % < 95 %\n"),
            "{out}"
        );
        assert!(!out.contains("FAIL total: lines"), "{out}");
        assert!(!out.contains("coverage ok"), "{out}");
    }

    #[test]
    fn command_total_below_threshold_fails_even_if_each_crate_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let report_path = write_report(
            root,
            &[file(
                &format!("{}/xtask/src/a.rs", root.display()),
                (100, 100),
                (100, 94),
                (1, 1),
            )],
        );

        let (result, out) = run_command(&[&report_path], root);

        assert!(matches!(result, Ok(Outcome::Failed)));
        assert!(
            out.contains("FAIL xtask: regions 94.00 % < 95 %\n"),
            "{out}"
        );
        assert!(
            out.contains("FAIL total: regions 94.00 % < 95 %\n"),
            "{out}"
        );
    }

    #[test]
    fn command_branches_below_threshold_fail_per_crate_and_in_total() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let report_path = write_report(
            root,
            &[
                file_with_branches(
                    &format!("{}/xtask/src/a.rs", root.display()),
                    (100, 100),
                    (100, 100),
                    (10, 10),
                    (40, 40),
                ),
                file_with_branches(
                    &format!("{}/crates/c/src/lib.rs", root.display()),
                    (10, 10),
                    (10, 10),
                    (2, 2),
                    (20, 18),
                ),
            ],
        );

        let (result, out) = run_command(&[&report_path], root);

        assert!(matches!(result, Ok(Outcome::Failed)));
        assert!(
            out.contains(
                "crates/c                               100.00     100.00     100.00      90.00\n"
            ),
            "{out}"
        );
        assert!(
            out.contains("FAIL crates/c: branches 90.00 % < 95 %\n"),
            "{out}"
        );
        // total branches: 58 of 60 = 96.66 %
        assert!(
            out.contains(
                "total                                  100.00     100.00     100.00      96.66\n"
            ),
            "{out}"
        );
        assert!(!out.contains("FAIL total"), "{out}");
        assert!(!out.contains("FAIL xtask"), "{out}");
    }

    #[test]
    fn command_report_without_branch_counts_has_nothing_to_check() {
        // A report made without `--branch` from before llvm-cov listed
        // branches at all.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("cov.json");
        std::fs::write(
            &path,
            format!(
                r#"{{"data":[{{"files":[{{"filename":"{}/xtask/src/a.rs","summary":{{
                    "lines":{{"count":1,"covered":1}},"regions":{{"count":1,"covered":1}},
                    "functions":{{"count":1,"covered":1}}}}}}]}}]}}"#,
                root.display()
            ),
        )
        .unwrap();

        let (result, out) = run_command(&[path.to_str().unwrap()], root);

        assert!(matches!(result, Ok(Outcome::Passed)), "{out}");
        assert!(
            out.contains(
                "xtask                                  100.00     100.00     100.00        n/a\n"
            ),
            "{out}"
        );
    }

    #[test]
    fn command_custom_minimum_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let report_path = write_report(
            root,
            &[file(
                &format!("{}/xtask/src/a.rs", root.display()),
                (100, 80),
                (100, 80),
                (1, 1),
            )],
        );

        let (result, out) = run_command(&[&report_path, "--min", "80"], root);

        assert!(matches!(result, Ok(Outcome::Passed)), "{out}");
        assert!(out.ends_with("coverage ok (minimum 80 %)\n"), "{out}");
    }

    #[test]
    fn command_empty_report_fails() {
        let dir = tempfile::tempdir().unwrap();
        let report_path = write_report(dir.path(), &[]);

        let (result, out) = run_command(&[&report_path], dir.path());

        assert!(matches!(result, Ok(Outcome::Failed)));
        assert_eq!(out, "FAIL coverage report lists no workspace files\n");
    }

    #[test]
    fn command_missing_report_file_is_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.json");

        let (result, _) = run_command(&[missing.to_str().unwrap()], dir.path());

        assert!(
            matches!(&result, Err(Error::Io { context, .. }) if context.starts_with("reading coverage report ")),
            "{result:?}"
        );
    }

    #[test]
    fn command_usage_errors() {
        let root = Path::new("/repo");
        for args in [
            &[][..],
            &["a.json", "--min"][..],
            &["a.json", "--min", "0"][..],
            &["a.json", "--min", "101"][..],
            &["a.json", "--min", "-5"][..],
            &["a.json", "--min", "9x"][..],
            &["a.json", "--max", "90"][..],
            &["a.json", "--min", "90", "extra"][..],
            &["a.json", "--only"][..],
            &["a.json", "--only", "statements"][..],
            &["a.json", "--only", "Branches"][..],
            &["a.json", "--only", "branches", "--min", "90"][..],
            &["a.json", "--min", "90", "--only", "branches", "extra"][..],
        ] {
            let (result, _) = run_command(args, root);
            assert!(
                matches!(result, Err(Error::Usage(_))),
                "{args:?} gave {result:?}"
            );
        }
    }

    #[test]
    fn command_broken_output_is_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let report_path = write_report(dir.path(), &[]);

        let result = command(
            &[&report_path],
            dir.path(),
            &mut crate::test_support::BrokenPipe,
        );

        assert!(matches!(&result, Err(Error::Io { context, .. }) if context == "writing output"));
    }

    #[test]
    fn command_only_checks_the_named_metric_but_shows_them_all() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let report_path = write_report(
            root,
            &[file_with_branches(
                &format!("{}/xtask/src/a.rs", root.display()),
                (100, 80),
                (100, 90),
                (10, 5),
                (20, 19),
            )],
        );

        let (result, out) = run_command(&[&report_path, "--only", "branches"], root);

        assert!(matches!(result, Ok(Outcome::Passed)), "{out}");
        assert!(
            out.contains(
                "xtask                                   80.00      90.00      50.00      95.00\n"
            ),
            "{out}"
        );
        assert!(!out.contains("FAIL"), "{out}");
        assert!(
            out.ends_with("coverage ok (minimum 95 %, branches only)\n"),
            "{out}"
        );

        for (metric, low) in [
            ("lines", "80.00"),
            ("regions", "90.00"),
            ("functions", "50.00"),
        ] {
            let (result, out) = run_command(&[&report_path, "--only", metric], root);
            assert!(matches!(result, Ok(Outcome::Failed)), "{metric}: {out}");
            assert!(
                out.contains(&format!("FAIL xtask: {metric} {low} % < 95 %\n")),
                "{metric}: {out}"
            );
            assert_eq!(out.matches("FAIL xtask").count(), 1, "{metric}: {out}");
        }

        let (result, out) =
            run_command(&[&report_path, "--min", "50", "--only", "functions"], root);
        assert!(matches!(result, Ok(Outcome::Passed)), "{out}");
        assert!(
            out.ends_with("coverage ok (minimum 50 %, functions only)\n"),
            "{out}"
        );
    }

    #[test]
    fn command_minimum_bounds_are_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let report_path = write_report(
            root,
            &[file(
                &format!("{}/xtask/src/a.rs", root.display()),
                (1, 1),
                (1, 1),
                (1, 1),
            )],
        );

        for min in ["1", "100"] {
            let (result, _) = run_command(&[&report_path, "--min", min], root);
            assert!(matches!(result, Ok(Outcome::Passed)), "--min {min}");
        }
    }
}
