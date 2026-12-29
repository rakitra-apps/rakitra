use super::*;
use crate::system::tests::Fixture;

#[test]
fn proc_files_are_understood() {
    assert_eq!(load("0.52 1.00 12.5 1/200 999\n"), Some([520, 1000, 12500]));
    assert_eq!(load(""), None);
    assert_eq!(load("1 2 3"), None);
    let meminfo = "MemTotal:  2048 kB\nMemAvailable:  1024 kB\n";
    assert_eq!(memory(meminfo, "MemTotal"), Some(2048 * 1024));
    assert_eq!(memory(meminfo, "MemFree"), None);
    assert_eq!(uptime("351.73 1200.10\n"), Some(351));
    assert_eq!(uptime(""), None);
}

#[tokio::test]
async fn the_host_is_measured() {
    let fixture = Fixture::new();
    let proc = &fixture.system.paths.proc;
    std::fs::create_dir_all(proc).unwrap();
    std::fs::create_dir_all(&fixture.system.paths.apps).unwrap();
    std::fs::write(proc.join("loadavg"), "0.10 0.20 0.30 1/2 3\n").unwrap();
    std::fs::write(proc.join("meminfo"), "MemTotal: 4 kB\nMemAvailable: 2 kB\n").unwrap();
    std::fs::write(proc.join("uptime"), "60.00 1.00\n").unwrap();
    let Ok(HelperResponse::HostUsage { host: found }) = host(&fixture.system).await else {
        panic!("not measured");
    };
    assert_eq!(found.load_milli, [100, 200, 300]);
    assert_eq!((found.memory_total, found.memory_available), (4096, 2048));
    assert_eq!(found.uptime_secs, 60);
    assert!(found.disk_total >= found.disk_free);
}

#[test]
fn the_instances_of_one_app_are_added_up() {
    let dir = tempfile::tempdir().unwrap();
    for (name, memory, cpu) in [
        ("web--20000", "100", "usage_usec 5\nuser_usec 4\n"),
        ("web--20001", "200", "usage_usec 7\n"),
        ("webby--20002", "999", "usage_usec 999\n"),
    ] {
        let cgroup = dir.path().join(name);
        std::fs::create_dir(&cgroup).unwrap();
        std::fs::write(cgroup.join("memory.current"), memory).unwrap();
        std::fs::write(cgroup.join("cpu.stat"), cpu).unwrap();
    }
    std::fs::create_dir(dir.path().join("web--20003")).unwrap();
    let usage = measure(dir.path(), "web--").unwrap();
    assert_eq!(
        (usage.instances, usage.memory_bytes, usage.cpu_usec),
        (2, 300, 12)
    );
    let none = measure(&dir.path().join("missing"), "web--").unwrap();
    assert_eq!(none.instances, 0);
}

#[tokio::test]
async fn a_proc_that_cannot_be_understood_measures_nothing() {
    let good = [
        ("loadavg", "0.10 0.20 0.30 1/2 3\n"),
        ("meminfo", "MemTotal: 4 kB\nMemAvailable: 2 kB\n"),
        ("uptime", "60.00 1.00\n"),
    ];
    for (name, bad) in [
        ("loadavg", "1.x 2.0 3.0\n"),
        ("loadavg", "x.1 2.0 3.0\n"),
        ("loadavg", "4294968.0 2.0 3.0\n"),
        ("meminfo", "MemTotal: x kB\n"),
        ("meminfo", "MemTotal: 4 kB\n"),
        ("uptime", "soon\n"),
    ] {
        let fixture = Fixture::new();
        let proc = &fixture.system.paths.proc;
        std::fs::create_dir_all(proc).unwrap();
        std::fs::create_dir_all(&fixture.system.paths.apps).unwrap();
        for (file, text) in good {
            std::fs::write(proc.join(file), text).unwrap();
        }
        std::fs::write(proc.join(name), bad).unwrap();

        let measured = host(&fixture.system).await;

        assert_eq!(measured.unwrap_err().reason, HelperFailure::Io, "{bad:?}");
    }
    let fixture = Fixture::new();
    assert!(host(&fixture.system).await.is_err(), "no meminfo");
}

#[test]
fn a_cgroup_that_is_not_a_directory_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, "").unwrap();

    let measured = measure(&file, "web--");

    assert_eq!(measured.unwrap_err().reason, HelperFailure::Io);
}

#[tokio::test]
async fn an_app_is_measured_where_its_instances_run() {
    for init in [Init::Systemd, Init::OpenRc] {
        let mut fixture = Fixture::new();
        fixture.system.init = init;
        let web: AppName = "web".parse().unwrap();

        let measured = app(&fixture.system, &web).await.unwrap();

        let HelperResponse::AppUsage { usage: Some(usage) } = measured else {
            panic!("not measured: {measured:?}");
        };
        assert_eq!(usage.instances, 0, "{init:?}");
    }
}

#[tokio::test]
async fn an_app_on_docker_is_not_measured() {
    let fixture = Fixture::new();
    let env = &fixture.system.paths.env;
    std::fs::create_dir_all(env).unwrap();
    std::fs::write(env.join("web.docker"), "").unwrap();

    let measured = app(&fixture.system, &"web".parse().unwrap()).await;

    assert_eq!(measured.unwrap(), HelperResponse::AppUsage { usage: None });
}

#[tokio::test]
async fn a_host_without_the_apps_disk_is_not_measured() {
    let fixture = Fixture::new();
    let proc = &fixture.system.paths.proc;
    std::fs::create_dir_all(proc).unwrap();
    std::fs::write(proc.join("loadavg"), "0.10 0.20 0.30 1/2 3\n").unwrap();
    std::fs::write(proc.join("meminfo"), "MemTotal: 4 kB\nMemAvailable: 2 kB\n").unwrap();
    std::fs::write(proc.join("uptime"), "60.00 1.00\n").unwrap();
    std::fs::remove_dir_all(&fixture.system.paths.apps).ok();

    let measured = host(&fixture.system).await;

    assert_eq!(measured.unwrap_err().reason, HelperFailure::Io);
}
