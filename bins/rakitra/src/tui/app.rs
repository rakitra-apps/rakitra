//! The pages of one app: its log, deployments, releases and the build of a
//! deployment.

use std::collections::VecDeque;

use rakitra_api::{
    BuildLogChunk, DeploymentInfo, DeploymentKind, LogEntryInfo, NewDeploymentRequest, ReleaseInfo,
};

use super::act::Action;
use super::apps::state_word;
use super::screen::{AppRef, Content, Item, Page, Row, Tab, Tone};
use crate::call::path;
use crate::table::{utc, utc_seconds};
use rakitra_api::APP_DEPLOYMENTS_PATH;

/// The lines of the app's log that are asked for.
pub(super) const LOG_LINES: u8 = 200;

/// The most lines of a build kept.
const BUILD_KEPT: usize = 2000;

/// The most characters of one line of a build kept.
const BUILD_LINE: usize = 4096;

pub(super) fn logs(entries: &[LogEntryInfo]) -> Content {
    if entries.is_empty() {
        return Content::message("No log lines yet.");
    }
    let lines = entries
        .iter()
        .map(|entry| {
            let millis = i64::try_from(entry.time_unix_us / 1000).unwrap_or(i64::MAX);
            let tone = match entry.priority {
                Some(0..=3) => Tone::Bad,
                Some(4) => Tone::Warn,
                _ => Tone::Plain,
            };
            let text = format!("{} {} {}", utc_seconds(millis), entry.port, entry.message);
            (text, tone)
        })
        .collect();
    Content {
        lines,
        ..Content::default()
    }
}

const fn kind_word(kind: DeploymentKind) -> &'static str {
    match kind {
        DeploymentKind::Rollback => "rollback",
        DeploymentKind::Upload => "upload",
        DeploymentKind::Git => "git",
        DeploymentKind::Image => "image",
        _ => "unknown",
    }
}

pub(super) fn deployments(deployments: &[DeploymentInfo]) -> Content {
    let rows = deployments
        .iter()
        .map(|deployment| {
            let (word, tone) = state_word(deployment.state);
            Row {
                cells: vec![
                    (utc(deployment.created_at_unix_ms), Tone::Plain),
                    (kind_word(deployment.kind).to_owned(), Tone::Muted),
                    (word.to_owned(), tone),
                    (deployment.actor.clone(), Tone::Muted),
                    (deployment.id.clone(), Tone::Muted),
                ],
                item: Item::Deployment(deployment.id.clone()),
            }
        })
        .collect();
    Content {
        lines: Vec::new(),
        header: &["ASKED", "KIND", "STATE", "BY", "ID"],
        rows,
    }
}

pub(super) fn releases(releases: &[ReleaseInfo]) -> Content {
    let rows = releases
        .iter()
        .map(|release| Row {
            cells: vec![
                (utc(release.created_at_unix_ms), Tone::Plain),
                if release.live {
                    ("live".to_owned(), Tone::Good)
                } else {
                    ("kept".to_owned(), Tone::Muted)
                },
                (release.program.clone(), Tone::Muted),
                (release.id.clone(), Tone::Muted),
            ],
            item: Item::Release {
                id: release.id.clone(),
                live: release.live,
            },
        })
        .collect();
    Content {
        lines: Vec::new(),
        header: &["BUILT", "STATE", "PROGRAM", "ID"],
        rows,
    }
}

/// What a build printed so far, read a part at a time.
#[derive(Debug, Default)]
pub(super) struct Build {
    lines: VecDeque<String>,
    /// The last line, until its end comes.
    open: String,
    /// The offset to ask for next.
    pub(super) next: u64,
    /// Nothing more will come.
    pub(super) finished: bool,
}

impl Build {
    pub(super) fn add(&mut self, chunk: &BuildLogChunk) {
        self.next = chunk.next;
        self.finished = chunk.finished && chunk.text.is_empty();
        for character in chunk.text.chars() {
            if character == '\n' {
                if self.lines.len() >= BUILD_KEPT {
                    self.lines.pop_front();
                }
                self.lines.push_back(std::mem::take(&mut self.open));
            } else if character != '\r' && self.open.chars().count() < BUILD_LINE {
                self.open.push(character);
            }
        }
    }

    pub(super) fn content(&self) -> Content {
        let open = Some(&self.open).filter(|open| !open.is_empty());
        let mut lines: Vec<_> = self
            .lines
            .iter()
            .chain(open)
            .map(|line| (line.clone(), Tone::Plain))
            .collect();
        if self.finished {
            let end = if lines.is_empty() {
                "This deployment printed nothing."
            } else {
                "End of the build output."
            };
            lines.push((end.to_owned(), Tone::Muted));
        } else if lines.is_empty() {
            lines.push(("Waiting for output…".to_owned(), Tone::Muted));
        }
        Content {
            lines,
            ..Content::default()
        }
    }
}

/// A new deployment of `app`: from its image, or else from its Git source.
pub(super) fn deploy(app: &AppRef) -> Option<(String, Action)> {
    let request = if app.runtime == "native" {
        NewDeploymentRequest::Git {}
    } else {
        NewDeploymentRequest::Image { image: None }
    };
    let mut action = Action::post(
        path(APP_DEPLOYMENTS_PATH, &app.id).ok()?,
        &request,
        format!("Deployment of {} queued.", app.name),
    )
    .ok()?;
    action.then = Some(Page::App(app.clone(), Tab::Deployments));
    Some((format!("Deploy {}?", app.name), action))
}

/// `app` back on the release `id`.
pub(super) fn rollback(app: &AppRef, id: &str) -> Option<(String, Action)> {
    let request = NewDeploymentRequest::Rollback {
        release_id: id.to_owned(),
    };
    let mut action = Action::post(
        path(APP_DEPLOYMENTS_PATH, &app.id).ok()?,
        &request,
        format!("Rollback of {} queued.", app.name),
    )
    .ok()?;
    action.then = Some(Page::App(app.clone(), Tab::Deployments));
    Some((format!("Roll {} back to release {id}?", app.name), action))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn chunk(text: &str, next: u64, finished: bool) -> BuildLogChunk {
        BuildLogChunk {
            text: text.to_owned(),
            next,
            finished,
        }
    }

    fn app(runtime: &str) -> AppRef {
        AppRef {
            id: "0190b0e0-0000-7000-8000-000000000001".to_owned(),
            name: "web".to_owned(),
            runtime: runtime.to_owned(),
        }
    }

    fn texts(content: &Content) -> Vec<&str> {
        content
            .lines
            .iter()
            .map(|(text, _)| text.as_str())
            .collect()
    }

    #[test]
    fn a_line_split_between_parts_is_put_together() {
        let mut build = Build::default();
        build.add(&chunk("step 1\nste", 10, false));
        assert_eq!(texts(&build.content()), ["step 1", "ste"]);
        build.add(&chunk("p 2\r\n", 15, true));
        assert_eq!(texts(&build.content()), ["step 1", "step 2"]);
        assert!(!build.finished, "a part with text is not the end");
        build.add(&chunk("", 15, true));
        assert!(build.finished);
        assert_eq!(
            texts(&build.content()).last(),
            Some(&"End of the build output.")
        );
    }

    #[test]
    fn a_long_build_keeps_its_end_and_long_lines_are_cut() {
        let mut build = Build::default();
        build.add(&chunk(&"a\n".repeat(BUILD_KEPT + 5), 1, false));
        build.add(&chunk(&"é".repeat(BUILD_LINE + 5), 2, false));
        let content = build.content();
        assert_eq!(content.lines.len(), BUILD_KEPT + 1);
        assert_eq!(content.lines.last().unwrap().0.chars().count(), BUILD_LINE);
    }

    #[test]
    fn a_build_with_no_output_says_so() {
        let mut build = Build::default();
        assert_eq!(texts(&build.content()), ["Waiting for output…"]);
        build.add(&chunk("", 0, true));
        assert_eq!(
            texts(&build.content()),
            ["This deployment printed nothing."]
        );
    }

    #[test]
    fn log_lines_take_their_tone_from_the_priority() {
        let entry = |priority| LogEntryInfo {
            time_unix_us: 1_000_000,
            port: 40000,
            priority,
            message: "m".to_owned(),
        };
        let content = logs(&[entry(Some(3)), entry(Some(4)), entry(None)]);
        let tones: Vec<_> = content.lines.iter().map(|(_, tone)| *tone).collect();
        assert_eq!(tones, [Tone::Bad, Tone::Warn, Tone::Plain]);
        assert!(content.lines[0].0.ends_with(" 40000 m"));
        assert_eq!(logs(&[]), Content::message("No log lines yet."));
    }

    #[test]
    fn a_native_app_deploys_from_git_and_a_container_from_its_image() {
        for (runtime, source) in [("native", "git"), ("container", "image")] {
            let (question, action) = deploy(&app(runtime)).unwrap();
            assert_eq!(question, "Deploy web?");
            let super::super::act::Verb::Post(body) = action.verb else {
                panic!("no body");
            };
            assert_eq!(body["source"], source, "{body}");
        }
    }

    #[test]
    fn an_app_id_that_is_no_uuid_makes_no_path() {
        let mut bad = app("native");
        bad.id = "../users".to_owned();
        assert!(deploy(&bad).is_none());
        assert!(rollback(&bad, "r").is_none());
    }
}
