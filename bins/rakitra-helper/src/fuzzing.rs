//! Entry points for the fuzz targets in `fuzz/`. Compiled only with the
//! `fuzzing` feature, which no release build has (see lib.rs).

use rakitra_ipc::helper::UnitSpec;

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
            program: rakitra_ipc::helper::Program::Toolchain("node@22/bin/node".parse().unwrap()),
            args: Vec::new().try_into().unwrap(),
            memory: None,
            cpu: None,
        };

        assert_eq!(render_unit(&spec), crate::unit::render(&spec));
        assert_eq!(
            program_path(&spec),
            "/srv/rakitra/toolchains/node@22/bin/node"
        );
    }
}
