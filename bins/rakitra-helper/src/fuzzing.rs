//! Entry points for the fuzz targets in `fuzz/`. Compiled only with the
//! `fuzzing` feature, which no release build has (see lib.rs).

use std::path::PathBuf;

use rakitra_core::{AppName, LogCursor};
use rakitra_ipc::helper::{
    BUILD_TIME_LIMIT, BuildSpec, ContainerUnitSpec, FETCH_TIME_LIMIT, FetchSpec, HelperResponse,
    UnitSpec,
};

use crate::build::{Stage, command};
use crate::containers::Places;
use crate::logs::Journal;
use crate::runner::{Line, Lines, OutputLimits};
use crate::system::Paths;

/// The unit the helper writes for `spec`.
#[must_use]
pub fn render_unit(spec: &UnitSpec) -> String {
    crate::unit::render(spec)
}

/// The unit the helper writes for one instance of a container app under
/// systemd `version`, at the real places.
#[must_use]
pub fn render_container_unit(spec: &ContainerUnitSpec, version: u32) -> String {
    let paths = Paths::system(PathBuf::from("/var/lib/rakitra/env-staging"));
    let places = Places {
        base: paths.app_data.join(spec.app.as_str()).join("containers"),
        run: paths.container_run.join(spec.app.as_str()),
        host_ports: Vec::new(),
    };
    crate::containers::render_instance(spec, &places, version)
}

/// The absolute path of the program `spec` starts.
#[must_use]
pub fn program_path(spec: &UnitSpec) -> String {
    crate::unit::program_path(spec)
}

/// The command lines of every step of `spec`, at the real places: the
/// program, then its arguments.
#[must_use]
pub fn build_commands(spec: &BuildSpec) -> Vec<Vec<String>> {
    let paths = Paths::system(PathBuf::from("/var/lib/rakitra/env-staging"));
    std::iter::once(Stage::Copy)
        .chain(spec.steps.as_slice().iter().map(Stage::Step))
        .map(|stage| {
            let command = command(&paths, spec, stage, BUILD_TIME_LIMIT, 2);
            std::iter::once(command.program.to_owned())
                .chain(
                    command
                        .args
                        .iter()
                        .map(|arg| arg.to_string_lossy().into_owned()),
                )
                .collect()
        })
        .collect()
}

/// The command line of the clone of `spec`, at the real places: the
/// program, then its arguments.
#[must_use]
pub fn fetch_command(spec: &FetchSpec) -> Vec<String> {
    let paths = Paths::system(PathBuf::from("/var/lib/rakitra/env-staging"));
    let command = crate::fetch::command(&paths, spec, FETCH_TIME_LIMIT);
    std::iter::once(command.program.to_owned())
        .chain(
            command
                .args
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned()),
        )
        .collect()
}

/// The answer to a read of `app`'s logs after `after` when journalctl
/// prints `output`, handed over `chunk` bytes at a time and cut into lines
/// of at most `line` bytes, `total` bytes in all.
#[must_use]
pub fn read_journal(
    app: &AppName,
    after: Option<LogCursor>,
    output: &[u8],
    chunk: usize,
    line: usize,
    total: usize,
) -> HelperResponse {
    let mut journal = Journal::new(app, after);
    let mut on_line = |line: Line<'_>| journal.line(line);
    let mut lines = Lines::new(OutputLimits { total, line });
    let fed = output
        .chunks(chunk.max(1))
        .try_for_each(|bytes| lines.feed(bytes, &mut on_line));
    if fed.is_continue() {
        let _ = lines.finish(&mut on_line);
    }
    journal.finish()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_entry_points_are_the_helpers_own() {
        let spec = UnitSpec {
            app: "web".parse().unwrap(),
            port: "20001".parse().unwrap(),
            release: "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d".parse().unwrap(),
            program: rakitra_ipc::helper::Program::Toolchain(
                "node@22.0.0/bin/node".parse().unwrap(),
            ),
            args: Vec::new().try_into().unwrap(),
            memory: None,
            cpu: None,
        };

        assert_eq!(render_unit(&spec), crate::unit::render(&spec));
        let build = BuildSpec {
            app: "web".parse().unwrap(),
            deployment: "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d".parse().unwrap(),
            toolchain: "go@1.27.5".parse().unwrap(),
            steps: vec![rakitra_ipc::helper::BuildStep::NpmCi]
                .try_into()
                .unwrap(),
        };
        let commands = build_commands(&build);
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0][0], "/usr/bin/systemd-run");
        assert_eq!(
            commands[1][commands[1].len() - 2..],
            ["/srv/rakitra/toolchains/go@1.27.5/bin/npm", "ci"]
        );
        let fetch = FetchSpec {
            app: "web".parse().unwrap(),
            deployment: "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d".parse().unwrap(),
            url: "https://example.com/web.git".parse().unwrap(),
            branch: "main".parse().unwrap(),
            auth: None,
        };
        let line = fetch_command(&fetch);
        assert_eq!(line[0], "/usr/bin/systemd-run");
        assert_eq!(
            line[line.len() - 2..],
            [
                "https://example.com/web.git",
                "/var/cache/rakitra-build/web/fetch"
            ]
        );
        assert_eq!(
            program_path(&spec),
            "/srv/rakitra/toolchains/node@22.0.0/bin/node"
        );
    }

    #[test]
    fn the_journal_reads_the_same_in_any_pieces() {
        let app: AppName = "web".parse().unwrap();
        let unit = "rakitra-web--20001.service";
        let output = format!(
            "{}\n{}\n{}",
            r#"{"__CURSOR":"c=1","__REALTIME_TIMESTAMP":"5","_SYSTEMD_UNIT":"@unit@","MESSAGE":"one"}"#,
            r#"{"__CURSOR":"c=2","__REALTIME_TIMESTAMP":"6","_SYSTEMD_UNIT":"@unit@","MESSAGE":"a long line"}"#,
            r#"{"__CURSOR":"c=3","__REALTIME_TIMESTAMP":"7","_SYSTEMD_UNIT":"@unit@","MESSAGE":"three"}"#,
        )
        .replace("@unit@", unit);
        let whole = read_journal(&app, None, output.as_bytes(), output.len(), 4096, 1 << 20);
        for chunk in [0, 1, 2, 7, 1000] {
            assert_eq!(
                read_journal(&app, None, output.as_bytes(), chunk, 4096, 1 << 20),
                whole
            );
        }
        let HelperResponse::Logs { entries, cursor } = whole else {
            panic!("not logs");
        };
        assert_eq!(entries.len(), 3);
        assert_eq!(cursor.unwrap().as_str(), "c=3");

        // The second line is over the limit, so it is left out and gone
        // past, and the total ends in the third, which is not read.
        let short = read_journal(&app, None, output.as_bytes(), 3, 110, output.len() - 1);
        let HelperResponse::Logs { entries, cursor } = short else {
            panic!("not logs");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(cursor.unwrap().as_str(), "c=2");
        let after: LogCursor = "c=0".parse().unwrap();
        assert_eq!(
            read_journal(&app, Some(after.clone()), b"", 1, 1, 1),
            HelperResponse::Logs {
                entries: Vec::new(),
                cursor: Some(after)
            }
        );
    }
}
