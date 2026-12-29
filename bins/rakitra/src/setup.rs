//! `rakitra setup` (step 6.4, [ADR 0025]): one run that hardens the host,
//! creates the first owner, sets the panel's domain and enrolls the
//! owner's second factor.
//!
//! - It runs as root on the server and uses only what root may do without
//!   signing in ([ADR 0009]); the helper accepts nobody but rakitrad, so
//!   the hardening goes through rakitrad's root-only host routes.
//! - Every step looks at the state first or is idempotent in the helper, so
//!   a second run changes nothing that is already done.
//! - Profiles ([`docs/04-security.md`]): `strict` and `standard` take all
//!   the hardening steps; they differ in the panel, which stays private in
//!   strict and is meant to go public (with the second factor) in
//!   standard. Going public needs a valid certificate, which a new domain
//!   has only later, so setup says when, and never switches by itself.
//!   `custom` takes the steps given with `--steps`, or asks about each.
//! - The firewall is loaded for 60 seconds and kept only when the person
//!   confirms from a new SSH session. Without a terminal, `--confirm-firewall`
//!   says that the person accepts keeping it without that check.
//! - The second factor needs a code from an app, so it is asked only at a
//!   terminal; otherwise setup says how to do it.
//!
//! [ADR 0025]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0025-setup-wizard.md
//! [ADR 0009]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0009-api-authentication.md
//! [`docs/04-security.md`]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/04-security.md

use std::fmt::Write as _;

use clap::{Arg, ArgAction, ArgMatches, Command};
use rakitra_api::{
    FirewallRequest, HOST_FIREWALL_CONFIRM_PATH, HOST_FIREWALL_PATH, HOST_HARDEN_PATH,
    HardenRequest, HardenStep, NewUserRequest, PANEL_DOMAIN_PATH, PANEL_PATH, PanelDomain,
    PanelDomainRequest, PanelMode, PanelStatus, RecoveryCodes, SESSION_PATH, Secret, TOTP_PATH,
    TotpConfirmation, TotpEnrollment, USERS_PATH, Users,
};
use rakitra_client::Error;
use rakitra_core::{Hostname, Username};
use secrecy::{ExposeSecret, SecretString};

use crate::acme;
use crate::call::parse;
use crate::remote::Address;
use crate::session::{self, Input};
use crate::workloads::{Run, decode};
use crate::{Context, Failure, Io, Options, json_line, request, sanitize, usage};

/// The port SSH listens on unless `--ssh-port` says otherwise.
const DEFAULT_SSH_PORT: u16 = 22;

/// At or below this much memory, in KiB, a swap file is made: 1.5 GiB,
/// so a "1 GB" server, which reports less, is counted.
const SMALL_MEMORY_KIB: u64 = 1_572_864;

/// What the person trusts setup with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Profile {
    /// All the hardening; the panel stays private.
    Strict,
    /// All the hardening; the panel is meant to be public, with a second
    /// factor.
    Standard,
    /// The steps the person picks.
    Custom,
}

/// One step of hardening the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Firewall,
    Sysctl,
    Swap,
    AutoUpdates,
    Ssh,
}

impl Step {
    /// Every step, in the order it is taken: the firewall first, with its
    /// check from a new session, and SSH last.
    const ALL: [Self; 5] = [
        Self::Firewall,
        Self::Sysctl,
        Self::Swap,
        Self::AutoUpdates,
        Self::Ssh,
    ];

    /// The name `--steps` takes.
    const fn name(self) -> &'static str {
        match self {
            Self::Firewall => "firewall",
            Self::Sysctl => "sysctl",
            Self::Swap => "swap",
            Self::AutoUpdates => "auto-updates",
            Self::Ssh => "ssh",
        }
    }

    /// What the step does, for the question and the report.
    const fn about(self) -> &'static str {
        match self {
            Self::Firewall => "load the firewall (only SSH, 80 and 443 are open)",
            Self::Sysctl => "set the kernel hardening",
            Self::Swap => "make a 1 GiB swap file",
            Self::AutoUpdates => "turn on unattended security updates",
            Self::Ssh => "turn off SSH passwords and root's password login",
        }
    }

    /// The step of the API for the steps the helper takes one by one.
    const fn api(self) -> Option<HardenStep> {
        match self {
            Self::Firewall => None,
            Self::Sysctl => Some(HardenStep::Sysctl),
            Self::Swap => Some(HardenStep::Swap),
            Self::AutoUpdates => Some(HardenStep::AutoUpdates),
            Self::Ssh => Some(HardenStep::Ssh),
        }
    }
}

/// The subcommand `setup`.
pub(crate) fn command() -> Command {
    Command::new("setup")
        .about("Harden this server and set up its first owner")
        .long_about(
            "Harden this server and set up its first owner.\n\n\
             Run it as root on the server. It loads the firewall (undone after 60 seconds \
             unless you confirm from a new SSH session), sets the kernel hardening, makes a \
             swap file on a small server, turns on security updates, turns off SSH \
             passwords (only when a login has an authorized key), creates the first owner, \
             turns on HTTPS certificates once you agree to the CA's terms, \
             sets the panel's domain and, at a terminal, enrolls the owner's second factor.\n\n\
             It can be run again: what is done stays done.",
        )
        .arg(
            Arg::new("profile")
                .long("profile")
                .value_name("PROFILE")
                .value_parser(["strict", "standard", "custom"])
                .default_value("strict")
                .help(
                    "strict keeps the panel private, standard makes it public with a second \
                     factor, custom takes the steps of --steps",
                ),
        )
        .arg(
            Arg::new("steps")
                .long("steps")
                .value_name("LIST")
                .value_delimiter(',')
                .value_parser(["firewall", "sysctl", "swap", "auto-updates", "ssh"])
                .help("The steps of the custom profile, such as firewall,sysctl,ssh"),
        )
        .arg(
            Arg::new("ssh-port")
                .long("ssh-port")
                .value_name("PORT")
                .value_parser(clap::value_parser!(u16))
                .help("The port SSH listens on [default: 22]; it stays open"),
        )
        .arg(
            Arg::new("admin")
                .long("admin")
                .value_name("USERNAME")
                .help("The first owner's username, when there is no user yet"),
        )
        .arg(
            Arg::new("panel-domain")
                .long("panel-domain")
                .value_name("HOST")
                .help("The exact hostname to serve the panel at, such as panel.example.com"),
        )
        .arg(acme::terms_arg())
        .arg(
            Arg::new("acme-email")
                .long("acme-email")
                .value_name("ADDRESS")
                .help("A contact address for certificate notices, sent to the CA only"),
        )
        .arg(
            Arg::new("acme-staging")
                .long("acme-staging")
                .action(ArgAction::SetTrue)
                .help("Order from the staging CA, whose certificates browsers refuse"),
        )
        .arg(
            Arg::new("confirm-firewall")
                .long("confirm-firewall")
                .action(ArgAction::SetTrue)
                .help(
                    "Keep the firewall without the check from a new SSH session; \
                     needed without a terminal",
                ),
        )
}

/// What setup was asked to do.
struct Plan {
    profile: Profile,
    steps: Vec<Step>,
    ssh_port: u16,
    confirm_firewall: bool,
}

/// `rakitra setup`.
pub(crate) fn setup(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let mut run = Run::new(context, options, io)?;
    let plan = plan(matches, &mut run.input())?;
    let domain = match matches.get_one::<String>("panel-domain") {
        Some(typed) => Some(parse::<Hostname>(typed, "--panel-domain")?),
        None => None,
    };
    let admin = match matches.get_one::<String>("admin") {
        Some(typed) => Some(parse::<Username>(typed, "--admin")?),
        None => None,
    };
    let mut report = Report::default();

    for step in &plan.steps {
        harden(&mut run, &plan, *step, &mut report)?;
    }
    let owner = owner(&mut run, admin.as_ref(), &mut report)?;
    certificates(&mut run, matches, &mut report)?;
    if let Some(host) = &domain {
        panel_domain(&mut run, host, &mut report)?;
    }
    panel_plan(&mut run, plan.profile, &mut report)?;
    second_factor(&mut run, context, owner, &mut report)?;

    if run.options.json {
        return Ok(json_line(report.json().to_string().as_bytes()));
    }
    Ok(report.text().into_bytes())
}

/// The profile's steps and the settings that go with them, checked before
/// anything is changed.
fn plan(matches: &ArgMatches, input: &mut Input<'_, '_>) -> Result<Plan, Failure> {
    // clap takes only these values, and has a default.
    let profile = match matches.get_one::<String>("profile").map(String::as_str) {
        Some("standard") => Profile::Standard,
        Some("custom") => Profile::Custom,
        _ => Profile::Strict,
    };
    let named: Vec<&String> = matches
        .get_many::<String>("steps")
        .map_or_default(Iterator::collect);
    if profile != Profile::Custom && !named.is_empty() {
        return Err(usage(
            "--steps goes with --profile custom; strict and standard take every step".to_owned(),
        ));
    }
    let steps = match profile {
        Profile::Custom if !named.is_empty() => Step::ALL
            .into_iter()
            .filter(|step| named.iter().any(|name| name.as_str() == step.name()))
            .collect(),
        Profile::Custom => ask_steps(input)?,
        Profile::Strict | Profile::Standard => with_swap_when_small(Step::ALL.to_vec()),
    };
    let ssh_port = matches
        .get_one::<u16>("ssh-port")
        .copied()
        .unwrap_or(DEFAULT_SSH_PORT);
    let confirm_firewall = matches.get_flag("confirm-firewall");
    if steps.contains(&Step::Firewall) && !confirm_firewall && !input.can_ask() {
        return Err(usage(
            "the firewall is kept only after a check from a new SSH session, which needs a \
             terminal; add --confirm-firewall to keep it without the check"
                .to_owned(),
        ));
    }
    Ok(Plan {
        profile,
        steps,
        ssh_port,
        confirm_firewall,
    })
}

/// `steps` without the swap file when the server has memory enough.
fn with_swap_when_small(steps: Vec<Step>) -> Vec<Step> {
    let small = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| memory_kib(&text))
        .is_none_or(is_small_memory);
    steps
        .into_iter()
        .filter(|step| *step != Step::Swap || small)
        .collect()
}

/// Whether a server with `kib` of memory is small enough for a swap file.
fn is_small_memory(kib: u64) -> bool {
    kib <= SMALL_MEMORY_KIB
}

/// `MemTotal` of a `/proc/meminfo`, in KiB.
fn memory_kib(meminfo: &str) -> Option<u64> {
    meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// The steps the person says yes to.
fn ask_steps(input: &mut Input<'_, '_>) -> Result<Vec<Step>, Failure> {
    if !input.can_ask() {
        return Err(usage(
            "--profile custom needs --steps without a terminal, such as --steps firewall,ssh"
                .to_owned(),
        ));
    }
    let mut steps = Vec::new();
    for step in Step::ALL {
        let answer = input.visible(&format!("{}? [y/N] ", step.about()), "--steps")?;
        if matches!(answer.trim(), "y" | "Y" | "yes") {
            steps.push(step);
        }
    }
    Ok(steps)
}

/// What setup did, step by step.
#[derive(Default)]
struct Report {
    lines: Vec<(String, String)>,
    codes: Vec<String>,
    next: Vec<String>,
}

impl Report {
    fn done(&mut self, what: &str, how: &str) {
        self.lines.push((what.to_owned(), how.to_owned()));
    }

    fn next(&mut self, command: &str) {
        self.next.push(command.to_owned());
    }

    fn text(&self) -> String {
        let mut text = String::new();
        for (what, how) in &self.lines {
            let _ = writeln!(text, "{what}: {how}");
        }
        if !self.codes.is_empty() {
            text.push_str(
                "\nRecovery codes (shown once, each works once; keep them somewhere safe):\n",
            );
            for code in &self.codes {
                let _ = writeln!(text, "  {}", sanitize(code));
            }
        }
        if !self.next.is_empty() {
            text.push_str("\nNext:\n");
            for command in &self.next {
                let _ = writeln!(text, "  {command}");
            }
        }
        text
    }

    fn json(&self) -> serde_json::Value {
        let mut json = serde_json::json!({
            "steps": self.lines.iter()
                .map(|(what, how)| serde_json::json!({"step": what, "result": how}))
                .collect::<Vec<_>>(),
            "next": self.next,
        });
        if !self.codes.is_empty()
            && let Some(object) = json.as_object_mut()
        {
            object.insert("recovery_codes".to_owned(), serde_json::json!(self.codes));
        }
        json
    }
}

/// Writes a progress line to stderr, where prompts are too.
fn say(run: &mut Run<'_, '_, '_>, line: &str) {
    if !run.options.json {
        let _ = writeln!(run.io.stderr, "{line}");
    }
}

/// `failure`, saying which step refused and why it may have.
fn refused(step: &str, failure: Failure) -> Failure {
    let hint = match failure.code.as_str() {
        "conflict" if step == "ssh" => {
            "; SSH passwords stay on until a login has a key in authorized_keys"
        }
        "conflict" => "; see what waits with: rakitra audit list",
        "unauthorized" | "forbidden" => "; run this as root on the server: sudo -i",
        _ => "",
    };
    Failure {
        message: format!("{step}: {}{hint}", failure.message),
        ..failure
    }
}

/// One step of hardening.
fn harden(
    run: &mut Run<'_, '_, '_>,
    plan: &Plan,
    step: Step,
    report: &mut Report,
) -> Result<(), Failure> {
    say(run, &format!("{}...", step.about()));
    match step.api() {
        Some(api) => {
            let body = HardenRequest { step: api };
            run.call(&async |client| client.post_done(HOST_HARDEN_PATH, &body).await)
                .map_err(|failure| refused(step.name(), failure))?;
        }
        None => firewall(run, plan)?,
    }
    report.done(step.name(), "done");
    Ok(())
}

/// Loads the firewall, then keeps it once the person has checked that a
/// new SSH session still gets in.
fn firewall(run: &mut Run<'_, '_, '_>, plan: &Plan) -> Result<(), Failure> {
    let body = FirewallRequest {
        ssh_port: plan.ssh_port,
    };
    run.call(&async |client| client.post_done(HOST_FIREWALL_PATH, &body).await)
        .map_err(|failure| refused("firewall", failure))?;
    if !plan.confirm_firewall {
        let question = format!(
            "The firewall is loaded and is undone in 60 seconds. Open a NEW ssh session to \
             port {} now; if it gets in, press Enter here to keep the firewall: ",
            plan.ssh_port
        );
        run.input().visible(&question, "--confirm-firewall")?;
    }
    run.call(&async |client| client.post_empty_done(HOST_FIREWALL_CONFIRM_PATH).await)
        .map_err(|failure| {
            let late = failure.code == "conflict";
            let failure = refused("firewall", failure);
            if late {
                Failure {
                    message: format!(
                        "{}; the 60 seconds ran out and the firewall was undone: run setup again",
                        failure.message
                    ),
                    ..failure
                }
            } else {
                failure
            }
        })?;
    Ok(())
}

/// What the owner of the panel is, for the second factor.
struct Owner {
    username: String,
    /// The password just set, so that it is not asked again.
    password: Option<SecretString>,
}

/// The first owner: made when there is no user, the first of them
/// otherwise.
fn owner(
    run: &mut Run<'_, '_, '_>,
    admin: Option<&Username>,
    report: &mut Report,
) -> Result<Option<Owner>, Failure> {
    let raw = run
        .call(&async |client| client.get_raw(USERS_PATH).await)
        .map_err(|failure| refused("owner", failure))?;
    let users: Users = decode(&raw)?;
    if let Some(first) = users.users.first() {
        report.done("owner", &format!("{} exists", sanitize(&first.username)));
        return Ok(Some(Owner {
            username: first.username.clone(),
            password: None,
        }));
    }
    let username = if let Some(username) = admin {
        username.clone()
    } else {
        let typed = run.input().visible("First owner's username: ", "--admin")?;
        parse::<Username>(&typed, "USERNAME")?
    };
    let password = crate::users::new_password(&mut run.input(), &username)?;
    let body = NewUserRequest {
        role: None,
        username: username.to_string(),
        password: Secret::new(password.expose_secret().to_owned()),
    };
    run.call(&async |client| client.post_raw(USERS_PATH, &body).await)
        .map_err(|failure| refused("owner", failure))?;
    report.done("owner", &format!("created {username}"));
    Ok(Some(Owner {
        username: username.to_string(),
        password: Some(password),
    }))
}

/// Turns HTTPS certificates on once the CA's terms are agreed to: by the
/// flag, or by a typed yes. Never on its own.
fn certificates(
    run: &mut Run<'_, '_, '_>,
    matches: &ArgMatches,
    report: &mut Report,
) -> Result<(), Failure> {
    let (status, _) = acme::current(run).map_err(|failure| refused("certificates", failure))?;
    if let Some(ca) = status.ca {
        report.done(
            "certificates",
            &format!("already on, from {}", acme::ca_name(ca)),
        );
        return Ok(());
    }
    let agreed = matches.get_flag(acme::TERMS_FLAG) || (run.input().can_ask() && acme::asked(run)?);
    if !agreed {
        report.done("certificates", "off: the CA's terms were not agreed to");
        report.next("rakitra acme enable");
        return Ok(());
    }
    let staging = matches.get_flag("acme-staging");
    acme::agree(run, staging, matches.get_one::<String>("acme-email"))
        .map_err(|failure| refused("certificates", failure))?;
    report.done(
        "certificates",
        if staging {
            "turned on, from Let's Encrypt staging"
        } else {
            "turned on, from Let's Encrypt"
        },
    );
    Ok(())
}

/// Sets the panel's domain, unless it is that already.
fn panel_domain(
    run: &mut Run<'_, '_, '_>,
    host: &Hostname,
    report: &mut Report,
) -> Result<(), Failure> {
    // Root without a session may set the domain but not read it (401), and
    // setting the domain it already has changes nothing.
    let current = run.call(
        &async |client| match client.get_raw(PANEL_DOMAIN_PATH).await {
            Err(Error::Api {
                status: 401 | 404, ..
            }) => Ok(None),
            other => other.map(Some),
        },
    )?;
    if let Some(raw) = current {
        let shown: PanelDomain = decode(&raw)?;
        if shown.host == host.to_string() {
            report.done(
                "panel domain",
                &format!("already {}", sanitize(&shown.host)),
            );
            return Ok(());
        }
    }
    let body = PanelDomainRequest {
        host: host.to_string(),
    };
    run.call(&async |client| client.put_raw(PANEL_DOMAIN_PATH, &body).await)
        .map_err(|failure| refused("panel domain", failure))?;
    report.done("panel domain", &format!("set to {host}"));
    Ok(())
}

/// Says what the profile means for the panel's mode. The mode is not
/// switched here: public needs a certificate that a new domain does not
/// have yet.
fn panel_plan(
    run: &mut Run<'_, '_, '_>,
    profile: Profile,
    report: &mut Report,
) -> Result<(), Failure> {
    // Reading the panel needs a session, which root does not have on a new
    // server: that is no failure of the setup.
    let raw = run
        .call(&async |client| match client.get_raw(PANEL_PATH).await {
            Err(Error::Api { status: 401, .. }) => Ok(None),
            other => other.map(Some),
        })
        .map_err(|failure| refused("panel", failure))?;
    let Some(raw) = raw else {
        report.done("panel", "not checked: that needs a sign in");
        report.next("rakitra login");
        report.next(match profile {
            Profile::Standard => "rakitra panel mode public   (after its certificate is valid)",
            Profile::Strict | Profile::Custom => "rakitra panel status",
        });
        return Ok(());
    };
    let status: PanelStatus = decode(&raw)?;
    match (profile, status.mode) {
        (Profile::Standard, PanelMode::Private) => {
            report.done("panel", "private for now");
            if status.domain.is_none() {
                report.next("rakitra panel domain HOST");
            }
            report.next("rakitra panel status   (then, when the certificate is valid:)");
            report.next("rakitra panel mode public");
        }
        (Profile::Strict, PanelMode::Public) => {
            report.done("panel", "public; strict keeps it private");
            report.next("rakitra panel mode private");
        }
        (_, PanelMode::Public) => report.done("panel", "public"),
        (_, PanelMode::Private) => report.done("panel", "private"),
    }
    Ok(())
}

/// Enrolls the owner's second factor, at a terminal only.
fn second_factor(
    run: &mut Run<'_, '_, '_>,
    context: &Context,
    owner: Option<Owner>,
    report: &mut Report,
) -> Result<(), Failure> {
    let Some(owner) = owner else {
        return Ok(());
    };
    if !run.input().can_ask() {
        report.done("second factor", "not asked without a terminal");
        report.next("rakitra login   (then enroll the second factor in the panel)");
        return Ok(());
    }
    let address = run.address().clone();
    let password = match owner.password {
        Some(password) => password,
        None => run.input().secret(
            &format!("Password of {} (for the second factor): ", owner.username),
            "the password",
        )?,
    };
    let signed = request(context, &address, None, async |client| {
        client
            .post_raw(
                SESSION_PATH,
                &session::sign_in(&owner.username, &password, None),
            )
            .await
    });
    let raw = match signed {
        Ok(raw) => raw,
        Err(failure) if failure.code == "second_factor_required" => {
            report.done("second factor", "already set");
            return Ok(());
        }
        Err(failure) => return Err(refused("second factor", failure)),
    };
    let (_, token) = session::session_of(&raw)?;
    let enrolled = enroll(run, context, &address, &token);
    // The session made here is not kept: it ends with the setup, also when
    // the enrollment failed.
    let _ = request(context, &address, Some(token), async |client| {
        client.delete(SESSION_PATH).await
    });
    enrolled.map(|codes| {
        report.done("second factor", "enrolled");
        report.codes = codes;
    })
}

/// The enrollment itself: the secret is shown once, a code from the app
/// proves it was added, and the recovery codes follow.
fn enroll(
    run: &mut Run<'_, '_, '_>,
    context: &Context,
    address: &Address,
    token: &rakitra_client::SessionToken,
) -> Result<Vec<String>, Failure> {
    let started = request(context, address, Some(token.clone()), async |client| {
        client.post_empty_raw(TOTP_PATH).await
    })
    .map_err(|failure| refused("second factor", failure))?;
    let enrollment: TotpEnrollment = decode(&started)?;
    // Also with --json: the code asked for next cannot be had without it.
    let _ = writeln!(
        run.io.stderr,
        "Add this to an authenticator app, as a QR code or by typing it in:\n  {}",
        sanitize(&enrollment.otpauth_uri.expose())
    );
    let code = run
        .input()
        .secret("Code the app shows: ", "the TOTP code")?;
    let digits: String = code
        .expose_secret()
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let body = TotpConfirmation {
        code: Secret::new(digits),
    };
    let confirmed = request(context, address, Some(token.clone()), async |client| {
        client.put_raw(TOTP_PATH, &body).await
    })
    .map_err(|failure| refused("second factor", failure))?;
    let codes: RecoveryCodes = decode(&confirmed)?;
    Ok(codes.codes.into_iter().map(Secret::expose).collect())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
