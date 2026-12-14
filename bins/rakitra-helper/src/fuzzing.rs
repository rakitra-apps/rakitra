//! Entry points for the fuzz targets in `fuzz/`. Compiled only with the
//! `fuzzing` feature, which no release build has (see lib.rs).

use std::path::PathBuf;

use rakitra_ipc::helper::{BUILD_TIME_LIMIT, BuildSpec, FETCH_TIME_LIMIT, FetchSpec, UnitSpec};

use crate::build::{Stage, command};
use crate::system::Paths;

/// The unit the helper writes for `spec`.
#[must_use]
pub fn render_unit(spec: &UnitSpec) -> String {
    crate::unit::render(spec)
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
}
