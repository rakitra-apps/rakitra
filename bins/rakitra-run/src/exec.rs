//! The last step: replace this process with the app, with a clean
//! environment (ADR 0039). Nothing of root's environment, or of the init
//! system's, reaches the app.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use zeroize::Zeroizing;

use crate::envfile::Var;
use crate::passwd::Account;
use crate::plan::Plan;

/// Why the app could not be started.
#[derive(Debug, thiserror::Error)]
#[error("starting {program}: {source}")]
pub struct ExecError {
    /// The program that was not started.
    pub program: String,
    /// What the kernel said.
    #[source]
    pub source: std::io::Error,
}

/// The app's whole environment, in order. A later entry replaces an earlier
/// one of the same name, so the app's own env file wins over the defaults,
/// as in a systemd unit.
#[must_use]
pub fn environment(
    plan: &Plan,
    account: &Account,
    vars: &[Var],
) -> Vec<(String, Zeroizing<String>)> {
    // A job binds no port and has none to be told.
    let port = (plan.port != 0).then(|| ("PORT", plan.port.to_string()));
    let fixed = port.into_iter().chain([
        ("PATH", plan.path.clone()),
        ("HOME", account.home.clone()),
        ("USER", plan.user.clone()),
        ("LOGNAME", plan.user.clone()),
    ]);
    let mut out: Vec<(String, Zeroizing<String>)> = Vec::new();
    let own = fixed
        .into_iter()
        .map(|(name, value)| (name.to_owned(), Zeroizing::new(value)))
        .chain(vars.iter().cloned());
    for (name, value) in own {
        out.retain(|(existing, _)| *existing != name);
        out.push((name, value));
    }
    out
}

/// Replaces this process with the app. Returns only when that failed.
#[must_use]
pub fn exec(plan: &Plan, account: &Account, vars: &[Var]) -> ExecError {
    let mut command = Command::new(&plan.program);
    command
        .args(&plan.args)
        .env_clear()
        .current_dir(Path::new(&plan.workdir));
    for (name, value) in environment(plan, account, vars) {
        command.env(name, value.as_str());
    }
    ExecError {
        program: plan.program.display().to_string(),
        source: command.exec(),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_ipc::helper::UnitSpec;

    use super::*;

    fn plan() -> Plan {
        let spec: UnitSpec = serde_json::from_str(
            r#"{"app":"web","port":20001,"release":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","program":{"release":"bin/web"},"args":[],"memory":null,"cpu":null}"#,
        )
        .unwrap();
        Plan::new(&spec)
    }

    fn account() -> Account {
        Account {
            uid: 1001,
            gid: 1001,
            home: "/var/lib/rakitra-apps/web".to_owned(),
        }
    }

    fn get<'a>(env: &'a [(String, Zeroizing<String>)], name: &str) -> Option<&'a str> {
        env.iter()
            .find(|(existing, _)| existing == name)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn the_defaults_name_the_app() {
        let env = environment(&plan(), &account(), &[]);

        assert_eq!(get(&env, "PORT"), Some("20001"));
        assert_eq!(get(&env, "USER"), Some("rk-web"));
        assert_eq!(get(&env, "LOGNAME"), Some("rk-web"));
        assert_eq!(get(&env, "HOME"), Some("/var/lib/rakitra-apps/web"));
        assert!(get(&env, "PATH").is_some());
        assert_eq!(env.len(), 5);
    }

    #[test]
    fn the_env_file_wins_over_the_defaults() {
        let vars = vec![
            ("PORT".to_owned(), Zeroizing::new("9".to_owned())),
            ("DB".to_owned(), Zeroizing::new("x".to_owned())),
        ];

        let env = environment(&plan(), &account(), &vars);

        assert_eq!(get(&env, "PORT"), Some("9"));
        assert_eq!(get(&env, "DB"), Some("x"));
        assert_eq!(env.len(), 6);
    }

    #[test]
    fn a_repeated_name_keeps_the_last_value() {
        let vars = vec![
            ("A".to_owned(), Zeroizing::new("1".to_owned())),
            ("A".to_owned(), Zeroizing::new("2".to_owned())),
        ];

        let env = environment(&plan(), &account(), &vars);

        assert_eq!(get(&env, "A"), Some("2"));
        assert_eq!(env.iter().filter(|(name, _)| name == "A").count(), 1);
    }

    #[test]
    fn a_missing_program_is_reported_not_run() {
        let mut plan = plan();
        plan.program = "/nonexistent/rakitra-app".into();
        plan.workdir = "/".into();

        let error = exec(&plan, &account(), &[]);

        assert_eq!(error.source.kind(), std::io::ErrorKind::NotFound);
        assert!(error.to_string().contains("/nonexistent/rakitra-app"));
    }

    #[test]
    fn a_job_has_no_port_variable() {
        let mut plan = plan();
        plan.port = 0;
        let account = Account {
            home: "/h".into(),
            ..account()
        };
        let env = environment(&plan, &account, &[]);

        assert!(env.iter().all(|(name, _)| name != "PORT"));
        assert!(env.iter().any(|(name, _)| name == "PATH"));
    }
}
