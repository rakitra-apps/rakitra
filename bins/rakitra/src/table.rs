//! Tables and times for people ([ADR 0016]).
//!
//! - A table is a header row and rows of cells, each column as wide as
//!   its widest cell (at most 256 characters), two spaces apart, and no spaces at the end of a
//!   line. Width is counted in characters.
//! - Every cell is passed through [`sanitize`], so text from the server
//!   cannot steer the terminal; nor can it break the table, since newlines
//!   and tabs are replaced too.
//! - Times are UTC, to the minute: `2026-12-16 10:46`.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#output-dan-exit-code

use crate::sanitize;

/// The widest a column is padded to. A longer cell is printed whole but
/// does not widen the others, so one huge cell in an answer cannot make the
/// table many times the size of the answer.
const PADDED_WIDTH: usize = 256;

/// Columns of text under a header.
#[derive(Debug)]
pub(crate) struct Table {
    rows: Vec<Vec<String>>,
}

impl Table {
    /// A table with `header` as its first row.
    pub(crate) fn new(header: &[&str]) -> Self {
        Self {
            rows: vec![header.iter().map(|cell| sanitize(cell)).collect()],
        }
    }

    /// Adds a row; a row shorter than the header leaves its last columns
    /// empty.
    pub(crate) fn row<I, S>(&mut self, cells: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.rows.push(
            cells
                .into_iter()
                .map(|cell| sanitize(cell.as_ref()))
                .collect(),
        );
    }

    /// The table as lines of text.
    pub(crate) fn render(&self) -> String {
        let columns = self.rows.iter().map(Vec::len).max().unwrap_or_default();
        let widths: Vec<usize> = (0..columns)
            .map(|column| {
                self.rows
                    .iter()
                    .filter_map(|row| row.get(column))
                    .map(|cell| cell.chars().count())
                    .max()
                    .unwrap_or_default()
                    .min(PADDED_WIDTH)
            })
            .collect();
        let mut text = String::new();
        for row in &self.rows {
            let mut line = String::new();
            for (column, width) in widths.iter().enumerate() {
                let cell = row.get(column).map_or("", String::as_str);
                if column > 0 {
                    line.push_str("  ");
                }
                line.push_str(cell);
                let pad = width.saturating_sub(cell.chars().count());
                line.extend(std::iter::repeat_n(' ', pad));
            }
            text.push_str(line.trim_end());
            text.push('\n');
        }
        text
    }
}

/// `bytes` in the largest unit that keeps it readable.
pub(crate) fn bytes(bytes: u64) -> String {
    const UNITS: [(u64, &str); 3] = [(1 << 30, "G"), (1 << 20, "M"), (1 << 10, "K")];
    for (size, unit) in UNITS {
        if bytes >= size {
            let tenths = bytes.saturating_mul(10).checked_div(size).unwrap_or(0);
            return format!("{}.{}{unit}", tenths / 10, tenths % 10);
        }
    }
    format!("{bytes}B")
}

/// Milliseconds in a day.
const DAY_MS: i64 = 86_400_000;

/// `unix_ms` as a UTC time to the minute, such as `2026-12-16 10:46`.
pub(crate) fn utc(unix_ms: i64) -> String {
    let days = unix_ms.div_euclid(DAY_MS);
    let minutes = unix_ms.rem_euclid(DAY_MS) / 60_000;
    let (year, month, day) = civil(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        minutes / 60,
        minutes % 60
    )
}

/// `unix_ms` as a UTC time to the second, such as `2026-12-16 10:46:30`.
pub(crate) fn utc_seconds(unix_ms: i64) -> String {
    let seconds = unix_ms.rem_euclid(DAY_MS) / 1000 % 60;
    format!("{}:{seconds:02}", utc(unix_ms))
}

/// The proleptic Gregorian date `days` after 1970-01-01 (Howard Hinnant's
/// `civil_from_days`). `days` is at most `i64::MAX / DAY_MS` either way,
/// so none of the arithmetic comes near wrapping.
const fn civil(days: i64) -> (i64, i64, i64) {
    let z = days.wrapping_add(719_468);
    let era = z.div_euclid(146_097);
    // 0..146_097: the day of the 400-year era.
    let doe = z.rem_euclid(146_097);
    let yoe = doe
        .wrapping_sub(doe / 1460)
        .wrapping_add(doe / 36_524)
        .wrapping_sub(doe / 146_096)
        / 365;
    let doy = doe.wrapping_sub(
        yoe.wrapping_mul(365)
            .wrapping_add(yoe / 4)
            .wrapping_sub(yoe / 100),
    );
    // March is month 0.
    let mp = doy.wrapping_mul(5).wrapping_add(2) / 153;
    let day = doy
        .wrapping_sub(mp.wrapping_mul(153).wrapping_add(2) / 5)
        .wrapping_add(1);
    let month = if mp < 10 {
        mp.wrapping_add(3)
    } else {
        mp.wrapping_sub(9)
    };
    let year = yoe
        .wrapping_add(era.wrapping_mul(400))
        .wrapping_add(if month <= 2 { 1 } else { 0 });
    (year, month, day)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn columns_are_as_wide_as_their_widest_cell() {
        let mut table = Table::new(&["NAME", "PROJECT"]);
        table.row(["web", "shop"]);
        table.row(["checkout-api", "s"]);

        assert_eq!(
            table.render(),
            "NAME          PROJECT\nweb           shop\ncheckout-api  s\n"
        );
    }

    #[test]
    fn a_table_without_rows_is_its_header() {
        assert_eq!(Table::new(&["NAME", "CREATED"]).render(), "NAME  CREATED\n");
    }

    #[test]
    fn lines_have_no_trailing_spaces_and_short_rows_are_padded() {
        let mut table = Table::new(&["A", "B", "C"]);
        table.row(["long-cell", ""]);
        table.row(["x"]);

        assert_eq!(table.render(), "A          B  C\nlong-cell\nx\n");
    }

    #[test]
    fn width_counts_characters_not_bytes() {
        let mut table = Table::new(&["N", "X"]);
        table.row(["café", "1"]);
        table.row(["ab", "2"]);

        assert_eq!(table.render(), "N     X\ncafé  1\nab    2\n");
    }

    #[test]
    fn cells_cannot_steer_the_terminal_or_break_the_table() {
        let mut table = Table::new(&["NAME", "X"]);
        table.row(["a\u{1b}[2J\nb\tc\u{202e}", "1"]);

        let text = table.render();

        assert_eq!(text.lines().count(), 2, "{text:?}");
        assert!(!text.contains('\u{1b}') && !text.contains('\t'), "{text:?}");
        assert!(!text.contains('\u{202e}'), "{text:?}");
        assert!(
            text.ends_with("a\u{fffd}[2J\u{fffd}b\u{fffd}c\u{fffd}  1\n"),
            "{text:?}"
        );
    }

    #[test]
    fn times_are_utc_to_the_minute() {
        assert_eq!(utc(0), "1970-01-01 00:00");
        assert_eq!(utc(59_999), "1970-01-01 00:00");
        assert_eq!(utc(60_000), "1970-01-01 00:01");
        assert_eq!(utc(DAY_MS - 1), "1970-01-01 23:59");
        // 2026-12-17 10:46:30 UTC.
        assert_eq!(utc(1_797_504_390_000), "2026-12-17 10:46");
    }

    #[test]
    fn leap_days_and_year_ends_fall_where_they_should() {
        // 2000-02-29 00:00 (a leap day of a year divisible by 400).
        assert_eq!(utc(951_782_400_000), "2000-02-29 00:00");
        // 2100-03-01 00:00 (2100 is not a leap year).
        assert_eq!(utc(4_107_542_400_000), "2100-03-01 00:00");
        // 2024-12-31 23:59 and the next minute.
        assert_eq!(utc(1_735_689_540_000), "2024-12-31 23:59");
        assert_eq!(utc(1_735_689_600_000), "2025-01-01 00:00");
    }

    #[test]
    fn times_before_1970_count_back() {
        assert_eq!(utc(-1), "1969-12-31 23:59");
        assert_eq!(utc(-DAY_MS), "1969-12-31 00:00");
        // 1900-03-01 00:00 (1900 is not a leap year).
        assert_eq!(utc(-2_203_891_200_000), "1900-03-01 00:00");
    }

    #[test]
    fn a_cell_past_the_padded_width_does_not_widen_the_column() {
        let long = "a".repeat(PADDED_WIDTH + 100);
        let mut table = Table::new(&["X", "Y"]);
        table.row([long.as_str(), "1"]);
        table.row(["b", "2"]);

        let text = table.render();

        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[1], format!("{long}  1"));
        assert_eq!(lines[2], format!("b{}2", " ".repeat(PADDED_WIDTH + 1)));
    }

    #[test]
    fn the_extremes_of_the_range_do_not_overflow() {
        assert!(
            utc(i64::MAX).starts_with("292278994-08-17"),
            "{}",
            utc(i64::MAX)
        );
        assert!(utc(i64::MIN).ends_with("-05-16 16:47"), "{}", utc(i64::MIN));
    }

    #[test]
    fn times_to_the_second_add_the_seconds_to_the_minute() {
        assert_eq!(utc_seconds(0), "1970-01-01 00:00:00");
        assert_eq!(utc_seconds(999), "1970-01-01 00:00:00");
        assert_eq!(utc_seconds(1_000), "1970-01-01 00:00:01");
        assert_eq!(utc_seconds(59_999), "1970-01-01 00:00:59");
        assert_eq!(utc_seconds(60_000), "1970-01-01 00:01:00");
        assert_eq!(utc_seconds(1_797_504_390_000), "2026-12-17 10:46:30");
        assert_eq!(utc_seconds(-1), "1969-12-31 23:59:59");
        assert_eq!(utc_seconds(-1_001), "1969-12-31 23:59:58");
        assert!(
            utc_seconds(i64::MAX).ends_with(":55"),
            "{}",
            utc_seconds(i64::MAX)
        );
    }
}
