//! Resource limits for an app: memory and CPU.
//!
//! Both are written as in `rakitra.toml` and mean what systemd means by
//! them: memory is a whole number followed by `K`, `M` or `G`, in powers of
//! 1024 (`256M`), and CPU is a whole percentage of one core (`50%`, or
//! `200%` for two). Nothing else is read: no decimals, no `MB`, no lowercase
//! unit, no space, so a limit has one spelling and is never misread.

use std::fmt;
use std::str::FromStr;

use crate::text::{DecimalError, decimal};

const KIB: u64 = 1 << 10;
const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// Why a string is not a valid memory size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseMemorySizeError {
    /// Not a whole number followed by `K`, `M` or `G`.
    #[error("memory size must be a whole number followed by K, M or G, like 256M")]
    Malformed,
    /// A whole number without a unit.
    #[error("memory size needs a unit: K, M or G, like 256M")]
    MissingUnit,
    /// Below 16 MiB or above 1 TiB.
    #[error("memory size must be between 16M and 1024G")]
    OutOfRange,
    /// A byte count that is not a whole number of KiB.
    #[error("memory size must be a whole number of KiB")]
    NotWholeKib,
}

/// A memory limit from 16 MiB to 1 TiB, a whole number of KiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemorySize(u64);

impl MemorySize {
    /// The smallest limit: 16 MiB.
    pub const MIN: Self = Self(16 * MIB);
    /// The largest limit: 1 TiB.
    pub const MAX: Self = Self(1024 * GIB);
    /// The most a download of a container image may use, as much as a
    /// build (ADR 0012, ADR 0045).
    pub const IMAGE_PULL: Self = Self(GIB);

    /// The size in bytes.
    #[must_use]
    pub const fn bytes(self) -> u64 {
        self.0
    }
}

impl FromStr for MemorySize {
    type Err = ParseMemorySizeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (digits, unit) = if let Some(digits) = text.strip_suffix('K') {
            (digits, KIB)
        } else if let Some(digits) = text.strip_suffix('M') {
            (digits, MIB)
        } else if let Some(digits) = text.strip_suffix('G') {
            (digits, GIB)
        } else if decimal(text).is_ok() {
            return Err(ParseMemorySizeError::MissingUnit);
        } else {
            return Err(ParseMemorySizeError::Malformed);
        };
        let number = decimal(digits).map_err(|error| match error {
            DecimalError::Malformed => ParseMemorySizeError::Malformed,
            DecimalError::TooLarge => ParseMemorySizeError::OutOfRange,
        })?;
        let bytes = number
            .checked_mul(unit)
            .ok_or(ParseMemorySizeError::OutOfRange)?;
        Self::try_from(bytes)
    }
}

impl TryFrom<u64> for MemorySize {
    type Error = ParseMemorySizeError;

    /// Checks a size given in bytes, as the database stores it.
    fn try_from(bytes: u64) -> Result<Self, Self::Error> {
        if !(Self::MIN.0..=Self::MAX.0).contains(&bytes) {
            Err(ParseMemorySizeError::OutOfRange)
        } else if bytes.is_multiple_of(KIB) {
            Ok(Self(bytes))
        } else {
            Err(ParseMemorySizeError::NotWholeKib)
        }
    }
}

impl From<MemorySize> for u64 {
    fn from(size: MemorySize) -> Self {
        size.0
    }
}

impl fmt::Display for MemorySize {
    /// Writes the size in the largest unit that holds it exactly, so
    /// `1024M` is written `1G`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_multiple_of(GIB) {
            write!(f, "{}G", self.0 / GIB)
        } else if self.0.is_multiple_of(MIB) {
            write!(f, "{}M", self.0 / MIB)
        } else {
            write!(f, "{}K", self.0 / KIB)
        }
    }
}

impl serde::Serialize for MemorySize {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for MemorySize {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::text::deserialize(deserializer, "a memory size like 256M")
    }
}

/// Why a string is not a valid CPU quota.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseCpuQuotaError {
    /// Not a whole number followed by `%`.
    #[error("cpu quota must be a whole percentage, like 50%")]
    Malformed,
    /// A whole number without `%`.
    #[error("cpu quota needs a % sign, like 50%")]
    MissingPercent,
    /// Below 1% or above 10000%.
    #[error("cpu quota must be between 1% and 10000%")]
    OutOfRange,
}

/// A CPU limit in percent of one core, from 1% to 10000% (100 cores).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CpuQuota(u16);

impl CpuQuota {
    /// The smallest quota: 1% of one core.
    pub const MIN: Self = Self(1);
    /// The largest quota: 100 cores.
    pub const MAX: Self = Self(10_000);

    /// The quota in percent of one core.
    #[must_use]
    pub const fn percent(self) -> u16 {
        self.0
    }
}

impl FromStr for CpuQuota {
    type Err = ParseCpuQuotaError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let Some(digits) = text.strip_suffix('%') else {
            return Err(if decimal(text).is_ok() {
                ParseCpuQuotaError::MissingPercent
            } else {
                ParseCpuQuotaError::Malformed
            });
        };
        let number = decimal(digits).map_err(|error| match error {
            DecimalError::Malformed => ParseCpuQuotaError::Malformed,
            DecimalError::TooLarge => ParseCpuQuotaError::OutOfRange,
        })?;
        let percent = u16::try_from(number).map_err(|_| ParseCpuQuotaError::OutOfRange)?;
        Self::try_from(percent)
    }
}

impl TryFrom<u16> for CpuQuota {
    type Error = ParseCpuQuotaError;

    /// Checks a quota given in percent, as the database stores it.
    fn try_from(percent: u16) -> Result<Self, Self::Error> {
        if (Self::MIN.0..=Self::MAX.0).contains(&percent) {
            Ok(Self(percent))
        } else {
            Err(ParseCpuQuotaError::OutOfRange)
        }
    }
}

impl From<CpuQuota> for u16 {
    fn from(quota: CpuQuota) -> Self {
        quota.0
    }
}

impl fmt::Display for CpuQuota {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}%", self.0)
    }
}

impl serde::Serialize for CpuQuota {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for CpuQuota {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::text::deserialize(deserializer, "a cpu quota like 50%")
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn memory(text: &str) -> Result<MemorySize, ParseMemorySizeError> {
        text.parse()
    }

    fn cpu(text: &str) -> Result<CpuQuota, ParseCpuQuotaError> {
        text.parse()
    }

    #[test]
    fn memory_reads_k_m_and_g_in_powers_of_1024() {
        let cases = [
            ("16M", 16 << 20, "16M"),
            ("256M", 256 << 20, "256M"),
            ("16384K", 16 << 20, "16M"),
            ("16385K", 16_385 << 10, "16385K"),
            ("1536M", 1536 << 20, "1536M"),
            ("1024M", 1 << 30, "1G"),
            ("2G", 2 << 30, "2G"),
            ("1024G", 1 << 40, "1024G"),
            ("1073741824K", 1 << 40, "1024G"),
        ];
        for (text, bytes, canonical) in cases {
            let size = memory(text).unwrap();
            assert_eq!(size.bytes(), bytes, "{text}");
            assert_eq!(size.to_string(), canonical, "{text}");
            assert_eq!(memory(canonical), Ok(size));
        }
        assert_eq!(MemorySize::MIN.bytes(), 16 << 20);
        assert_eq!(MemorySize::MAX.bytes(), 1 << 40);
    }

    #[test]
    fn memory_is_checked_at_its_limits_and_one_step_past_them() {
        assert_eq!(memory("16M"), Ok(MemorySize::MIN));
        assert_eq!(memory("16383K"), Err(ParseMemorySizeError::OutOfRange));
        assert_eq!(memory("15M"), Err(ParseMemorySizeError::OutOfRange));
        assert_eq!(memory("0K"), Err(ParseMemorySizeError::OutOfRange));
        assert_eq!(memory("0G"), Err(ParseMemorySizeError::OutOfRange));
        assert_eq!(memory("1024G"), Ok(MemorySize::MAX));
        assert_eq!(memory("1073741825K"), Err(ParseMemorySizeError::OutOfRange));
        assert_eq!(memory("1025G"), Err(ParseMemorySizeError::OutOfRange));
        // The number fits a u64, the bytes do not.
        assert_eq!(
            memory("18446744073709551615G"),
            Err(ParseMemorySizeError::OutOfRange)
        );
        assert_eq!(
            memory("99999999999999999999999M"),
            Err(ParseMemorySizeError::OutOfRange)
        );
    }

    #[test]
    fn memory_refuses_every_other_spelling() {
        let malformed = [
            "",
            "M",
            "256MB",
            "256mb",
            "256m",
            "256Mi",
            "256MiB",
            "0.5G",
            "256 M",
            " 256M",
            "256M ",
            "+256M",
            "-256M",
            "0256M",
            "2.5e2M",
            "0x100M",
            "256T",
            "256B",
            "256k",
            "256g",
            "256M\0",
            "２５６M",
            "256\u{200b}M",
            "256Ｍ",
            "MM",
            "256KM",
        ];
        for text in malformed {
            assert_eq!(
                memory(text),
                Err(ParseMemorySizeError::Malformed),
                "{text:?}"
            );
        }
        for text in ["256", "0", "1073741824"] {
            assert_eq!(
                memory(text),
                Err(ParseMemorySizeError::MissingUnit),
                "{text:?}"
            );
        }
        for sample in rakitra_testkit::strategy::WEIRD {
            assert!(memory(sample).is_err(), "{sample:?}");
        }
    }

    #[test]
    fn cpu_reads_whole_percentages() {
        for (text, percent) in [
            ("1%", 1),
            ("50%", 50),
            ("100%", 100),
            ("250%", 250),
            ("10000%", 10_000),
        ] {
            let quota = cpu(text).unwrap();
            assert_eq!(quota.percent(), percent);
            assert_eq!(quota.to_string(), text);
        }
        assert_eq!(CpuQuota::MIN.percent(), 1);
        assert_eq!(CpuQuota::MAX.percent(), 10_000);
    }

    #[test]
    fn cpu_is_checked_at_its_limits_and_one_past_them() {
        let cases = [
            ("0%", ParseCpuQuotaError::OutOfRange),
            ("10001%", ParseCpuQuotaError::OutOfRange),
            ("65536%", ParseCpuQuotaError::OutOfRange),
            ("99999999999999999999%", ParseCpuQuotaError::OutOfRange),
        ];
        for (text, error) in cases {
            assert_eq!(cpu(text), Err(error), "{text:?}");
        }
    }

    #[test]
    fn cpu_refuses_every_other_spelling() {
        let malformed = [
            "", "%", "50 %", " 50%", "50%%", "+50%", "-50%", "050%", "0.5%", "50.0%", "1e2%",
            "half", "50%\n", "５０%", "50٪",
        ];
        for text in malformed {
            assert_eq!(cpu(text), Err(ParseCpuQuotaError::Malformed), "{text:?}");
        }
        for text in ["50", "0", "100"] {
            assert_eq!(
                cpu(text),
                Err(ParseCpuQuotaError::MissingPercent),
                "{text:?}"
            );
        }
        for sample in rakitra_testkit::strategy::WEIRD {
            assert!(cpu(sample).is_err(), "{sample:?}");
        }
    }

    #[test]
    fn memory_from_bytes_takes_whole_kib_in_range() {
        let cases = [
            (16 << 20, Ok(16 << 20)),
            ((16 << 20) + 1024, Ok((16 << 20) + 1024)),
            (1 << 40, Ok(1 << 40)),
            ((16 << 20) - 1024, Err(ParseMemorySizeError::OutOfRange)),
            ((16 << 20) - 1, Err(ParseMemorySizeError::OutOfRange)),
            ((1 << 40) + 1024, Err(ParseMemorySizeError::OutOfRange)),
            ((1 << 40) + 1, Err(ParseMemorySizeError::OutOfRange)),
            (0, Err(ParseMemorySizeError::OutOfRange)),
            (u64::MAX, Err(ParseMemorySizeError::OutOfRange)),
            ((16 << 20) + 1, Err(ParseMemorySizeError::NotWholeKib)),
            ((16 << 20) + 512, Err(ParseMemorySizeError::NotWholeKib)),
            ((1 << 40) - 1, Err(ParseMemorySizeError::NotWholeKib)),
        ];
        for (bytes, expected) in cases {
            let size = MemorySize::try_from(bytes);
            assert_eq!(size.map(u64::from), expected, "{bytes}");
            if let Ok(size) = size {
                assert_eq!(memory(&size.to_string()), Ok(size));
            }
        }
    }

    #[test]
    fn cpu_from_percent_takes_the_range() {
        let cases = [
            (1, Ok(1)),
            (50, Ok(50)),
            (10_000, Ok(10_000)),
            (0, Err(ParseCpuQuotaError::OutOfRange)),
            (10_001, Err(ParseCpuQuotaError::OutOfRange)),
            (u16::MAX, Err(ParseCpuQuotaError::OutOfRange)),
        ];
        for (percent, expected) in cases {
            assert_eq!(
                CpuQuota::try_from(percent).map(u16::from),
                expected,
                "{percent}"
            );
        }
    }

    #[test]
    fn error_messages_are_lowercase_and_never_echo_input() {
        let memory = [
            ParseMemorySizeError::Malformed,
            ParseMemorySizeError::MissingUnit,
            ParseMemorySizeError::OutOfRange,
            ParseMemorySizeError::NotWholeKib,
        ]
        .map(|error| error.to_string());
        assert_eq!(
            memory,
            [
                "memory size must be a whole number followed by K, M or G, like 256M",
                "memory size needs a unit: K, M or G, like 256M",
                "memory size must be between 16M and 1024G",
                "memory size must be a whole number of KiB",
            ]
        );
        let cpu = [
            ParseCpuQuotaError::Malformed,
            ParseCpuQuotaError::MissingPercent,
            ParseCpuQuotaError::OutOfRange,
        ]
        .map(|error| error.to_string());
        assert_eq!(
            cpu,
            [
                "cpu quota must be a whole percentage, like 50%",
                "cpu quota needs a % sign, like 50%",
                "cpu quota must be between 1% and 10000%",
            ]
        );
    }

    #[test]
    fn serde_uses_the_canonical_text() {
        let size = memory("1024M").unwrap();
        assert_eq!(serde_json::to_string(&size).unwrap(), "\"1G\"");
        assert_eq!(
            serde_json::from_str::<MemorySize>("\"1024M\"").unwrap(),
            size
        );
        let error = serde_json::from_str::<MemorySize>("\"512\"").unwrap_err();
        assert_eq!(
            error.to_string(),
            "memory size needs a unit: K, M or G, like 256M at line 1 column 5"
        );
        let error = serde_json::from_str::<MemorySize>("536870912").unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid type: integer `536870912`, expected a memory size like 256M at line 1 column 9"
        );

        let quota = cpu("50%").unwrap();
        assert_eq!(serde_json::to_string(&quota).unwrap(), "\"50%\"");
        assert_eq!(serde_json::from_str::<CpuQuota>("\"50%\"").unwrap(), quota);
        let error = serde_json::from_str::<CpuQuota>("50").unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid type: integer `50`, expected a cpu quota like 50% at line 1 column 2"
        );
    }

    proptest! {
        #[test]
        fn every_size_in_range_reads_back_from_its_text(kib in (16_u64 << 10)..=(1 << 30), unit in 0..3_u8) {
            // Some sizes in KiB, some rounded to whole MiB or GiB.
            let bytes = match unit {
                0 => kib << 10,
                1 => (kib >> 10).max(16) << 20,
                _ => (kib >> 20).max(1) << 30,
            };
            let text = match unit {
                0 => format!("{kib}K"),
                1 => format!("{}M", bytes >> 20),
                _ => format!("{}G", bytes >> 30),
            };
            let size = memory(&text).unwrap();
            prop_assert_eq!(size.bytes(), bytes);
            prop_assert_eq!(memory(&size.to_string()), Ok(size));
        }

        #[test]
        fn accepted_memory_text_is_whole_units_in_range(text in "[0-9]{0,12}[KMGkmgB ]{0,2}|\\PC{0,10}") {
            if let Ok(size) = memory(&text) {
                prop_assert!((16 << 20..=1 << 40).contains(&size.bytes()));
                prop_assert_eq!(size.bytes() % 1024, 0);
                prop_assert_eq!(memory(&size.to_string()), Ok(size));
            }
        }

        #[test]
        fn every_quota_in_range_reads_back(percent in 1_u16..=10_000) {
            let quota = cpu(&format!("{percent}%")).unwrap();
            prop_assert_eq!(quota.percent(), percent);
            prop_assert_eq!(cpu(&quota.to_string()), Ok(quota));
        }

        #[test]
        fn accepted_cpu_text_is_canonical(text in "[0-9]{0,6}%?|\\PC{0,8}") {
            if let Ok(quota) = cpu(&text) {
                prop_assert_eq!(quota.to_string(), text);
            }
        }
    }
}
