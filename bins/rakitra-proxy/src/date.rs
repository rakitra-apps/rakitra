//! The date of an HTTP header (`Last-Modified`), as `Sun, 06 Nov 1994
//! 08:15:32 GMT` (RFC 9110, IMF-fixdate).

const DAY: u64 = 86_400;
const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `seconds` after the Unix epoch as an HTTP date.
pub(crate) fn http_date(seconds: u64) -> String {
    // At most `u64::MAX / DAY`, which `i64` holds, so nothing here comes
    // near wrapping.
    let days = i64::try_from(seconds / DAY).unwrap_or_default();
    let (year, month, day) = civil(days);
    // 1970-01-01 was a Thursday.
    let weekday = usize::try_from(days.wrapping_add(4).rem_euclid(7)).unwrap_or(0);
    let of_day = seconds % DAY;
    format!(
        "{}, {day:02} {} {year:04} {:02}:{:02}:{:02} GMT",
        DAYS.get(weekday).copied().unwrap_or_default(),
        MONTHS
            .get(usize::try_from(month.wrapping_sub(1)).unwrap_or(0))
            .copied()
            .unwrap_or_default(),
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
    )
}

/// The proleptic Gregorian date `days` after 1970-01-01 (Howard Hinnant's
/// `civil_from_days`).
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
    fn dates_are_written_as_the_rfc_has_them() {
        for (seconds, text) in [
            (0, "Thu, 01 Jan 1970 00:00:00 GMT"),
            (784_887_332, "Tue, 15 Nov 1994 08:15:32 GMT"),
            (951_782_400, "Tue, 29 Feb 2000 00:00:00 GMT"),
            (1_709_164_799, "Wed, 28 Feb 2024 23:59:59 GMT"),
            (1_709_251_200, "Fri, 01 Mar 2024 00:00:00 GMT"),
            (1_709_164_800, "Thu, 29 Feb 2024 00:00:00 GMT"),
            (1_735_689_599, "Tue, 31 Dec 2024 23:59:59 GMT"),
            (1_735_689_600, "Wed, 01 Jan 2025 00:00:00 GMT"),
            (1_782_864_000, "Wed, 01 Jul 2026 00:00:00 GMT"),
            (4_102_444_800, "Fri, 01 Jan 2100 00:00:00 GMT"),
            (253_402_300_799, "Fri, 31 Dec 9999 23:59:59 GMT"),
        ] {
            assert_eq!(http_date(seconds), text, "{seconds}");
        }
    }

    #[test]
    fn a_date_far_beyond_use_does_not_panic() {
        assert!(http_date(u64::MAX).ends_with("GMT"));
    }
}
