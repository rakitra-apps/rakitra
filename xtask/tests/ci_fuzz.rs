//! Keeps the fuzz job in CI in step with the fuzz targets.

/// In a test-only module so the test-relaxed lints apply.
#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_owned()
    }

    /// Every target in the CI matrix, with the paths that make it run.
    fn matrix() -> Vec<(String, Vec<String>)> {
        fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .unwrap()
            .lines()
            .filter_map(|line| line.trim().strip_prefix("- { target: "))
            .map(|entry| {
                let (target, paths) = entry
                    .strip_suffix(" }")
                    .and_then(|entry| entry.split_once(", paths: "))
                    .unwrap_or_else(|| panic!("a target and its paths: {entry}"));
                let paths = paths.trim_matches('"').split(' ');
                (target.to_owned(), paths.map(str::to_owned).collect())
            })
            .collect()
    }

    #[test]
    fn ci_runs_every_fuzz_target_once() {
        let manifest = fs::read_to_string(root().join("fuzz/Cargo.toml")).unwrap();
        let targets: BTreeSet<&str> = manifest
            .split("[[bin]]")
            .skip(1)
            .map(|bin| {
                bin.lines()
                    .find_map(|line| line.strip_prefix("name = "))
                    .unwrap()
                    .trim_matches('"')
            })
            .collect();
        let matrix = matrix();
        let in_ci: BTreeSet<&str> = matrix.iter().map(|(target, _)| target.as_str()).collect();

        assert!(!targets.is_empty());
        assert_eq!(in_ci, targets);
        assert_eq!(matrix.len(), targets.len(), "a target is listed twice");
    }

    #[test]
    fn the_paths_that_start_a_fuzz_target_exist() {
        for (target, paths) in matrix() {
            for path in paths {
                // A path that is gone never changes: the target would only
                // be built from then on.
                assert!(
                    root().join(&path).join("Cargo.toml").is_file(),
                    "{target}: {path}"
                );
            }
        }
    }
}
