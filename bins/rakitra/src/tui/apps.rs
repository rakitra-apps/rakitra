//! The app list: each app with its status, CPU and RAM. The list comes at
//! once; what each app uses is asked one app at a time, so keys stay
//! responsive on a slow connection.

use std::collections::HashMap;

use rakitra_api::{AppListing, AppUsageInfo, DeploymentInfo, DeploymentState};

use super::screen::{AppRef, Content, Item, Row, Tone};

pub(super) const HEADER: &[&str] = &[
    "NAME",
    "PROJECT/ENVIRONMENT",
    "RUNTIME",
    "STATUS",
    "CPU",
    "MEMORY",
    "LAST DEPLOY",
];

/// What is known about one app besides its listing.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Stats {
    pub(super) usage: Option<AppUsageInfo>,
    /// CPU used between the last two readings, in percent of one core.
    pub(super) cpu_percent: Option<u64>,
    pub(super) last: Option<DeploymentState>,
}

impl Stats {
    /// Takes a new reading, working out the CPU share since the last one.
    pub(super) fn read(&mut self, usage: AppUsageInfo) {
        self.cpu_percent = self.usage.and_then(|before| cpu_percent(&before, &usage));
        self.usage = Some(usage);
    }

    pub(super) fn deployed(&mut self, newest: Option<&DeploymentInfo>) {
        self.last = newest.map(|deployment| deployment.state);
    }
}

/// The share of one core used between two readings, in percent. `None`
/// when time did not move forward or the counter went back (a restart).
pub(super) fn cpu_percent(before: &AppUsageInfo, now: &AppUsageInfo) -> Option<u64> {
    let millis = u64::try_from(
        now.sampled_at_unix_ms
            .checked_sub(before.sampled_at_unix_ms)?,
    )
    .ok()?;
    let used = now.cpu_usec.checked_sub(before.cpu_usec)?;
    // used µs / (millis × 1000 µs) × 100 = used / (millis × 10).
    used.checked_div(millis.checked_mul(10)?)
}

/// `bytes` in the largest unit that keeps it readable.
pub(super) fn bytes(bytes: u64) -> String {
    const UNITS: [(u64, &str); 3] = [(1 << 30, "G"), (1 << 20, "M"), (1 << 10, "K")];
    for (size, unit) in UNITS {
        if bytes >= size {
            let tenths = bytes.saturating_mul(10).checked_div(size).unwrap_or(0);
            return format!("{}.{}{unit}", tenths / 10, tenths % 10);
        }
    }
    format!("{bytes}B")
}

/// The word and tone of a deployment state.
pub(super) const fn state_word(state: DeploymentState) -> (&'static str, Tone) {
    match state {
        DeploymentState::Queued => ("queued", Tone::Info),
        DeploymentState::Building => ("building", Tone::Info),
        DeploymentState::Starting => ("starting", Tone::Info),
        DeploymentState::Switching => ("switching", Tone::Info),
        DeploymentState::Live => ("live", Tone::Good),
        DeploymentState::Failed => ("failed", Tone::Bad),
        _ => ("unknown", Tone::Muted),
    }
}

fn row(app: &AppListing, stats: Option<&Stats>) -> Row {
    let dash = || ("-".to_owned(), Tone::Muted);
    let usage = stats.and_then(|stats| stats.usage);
    let running = match usage {
        None => ("…".to_owned(), Tone::Muted),
        Some(usage) if !usage.measured => ("unknown".to_owned(), Tone::Muted),
        Some(usage) if usage.instances > 0 => ("running".to_owned(), Tone::Good),
        Some(_) => ("stopped".to_owned(), Tone::Warn),
    };
    let measured = usage.filter(|usage| usage.measured && usage.instances > 0);
    let cpu = measured
        .and(stats.and_then(|stats| stats.cpu_percent))
        .map_or_else(dash, |percent| (format!("{percent}%"), Tone::Plain));
    let memory = measured.map_or_else(dash, |usage| (bytes(usage.memory_bytes), Tone::Plain));
    let last = stats
        .and_then(|stats| stats.last)
        .map_or_else(dash, |state| {
            let (word, tone) = state_word(state);
            (word.to_owned(), tone)
        });
    Row {
        cells: vec![
            (app.name.clone(), Tone::Plain),
            (
                format!("{}/{}", app.project_name, app.environment_name),
                Tone::Muted,
            ),
            (app.runtime.clone(), Tone::Muted),
            running,
            cpu,
            memory,
            last,
        ],
        item: Item::App(AppRef::from(app)),
    }
}

pub(super) fn content(apps: &[AppListing], stats: &HashMap<String, Stats>) -> Content {
    let lines = if apps.is_empty() {
        vec![(
            "No apps yet. Create one with: rakitra app create".to_owned(),
            Tone::Muted,
        )]
    } else {
        Vec::new()
    };
    Content {
        lines,
        header: HEADER,
        rows: apps
            .iter()
            .map(|app| row(app, stats.get(&app.id)))
            .collect(),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn usage(instances: u32, cpu_usec: u64, at: i64) -> AppUsageInfo {
        AppUsageInfo {
            measured: true,
            instances,
            memory_bytes: 3 << 20,
            cpu_usec,
            sampled_at_unix_ms: at,
        }
    }

    fn app() -> AppListing {
        AppListing {
            id: "0190b0e0-0000-7000-8000-000000000001".to_owned(),
            name: "web".to_owned(),
            project_id: "p".to_owned(),
            project_name: "shop".to_owned(),
            environment_id: "e".to_owned(),
            environment_name: "production".to_owned(),
            runtime: "native".to_owned(),
        }
    }

    fn words(row: &Row) -> Vec<&str> {
        row.cells.iter().map(|(text, _)| text.as_str()).collect()
    }

    #[test]
    fn cpu_is_the_share_of_one_core_between_readings() {
        let before = usage(1, 0, 1_000);
        assert_eq!(cpu_percent(&before, &usage(1, 500_000, 2_000)), Some(50));
        assert_eq!(cpu_percent(&before, &usage(1, 2_000_000, 2_000)), Some(200));
    }

    #[test]
    fn a_counter_that_went_back_or_a_clock_that_stood_gives_no_share() {
        let before = usage(1, 1_000, 1_000);
        assert_eq!(cpu_percent(&before, &usage(1, 0, 2_000)), None);
        assert_eq!(cpu_percent(&before, &usage(1, 2_000, 1_000)), None);
        assert_eq!(cpu_percent(&before, &usage(1, 2_000, 500)), None);
    }

    #[test]
    fn bytes_are_shown_in_the_largest_unit() {
        assert_eq!(bytes(0), "0B");
        assert_eq!(bytes(1023), "1023B");
        assert_eq!(bytes(1024), "1.0K");
        assert_eq!(bytes(3 << 29), "1.5G");
        assert!(bytes(u64::MAX).ends_with('G'));
    }

    #[test]
    fn an_app_not_yet_measured_shows_no_numbers() {
        let row = row(&app(), None);
        assert_eq!(
            words(&row),
            ["web", "shop/production", "native", "…", "-", "-", "-"]
        );
    }

    #[test]
    fn a_stopped_app_has_a_word_and_no_numbers() {
        let mut stats = Stats::default();
        stats.read(usage(0, 0, 1_000));
        let row = row(&app(), Some(&stats));
        assert_eq!(words(&row)[3..6], ["stopped", "-", "-"]);
    }

    #[test]
    fn a_running_app_shows_memory_and_then_cpu() {
        let mut stats = Stats::default();
        stats.read(usage(1, 0, 1_000));
        assert_eq!(
            words(&row(&app(), Some(&stats)))[3..6],
            ["running", "-", "3.0M"]
        );
        stats.read(usage(1, 100_000, 2_000));
        assert_eq!(words(&row(&app(), Some(&stats)))[4], "10%");
    }

    #[test]
    fn no_apps_says_how_to_make_one() {
        let content = content(&[], &HashMap::new());
        assert_eq!(content.rows.len(), 0);
        assert!(content.lines[0].0.contains("rakitra app create"));
    }
}
