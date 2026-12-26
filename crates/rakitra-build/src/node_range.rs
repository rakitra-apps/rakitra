//! Node version ranges, as `engines.node` in `package.json` writes them.
//!
//! Only what picks a pinned toolchain is needed: does a release version
//! such as `24.24.0` fall in the range? The grammar is node-semver's: `||`
//! between alternatives, comparators separated by spaces, `A - B`, `~`,
//! `^`, `x`/`*` wildcards and partial versions. A range that names a
//! pre-release, or that this parser does not understand, gives `None`, and
//! the caller falls back to the newest pinned release (ADR 0012).

use crate::toolchain::Version;

/// The longest range read: `engines.node` is a short string.
const MAX_LEN: usize = 256;

/// The most alternatives and comparators read.
const MAX_PARTS: usize = 32;

/// How a comparator compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Lt,
    Le,
    Gt,
    Ge,
}

/// One bound on a version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Comparator {
    op: Op,
    version: Version,
}

impl Comparator {
    fn matches(self, version: Version) -> bool {
        match self.op {
            Op::Lt => version < self.version,
            Op::Le => version <= self.version,
            Op::Gt => version > self.version,
            Op::Ge => version >= self.version,
        }
    }
}

/// A parsed range: any one alternative, each all of its comparators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodeRange(Vec<Vec<Comparator>>);

impl NodeRange {
    /// Parses `text`, or gives `None` for a range this does not read.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        if text.len() > MAX_LEN {
            return None;
        }
        let mut alternatives = Vec::new();
        for alternative in text.split("||") {
            if alternatives.len() == MAX_PARTS {
                return None;
            }
            alternatives.push(alternative_comparators(alternative)?);
        }
        Some(Self(alternatives))
    }

    /// Whether `version` falls in the range.
    pub(crate) fn matches(&self, version: Version) -> bool {
        self.0
            .iter()
            .any(|all| all.iter().all(|comparator| comparator.matches(version)))
    }
}

/// A version with the parts that were written; a missing or wildcard part
/// is `None`, and so is every part after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Partial {
    major: Option<u32>,
    minor: Option<u32>,
    patch: Option<u32>,
}

impl Partial {
    /// The lowest version in it.
    fn floor(self) -> Version {
        Version::new(
            self.major.unwrap_or(0),
            self.minor.unwrap_or(0),
            self.patch.unwrap_or(0),
        )
    }

    /// The first version above it, or `None` for `*` (nothing is above).
    fn ceiling(self) -> Option<Version> {
        match (self.major, self.minor, self.patch) {
            (None, _, _) => None,
            (Some(major), None, _) => Some(Version::new(major.checked_add(1)?, 0, 0)),
            (Some(major), Some(minor), None) => Some(Version::new(major, minor.checked_add(1)?, 0)),
            (Some(major), Some(minor), Some(patch)) => {
                Some(Version::new(major, minor, patch.checked_add(1)?))
            }
        }
    }
}

/// The comparators of one alternative: a hyphen range or a list.
fn alternative_comparators(text: &str) -> Option<Vec<Comparator>> {
    let words: Vec<&str> = text.split_ascii_whitespace().collect();
    if let [from, "-", to] = words.as_slice() {
        let (from, to) = (partial(from)?, partial(to)?);
        let mut all = vec![Comparator {
            op: Op::Ge,
            version: from.floor(),
        }];
        all.extend(below(to)?);
        return Some(all);
    }
    if words.len() > MAX_PARTS {
        return None;
    }
    let mut all = Vec::new();
    let mut pending: Option<&str> = None;
    for word in words {
        // `>= 18`: an operator written apart from its version.
        if matches!(word, ">" | ">=" | "<" | "<=" | "=" | "~" | "^") {
            if pending.is_some() {
                return None;
            }
            pending = Some(word);
            continue;
        }
        let joined;
        let word = match pending.take() {
            Some(op) => {
                joined = format!("{op}{word}");
                joined.as_str()
            }
            None => word,
        };
        all.extend(comparators(word)?);
    }
    if pending.is_some() {
        return None;
    }
    Some(all)
}

/// The comparators that keep a version at or below `partial`.
fn below(partial: Partial) -> Option<Vec<Comparator>> {
    if partial.patch.is_some() {
        return Some(vec![Comparator {
            op: Op::Le,
            version: partial.floor(),
        }]);
    }
    if partial.major.is_none() {
        // `*`: no upper bound.
        return Some(Vec::new());
    }
    Some(vec![Comparator {
        op: Op::Lt,
        version: partial.ceiling()?,
    }])
}

/// The comparators of one word, such as `>=18`, `^20.1` or `22.x`.
fn comparators(word: &str) -> Option<Vec<Comparator>> {
    let (op, rest) = ["<=", ">=", "<", ">", "=", "~", "^"]
        .iter()
        .find_map(|op| word.strip_prefix(op).map(|rest| (*op, rest)))
        .unwrap_or(("", word));
    let partial = partial(rest)?;
    let at_least = |version| Comparator {
        op: Op::Ge,
        version,
    };
    let under = |version| Comparator {
        op: Op::Lt,
        version,
    };
    let floor = partial.floor();
    Some(match op {
        "" | "=" => {
            let mut all = vec![at_least(floor)];
            all.extend(below(partial)?);
            all
        }
        ">=" => vec![at_least(floor)],
        "<=" => below(partial)?,
        ">" => match (partial.major, partial.patch) {
            // `>*`: nothing is above everything.
            (None, _) => vec![under(Version::new(0, 0, 0))],
            (Some(_), Some(_)) => vec![Comparator {
                op: Op::Gt,
                version: floor,
            }],
            (Some(_), None) => vec![at_least(partial.ceiling()?)],
        },
        "<" => vec![under(floor)],
        "~" => {
            let top = match (partial.major, partial.minor) {
                (None, _) => return Some(Vec::new()),
                (Some(major), None) => Version::new(major.checked_add(1)?, 0, 0),
                (Some(major), Some(minor)) => Version::new(major, minor.checked_add(1)?, 0),
            };
            vec![at_least(floor), under(top)]
        }
        // `^`: the leftmost part that is not zero stays fixed.
        _ => {
            let top = match (partial.major, partial.minor, partial.patch) {
                (None, _, _) => return Some(Vec::new()),
                (Some(0), Some(0), Some(patch)) => Version::new(0, 0, patch.checked_add(1)?),
                (Some(0), Some(minor), _) => Version::new(0, minor.checked_add(1)?, 0),
                (Some(major), _, _) => Version::new(major.checked_add(1)?, 0, 0),
            };
            vec![at_least(floor), under(top)]
        }
    })
}

/// A partial version, such as `20`, `v20.1`, `20.x` or `*`.
fn partial(text: &str) -> Option<Partial> {
    let text = text.strip_prefix('v').unwrap_or(text);
    if text.is_empty() {
        return None;
    }
    let mut parts = text.split('.');
    let mut read = || -> Option<Option<u32>> {
        match parts.next() {
            None | Some("x" | "X" | "*") => Some(None),
            Some(digits) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
                digits.parse().ok().map(Some)
            }
            // A pre-release (`-rc.1`), build metadata or anything else.
            Some(_) => None,
        }
    };
    let (major, minor, patch) = (read()?, read()?, read()?);
    if parts.next().is_some() {
        return None;
    }
    // Nothing is fixed after a wildcard: `20.x.5` means `20.x`.
    let minor = major.and(minor);
    let patch = minor.and(patch);
    Some(Partial {
        major,
        minor,
        patch,
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn v(major: u32, minor: u32, patch: u32) -> Version {
        Version::new(major, minor, patch)
    }

    fn matches(range: &str, version: Version) -> bool {
        NodeRange::parse(range).unwrap().matches(version)
    }

    #[test]
    fn the_forms_package_json_uses_match_as_npm_does() {
        let cases = [
            ("*", v(26, 15, 0), true),
            ("", v(22, 0, 0), true),
            ("x", v(1, 2, 3), true),
            ("22", v(22, 24, 0), true),
            ("22", v(24, 0, 0), false),
            ("v22", v(22, 1, 0), true),
            ("22.x", v(22, 24, 0), true),
            ("22.x.9", v(22, 0, 0), true),
            ("22.24", v(22, 24, 9), true),
            ("22.24", v(22, 25, 0), false),
            ("=22.24.0", v(22, 24, 0), true),
            ("22.24.0", v(22, 24, 1), false),
            (">=20", v(26, 0, 0), true),
            (">=20", v(18, 99, 0), false),
            (">= 20", v(20, 0, 0), true),
            (">20", v(20, 9, 9), false),
            (">20", v(21, 0, 0), true),
            (">20.1", v(20, 1, 9), false),
            (">20.1", v(20, 2, 0), true),
            (">20.1.2", v(20, 1, 3), true),
            (">20.1.2", v(20, 1, 2), false),
            (">*", v(0, 0, 0), false),
            ("<22", v(21, 99, 99), true),
            ("<22", v(22, 0, 0), false),
            ("<=22", v(22, 99, 0), true),
            ("<=22", v(23, 0, 0), false),
            ("<=22.1", v(22, 1, 7), true),
            ("<=22.1.7", v(22, 1, 8), false),
            ("<=*", v(99, 0, 0), true),
            ("~22.1.2", v(22, 1, 9), true),
            ("~22.1.2", v(22, 2, 0), false),
            ("~22.1.2", v(22, 1, 1), false),
            ("~22.1", v(22, 1, 0), true),
            ("~22", v(22, 9, 0), true),
            ("~22", v(23, 0, 0), false),
            ("~*", v(5, 0, 0), true),
            ("^22.1.2", v(22, 9, 0), true),
            ("^22.1.2", v(23, 0, 0), false),
            ("^0.2.3", v(0, 2, 9), true),
            ("^0.2.3", v(0, 3, 0), false),
            ("^0.0.3", v(0, 0, 3), true),
            ("^0.0.3", v(0, 0, 4), false),
            ("^0.2", v(0, 2, 5), true),
            ("^0", v(0, 9, 0), true),
            ("^0", v(1, 0, 0), false),
            ("^*", v(7, 0, 0), true),
            ("^ 22", v(22, 3, 0), true),
            ("20 - 22", v(22, 99, 0), true),
            ("20 - 22", v(23, 0, 0), false),
            ("20.1 - 22.4", v(20, 0, 9), false),
            ("20.1 - 22.4", v(22, 4, 9), true),
            ("20.1.0 - 22.4.1", v(22, 4, 2), false),
            ("20 - *", v(99, 0, 0), true),
            (">=18 <21", v(20, 9, 0), true),
            (">=18 <21", v(22, 0, 0), false),
            ("^18 || ^20 || >=22", v(26, 0, 0), true),
            ("^18 || ^20", v(22, 0, 0), false),
            ("^18 || ^20", v(20, 1, 0), true),
        ];
        for (range, version, expected) in cases {
            assert_eq!(matches(range, version), expected, "{range:?} {version}");
        }
    }

    #[test]
    fn ranges_it_cannot_read_give_none() {
        let long = "1".repeat(MAX_LEN + 1);
        let many = vec!["1"; MAX_PARTS + 1].join(" || ");
        let spaced = vec!["1"; MAX_PARTS + 1].join(" ");
        for range in [
            "^22.0.0-rc.1",
            "latest",
            "22.1.2.3",
            ">=",
            ">= >= 18",
            "1..2",
            ".1",
            "v",
            "-1",
            "99999999999",
            long.as_str(),
            many.as_str(),
            spaced.as_str(),
        ] {
            assert_eq!(NodeRange::parse(range), None, "{range:?}");
        }
    }

    #[test]
    fn ceilings_that_would_overflow_are_refused() {
        let max = u32::MAX;
        for range in [
            format!("{max}"),
            format!("1.{max}"),
            format!("~{max}"),
            format!(">{max}"),
            format!("~1.{max}"),
            format!("^0.0.{max}"),
            format!("^0.{max}"),
            format!("^{max}"),
            format!("<={max}"),
        ] {
            assert_eq!(NodeRange::parse(&range), None, "{range:?}");
        }
        assert!(matches(&format!("{max}.1.{max}"), v(max, 1, max)));
        assert!(matches(&format!(">{max}.1.{max}"), v(max, 2, 0)));
    }

    #[test]
    fn the_limits_hold_exactly() {
        let padded = format!("22{}", " ".repeat(MAX_LEN - 2));
        assert!(matches(&padded, v(22, 1, 0)));
        let words = vec![">=1"; MAX_PARTS].join(" ");
        assert!(matches(&words, v(22, 1, 0)));
        let alternatives = vec!["1"; MAX_PARTS].join(" || ");
        assert!(matches(&alternatives, v(1, 2, 3)));
    }

    #[test]
    fn numbers_are_plain_digits_only() {
        for range in ["+5", "^+22", "22.+1", " 2 2.x", "２２"] {
            let parsed = NodeRange::parse(range);
            assert!(parsed.is_none() || range == " 2 2.x", "{range:?}");
        }
    }

    proptest! {
        #[test]
        fn an_exact_version_matches_only_itself(
            a in (0u32..50, 0u32..50, 0u32..50),
            b in (0u32..50, 0u32..50, 0u32..50),
        ) {
            let range = NodeRange::parse(&format!("{}.{}.{}", a.0, a.1, a.2)).unwrap();
            prop_assert_eq!(range.matches(v(b.0, b.1, b.2)), a == b);
        }

        #[test]
        fn caret_never_crosses_the_major(
            major in 1u32..50, minor in 0u32..50, patch in 0u32..50, other in 0u32..50,
        ) {
            let range = NodeRange::parse(&format!("^{major}.{minor}.{patch}")).unwrap();
            prop_assert!(range.matches(v(major, minor, patch)));
            prop_assert_eq!(range.matches(v(other, 99, 99)), other == major);
        }

        #[test]
        fn any_text_parses_without_panicking(text in "\\PC{0,64}") {
            let _ = NodeRange::parse(&text);
        }
    }
}
