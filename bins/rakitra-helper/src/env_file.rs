//! Env files, which hold an app's secrets, and the app's data.
//!
//! `rakitrad` writes an app's env file into its own staging directory. The
//! helper copies it into a directory only root reads, because systemd reads
//! `EnvironmentFile=` as root: a path `rakitrad` controls could be swapped
//! for a symlink to a root file (ADR 0010).
//!
//! The staged file is opened without following a symlink and without
//! blocking on a FIFO, then checked on the open file: a regular file, owned
//! by `rakitrad`, with one link. `rakitrad` can thus only make the helper
//! read a file it could read itself.
//!
//! The unit of a Docker app runs the `docker` client as root, with its env
//! file in the client's own environment. It reads a second copy, without the
//! names that would steer the client: `rakitrad` wrote the first one, so
//! nothing in it is taken on trust (ADR 0047).

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, ErrorKind, Read as _, Write};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::Path;

use rakitra_core::{AppName, EnvVarName};
use rakitra_ipc::helper::{HelperFailure, MAX_ENV_FILE_LEN};

use crate::build;
use crate::connections;
use crate::manager::ServiceManager as _;
use crate::runner::Runner;
use crate::system::{
    Failure, System, blocking, remove_if_present, remove_temporaries, replace_file,
};
use crate::{containers, databases, docker};

/// The directory in the env directory of the copies Docker units read.
pub(crate) const DOCKER_DIR: &str = "docker";

/// The name of an app's env file, in staging and installed.
fn file_name(app: &AppName) -> String {
    format!("{app}.env")
}

/// Opens the staged file and checks it.
fn open_staged(path: &Path, owner: u32) -> Result<File, Failure> {
    let refused = |what: String| Failure::new(HelperFailure::StagingRefused, what);
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| refused(format!("opening {}: {error}", path.display())))?;
    let metadata = file
        .metadata()
        .map_err(Failure::io_with("looking at", path))?;
    if !metadata.file_type().is_file() {
        return Err(refused(format!("{} is not a regular file", path.display())));
    }
    if metadata.uid() != owner {
        return Err(refused(format!(
            "{} is owned by uid {}, not rakitrad",
            path.display(),
            metadata.uid()
        )));
    }
    if metadata.nlink() != 1 {
        return Err(refused(format!(
            "{} has more than one link",
            path.display()
        )));
    }
    if metadata.len() > MAX_ENV_FILE_LEN {
        return Err(Failure::new(
            HelperFailure::TooLarge,
            format!("{} is larger than 2 MiB", path.display()),
        ));
    }
    Ok(file)
}

/// Copies the staged env file of `app` into the env directory, root-owned
/// and `0600`, replacing the one there.
pub(crate) async fn install<R: Runner>(system: &System<R>, app: &AppName) -> Result<(), Failure> {
    let name = file_name(app);
    let staged = system.paths.env_staging.join(&name);
    let dir = system.paths.env.clone();
    let owner = system.rakitrad.uid;
    blocking(move || {
        let source = open_staged(&staged, owner)?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(Failure::io_with("creating", &dir))?;
        replace_file(&dir, &name, 0o600, |target, path| {
            // In blocks, never the whole file in memory; one byte more than
            // the limit tells a file that grew after the check.
            let mut limited = source.take(MAX_ENV_FILE_LEN.saturating_add(1));
            let copied =
                io::copy(&mut limited, target).map_err(Failure::io_with("copying into", path))?;
            if copied > MAX_ENV_FILE_LEN {
                return Err(Failure::new(
                    HelperFailure::TooLarge,
                    format!("{} grew past 2 MiB while copied", staged.display()),
                ));
            }
            Ok(())
        })?;
        write_docker_copy(&dir, &name)
    })
    .await
}

/// Writes the copy of the env file `name` in `dir` that a Docker unit reads.
/// A file not written the way `rakitrad` writes one (ADR 0015) leaves no
/// copy, so a Docker unit does not start with it.
fn write_docker_copy(dir: &Path, name: &str) -> Result<(), Failure> {
    let copies = dir.join(DOCKER_DIR);
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&copies)
        .map_err(Failure::io_with("creating", &copies))?;
    let path = dir.join(name);
    let source = File::open(&path).map_err(Failure::io_with("opening", &path))?;
    let mut understood = true;
    replace_file(&copies, name, 0o600, |target, path| {
        understood = without_steering_names(&mut BufReader::new(source), target)
            .map_err(Failure::io_with("writing", path))?;
        Ok(())
    })?;
    if !understood {
        remove_if_present(&copies.join(name))?;
    }
    Ok(())
}

/// Copies every `NAME="value"` entry of `source` to `target`, but those whose
/// name Docker apps may not have, a byte at a time through the buffers. Tells
/// whether all of `source` was such entries, read as systemd reads them.
fn without_steering_names(source: &mut impl BufRead, target: &mut impl Write) -> io::Result<bool> {
    let mut target = io::BufWriter::new(target);
    let mut bytes = source.bytes();
    let mut name = Vec::new();
    while let Some(first) = bytes.next() {
        name.clear();
        let mut byte = first?;
        while byte != b'=' {
            if name.len() >= EnvVarName::MAX_LEN {
                return Ok(false);
            }
            name.push(byte);
            let Some(next) = bytes.next() else {
                return Ok(false);
            };
            byte = next?;
        }
        // A name that is not one an app may be given is left out as well.
        let kept = std::str::from_utf8(&name)
            .ok()
            .and_then(|name| name.parse::<EnvVarName>().ok())
            .is_some_and(|name| !name.steers_container_engine());
        if !name
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            || bytes.next().transpose()? != Some(b'"')
        {
            return Ok(false);
        }
        if kept {
            target.write_all(&name)?;
            target.write_all(b"=\"")?;
        }
        let mut escaped = false;
        loop {
            let Some(byte) = bytes.next().transpose()? else {
                return Ok(false);
            };
            if byte == 0 {
                return Ok(false);
            }
            if kept {
                target.write_all(&[byte])?;
            }
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => break,
                _ => {}
            }
        }
        if bytes.next().transpose()? != Some(b'\n') {
            return Ok(false);
        }
        if kept {
            target.write_all(b"\n")?;
        }
    }
    target.flush()?;
    Ok(true)
}

/// Removes the app's data directory and env file, once no unit of the app
/// is left. Both may already be gone.
pub(crate) async fn remove_app_data<R: Runner>(
    system: &System<R>,
    app: &AppName,
) -> Result<(), Failure> {
    let database = system.paths.units.join(databases::unit_of(app));
    if system.init.any_left(system, app).await? || database.symlink_metadata().is_ok() {
        return Err(Failure::new(
            HelperFailure::InUse,
            format!("app {app} still has a unit"),
        ));
    }
    // No build may write into the build directory while it goes.
    let slot = build::Slot::take(&system.building, &format!("removing app {app}"))?;
    build::stop_builds(system, &slot).await?;
    // The keeper of a container app holds its namespaces and mounts.
    containers::remove_keeper(system, app).await?;
    // A forwarder of a Docker app's connection runs as its user.
    connections::remove_sockets(system, app).await?;
    // What Docker keeps of the app is outside its directories.
    docker::remove_app(system, app).await?;
    let data = system.paths.app_data.join(app.as_str());
    let build = system.paths.build_cache.join(app.as_str());
    let env_dir = system.paths.env.clone();
    let env = env_dir.join(file_name(app));
    let copy = env_dir.join(DOCKER_DIR).join(file_name(app));
    // The log of an OpenRC app is a file of its own; the journal's is not.
    let logs = (system.init == crate::manager::Init::OpenRc)
        .then(|| (system.paths.log_dir.clone(), app.clone()));
    let temporaries = format!("{}.", file_name(app));
    blocking(move || {
        // remove_dir_all does not follow symlinks inside the tree, and on
        // a symlink it removes the link only.
        // The build directory holds a copy of the source and the caches:
        // a new app of the same name must not inherit them.
        for dir in [&data, &build] {
            match std::fs::remove_dir_all(dir) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(Failure::io("removing", dir, &error)),
            }
        }
        // Copies of the secrets a failed install left behind go too.
        remove_temporaries(&env_dir, &temporaries)?;
        let copies = env_dir.join(DOCKER_DIR);
        if copies.is_dir() {
            remove_temporaries(&copies, &temporaries)?;
        }
        if let Some((dir, app)) = &logs {
            crate::filelog::remove_logs(dir, app)?;
        }
        remove_if_present(&copy)?;
        remove_if_present(&env)
    })
    .await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use rakitra_ipc::helper::{HelperRequest, HelperResponse};

    use super::*;
    use crate::runner::tests::forking;
    use crate::system::tests::{Fixture, app};

    fn failed(reason: HelperFailure) -> HelperResponse {
        HelperResponse::Failed { reason }
    }

    fn install() -> HelperRequest {
        HelperRequest::InstallEnvFile { app: app() }
    }

    fn staged(fixture: &Fixture) -> std::path::PathBuf {
        fixture.system.paths.env_staging.join("web.env")
    }

    fn installed(fixture: &Fixture) -> std::path::PathBuf {
        fixture.system.paths.env.join("web.env")
    }

    #[test]
    fn the_copy_for_docker_holds_no_name_that_steers_the_client() {
        let kept = "A=\"1\\\"\nLD_PRELOAD=\\\"x\"\nHOMEPAGE=\"two\nlines\"\n";
        let text =
            format!("LD_PRELOAD=\"/tmp/x.so\"\n{kept}DOCKER_HOST=\"tcp://x\"\nPATH=\"/tmp\"\n");
        let mut copy = Vec::new();

        assert!(without_steering_names(&mut text.as_bytes(), &mut copy).unwrap());

        assert_eq!(String::from_utf8(copy).unwrap(), kept);
    }

    #[test]
    fn a_file_systemd_could_read_in_another_way_is_not_understood() {
        for text in [
            "A=1\n",
            "A=\"1\"LD_PRELOAD=x\n",
            "A=\"1\"",
            "A=\"1\n",
            "A=\"1\\\"\n",
            " A=\"1\"\n",
            "# c\nA=\"1\"\n",
            "A =\"1\"\n",
            "A",
            "A=\"\0\"\n",
        ] {
            let mut copy = Vec::new();
            assert!(
                !without_steering_names(&mut text.as_bytes(), &mut copy).unwrap(),
                "{text:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_file_that_is_not_understood_leaves_no_copy_for_docker() {
        let fixture = Fixture::new();
        let copy = fixture.system.paths.env.join("docker/web.env");
        std::fs::write(staged(&fixture), "A=\"1\"\nLD_AUDIT=\"/x\"\n").unwrap();
        assert_eq!(fixture.ask(install()).await, HelperResponse::Done);
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "A=\"1\"\n");
        let mode = std::fs::metadata(&copy).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        std::fs::write(staged(&fixture), "LD_PRELOAD=/x\n").unwrap();
        assert_eq!(fixture.ask(install()).await, HelperResponse::Done);

        assert!(!copy.exists());
    }

    #[tokio::test]
    async fn the_staged_file_is_copied_root_only() {
        let fixture = Fixture::new();
        std::fs::write(staged(&fixture), "DATABASE_URL=\"postgres://x\"\n").unwrap();

        assert_eq!(fixture.ask(install()).await, HelperResponse::Done);

        let path = installed(&fixture);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "DATABASE_URL=\"postgres://x\"\n"
        );
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let dir_mode = std::fs::metadata(&fixture.system.paths.env)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(dir_mode & 0o777, 0o700);
        // The staged file stays; rakitrad owns it.
        assert!(staged(&fixture).exists());
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn installing_again_replaces_the_file() {
        let fixture = Fixture::new();
        std::fs::write(staged(&fixture), "A=1\n").unwrap();
        assert_eq!(fixture.ask(install()).await, HelperResponse::Done);
        std::fs::write(staged(&fixture), "").unwrap();

        assert_eq!(fixture.ask(install()).await, HelperResponse::Done);

        assert_eq!(std::fs::read_to_string(installed(&fixture)).unwrap(), "");
    }

    #[tokio::test]
    async fn a_missing_staged_file_is_refused() {
        let fixture = Fixture::new();

        assert_eq!(
            fixture.ask(install()).await,
            failed(HelperFailure::StagingRefused)
        );
        assert!(!installed(&fixture).exists());
    }

    #[tokio::test]
    async fn a_symlink_is_not_followed() {
        let fixture = Fixture::new();
        let secret = fixture.dir.path().join("shadow");
        std::fs::write(&secret, "root:secret\n").unwrap();
        std::os::unix::fs::symlink(&secret, staged(&fixture)).unwrap();

        assert_eq!(
            fixture.ask(install()).await,
            failed(HelperFailure::StagingRefused)
        );
        assert!(!installed(&fixture).exists());
    }

    #[test]
    fn a_fifo_does_not_block_and_is_refused() {
        let fixture = Fixture::new();
        let made = {
            let _forking = forking();
            std::process::Command::new("/usr/bin/mkfifo")
                .arg(staged(&fixture))
                .status()
                .unwrap()
        };
        assert!(made.success());

        // Without O_NONBLOCK the open would wait for a writer forever, and a
        // blocked open cannot be cancelled: ask on a thread of its own and
        // give up on it after a while.
        let (answered, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let response = runtime.block_on(fixture.ask(install()));
            let _ = answered.send(response);
        });
        let response = answer
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("opening a FIFO blocked");

        assert_eq!(response, failed(HelperFailure::StagingRefused));
    }

    #[tokio::test]
    async fn a_directory_is_refused() {
        let fixture = Fixture::new();
        std::fs::create_dir(staged(&fixture)).unwrap();

        assert_eq!(
            fixture.ask(install()).await,
            failed(HelperFailure::StagingRefused)
        );
    }

    #[tokio::test]
    async fn a_file_with_another_owner_is_refused() {
        let mut fixture = Fixture::new();
        std::fs::write(staged(&fixture), "A=1\n").unwrap();
        // The file is the test's own; pretend rakitrad is someone else.
        fixture.system.rakitrad.uid = fixture.system.rakitrad.uid.wrapping_add(1);

        assert_eq!(
            fixture.ask(install()).await,
            failed(HelperFailure::StagingRefused)
        );
        assert!(!installed(&fixture).exists());
    }

    #[tokio::test]
    async fn a_file_with_a_second_link_is_refused() {
        let fixture = Fixture::new();
        let other = fixture.dir.path().join("other");
        std::fs::write(&other, "A=1\n").unwrap();
        std::fs::hard_link(&other, staged(&fixture)).unwrap();

        assert_eq!(
            fixture.ask(install()).await,
            failed(HelperFailure::StagingRefused)
        );
    }

    #[tokio::test]
    async fn the_size_limit_is_2_mib() {
        let limit = usize::try_from(MAX_ENV_FILE_LEN).unwrap();
        let fixture = Fixture::new();
        std::fs::write(staged(&fixture), vec![b'x'; limit]).unwrap();
        assert_eq!(fixture.ask(install()).await, HelperResponse::Done);
        assert_eq!(
            std::fs::metadata(installed(&fixture)).unwrap().len(),
            MAX_ENV_FILE_LEN
        );

        std::fs::write(staged(&fixture), vec![b'y'; limit + 1]).unwrap();
        assert_eq!(
            fixture.ask(install()).await,
            failed(HelperFailure::TooLarge)
        );
        // The installed file is still the earlier one.
        assert_eq!(
            std::fs::metadata(installed(&fixture)).unwrap().len(),
            MAX_ENV_FILE_LEN
        );
    }

    #[tokio::test]
    async fn an_env_directory_that_cannot_be_made_is_an_io_failure() {
        let fixture = Fixture::new();
        std::fs::write(staged(&fixture), "A=1\n").unwrap();
        std::fs::write(&fixture.system.paths.env, "").unwrap();

        assert_eq!(fixture.ask(install()).await, failed(HelperFailure::Io));
    }

    #[tokio::test]
    async fn remove_app_data_removes_data_and_env_file() {
        let fixture = Fixture::new();
        let data = fixture.system.paths.app_data.join("web");
        std::fs::create_dir_all(data.join("uploads")).unwrap();
        std::fs::write(data.join("uploads").join("a.png"), "x").unwrap();
        // A symlink inside the data points outside; only the link goes.
        let outside = fixture.dir.path().join("outside");
        std::fs::write(&outside, "keep").unwrap();
        std::os::unix::fs::symlink(&outside, data.join("link")).unwrap();
        std::fs::create_dir_all(&fixture.system.paths.env).unwrap();
        std::fs::write(installed(&fixture), "A=1\n").unwrap();
        let leftover = fixture.system.paths.env.join(".web.env.3.tmp");
        std::fs::write(&leftover, "A=1\n").unwrap();
        let others = fixture.system.paths.env.join(".web2.env.3.tmp");
        std::fs::write(&others, "B=1\n").unwrap();
        let other = fixture.system.paths.app_data.join("web2");
        std::fs::create_dir(&other).unwrap();
        let build = fixture.system.paths.build_cache.join("web");
        std::fs::create_dir_all(build.join("work/node_modules")).unwrap();
        std::os::unix::fs::symlink(&outside, build.join("work/link")).unwrap();
        let other_build = fixture.system.paths.build_cache.join("web2");
        std::fs::create_dir_all(&other_build).unwrap();

        let response = fixture
            .ask(HelperRequest::RemoveAppData { app: app() })
            .await;

        assert_eq!(response, HelperResponse::Done);
        assert!(!data.exists());
        assert!(!installed(&fixture).exists());
        assert!(!leftover.exists());
        assert!(others.exists());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
        assert!(other.exists());
        assert!(!build.exists());
        assert!(other_build.exists());
        assert_eq!(
            fixture.ran(),
            ["/usr/bin/systemctl stop --no-ask-password -- rakitra--build-*.service"]
        );
        assert!(
            !fixture
                .system
                .building
                .load(std::sync::atomic::Ordering::Acquire)
        );
    }

    #[tokio::test]
    async fn nothing_is_removed_while_a_build_runs_or_cannot_be_stopped() {
        let fixture = Fixture::new();
        let build = fixture.system.paths.build_cache.join("web/work");
        std::fs::create_dir_all(&build).unwrap();
        fixture
            .system
            .building
            .store(true, std::sync::atomic::Ordering::Release);
        let response = fixture
            .ask(HelperRequest::RemoveAppData { app: app() })
            .await;
        assert_eq!(response, failed(HelperFailure::InUse));
        assert_eq!(fixture.ran(), Vec::<String>::new());
        assert!(build.exists());

        fixture
            .system
            .building
            .store(false, std::sync::atomic::Ordering::Release);
        fixture.runner().fail_next(" stop ", Some(1));
        let response = fixture
            .ask(HelperRequest::RemoveAppData { app: app() })
            .await;
        assert_eq!(response, failed(HelperFailure::CommandFailed));
        assert!(build.exists());
    }

    #[tokio::test]
    async fn a_build_directory_that_cannot_be_removed_fails() {
        let fixture = Fixture::new();
        // A file where the cache directory should be cannot be listed.
        std::fs::write(&fixture.system.paths.build_cache, "").unwrap();
        let blocked = fixture.system.paths.build_cache.join("web");
        let error = std::fs::remove_dir_all(&blocked).unwrap_err();
        assert_ne!(error.kind(), ErrorKind::NotFound);

        let response = fixture
            .ask(HelperRequest::RemoveAppData { app: app() })
            .await;

        assert_eq!(response, failed(HelperFailure::Io));
    }

    #[tokio::test]
    async fn remove_app_data_is_done_when_nothing_is_there() {
        let fixture = Fixture::new();

        let response = fixture
            .ask(HelperRequest::RemoveAppData { app: app() })
            .await;

        assert_eq!(response, HelperResponse::Done);
    }

    #[tokio::test]
    async fn a_data_symlink_is_removed_without_following_it() {
        let fixture = Fixture::new();
        let outside = fixture.dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("keep"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, fixture.system.paths.app_data.join("web")).unwrap();

        let response = fixture
            .ask(HelperRequest::RemoveAppData { app: app() })
            .await;

        assert_eq!(response, HelperResponse::Done);
        assert!(outside.join("keep").exists());
    }

    #[tokio::test]
    async fn data_is_kept_while_a_unit_is_left() {
        let fixture = Fixture::new();
        let data = fixture.system.paths.app_data.join("web");
        std::fs::create_dir(&data).unwrap();
        let unit = fixture
            .system
            .paths
            .units
            .join("rakitra-web--20001.service");
        std::fs::write(unit, "").unwrap();

        let response = fixture
            .ask(HelperRequest::RemoveAppData { app: app() })
            .await;

        assert_eq!(response, failed(HelperFailure::InUse));
        assert!(data.exists());
    }

    #[tokio::test]
    async fn data_that_cannot_be_removed_is_an_io_failure() {
        let fixture = Fixture::new();
        // The data root is a file, so its "web" cannot be looked at.
        std::fs::remove_dir(&fixture.system.paths.app_data).unwrap();
        std::fs::write(&fixture.system.paths.app_data, "").unwrap();

        let response = fixture
            .ask(HelperRequest::RemoveAppData { app: app() })
            .await;

        assert_eq!(response, failed(HelperFailure::Io));
    }

    #[tokio::test]
    async fn the_log_of_an_app_goes_with_it_on_openrc_only() {
        for (init, gone) in [
            (crate::manager::Init::OpenRc, true),
            (crate::manager::Init::Systemd, false),
        ] {
            let mut fixture = Fixture::new();
            fixture.system.init = init;
            let log_dir = fixture.system.paths.log_dir.clone();
            std::fs::create_dir_all(&log_dir).unwrap();
            std::fs::create_dir_all(&fixture.system.paths.init_d).unwrap();
            std::fs::create_dir_all(&fixture.system.paths.env).unwrap();
            std::fs::write(log_dir.join("web.log"), "x").unwrap();

            let response = fixture
                .ask(HelperRequest::RemoveAppData { app: app() })
                .await;

            assert_eq!(response, HelperResponse::Done);
            assert_eq!(!log_dir.join("web.log").exists(), gone);
        }
    }
}
