//! The typed build request on `helper.sock` (ADR 0012).
//!
//! A build runs the app's own code, as the app's user, in a transient
//! systemd unit the helper starts. `rakitrad` names the app, the deployment,
//! the toolchain and the steps; the helper turns each step into a fixed
//! command line. Every value that reaches a command line is plain: no
//! character a shell, systemd's `$VAR` expansion or its `%` specifiers
//! would read differently.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use ctutils::CtEq as _;
use rakitra_core::{AppName, DeploymentId, GitBranch, GitToken, GitUrl, GitUsername};
use serde::{Deserialize, Serialize};

/// How long a whole build may run: every step together (ADR 0012).
pub const BUILD_TIME_LIMIT: Duration = Duration::from_mins(30);

/// How long fetching a Git repository may run, the clone and the helper's
/// checks of its size together (ADR 0011, amendment 3.5b).
pub const FETCH_TIME_LIMIT: Duration = Duration::from_mins(10);

/// The most steps one build has.
pub const MAX_BUILD_STEPS: usize = 8;

/// The longest toolchain directory name or Go package path.
const MAX_NAME_LEN: usize = 128;

/// What a build runs and for whom.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildSpec {
    /// The app, whose user runs the build.
    pub app: AppName,
    /// The deployment being built, which names its source directory.
    pub deployment: DeploymentId,
    /// The toolchain the steps use.
    pub toolchain: ToolchainDir,
    /// The steps, in order: at least one, at most [`MAX_BUILD_STEPS`].
    pub steps: BuildSteps,
}

/// Which repository to fetch, and for whom (ADR 0011, amendment 3.5b).
///
/// The helper clones the branch's last commit into the app's build cache, as
/// the app's user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FetchSpec {
    /// The app, whose user runs the clone.
    pub app: AppName,
    /// The deployment the source is fetched for, named in the helper's log
    /// when the fetch fails.
    pub deployment: DeploymentId,
    /// The repository: `https` only, without credentials.
    pub url: GitUrl,
    /// The branch whose last commit is fetched.
    pub branch: GitBranch,
    /// The credentials of a private repository, or `None` for a public one
    /// (ADR 0011, amendment 3.5d). Always present in the JSON, `null` when
    /// there are none.
    #[serde(deserialize_with = "Option::deserialize")]
    pub auth: Option<GitAuth>,
}

/// The user name and token git sends to a private repository, over HTTPS
/// only (ADR 0011, amendment 3.5d).
///
/// `Debug` never shows the token. Only the JSON sent to the helper holds it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitAuth {
    /// The user name; without `:`, so it cannot end early in a Basic
    /// credential.
    pub username: GitUsername,
    /// The token.
    #[serde(serialize_with = "serialize_token")]
    pub token: GitToken,
}

impl PartialEq for GitAuth {
    /// Compares the tokens too, in time that depends only on their lengths.
    fn eq(&self, other: &Self) -> bool {
        let tokens = self
            .token
            .expose_secret()
            .as_bytes()
            .ct_eq(other.token.expose_secret().as_bytes());
        self.username == other.username && tokens.to_bool()
    }
}

impl Eq for GitAuth {}

/// Writes the token itself, for the helper.
fn serialize_token<S: serde::Serializer>(
    token: &GitToken,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(token.expose_secret())
}

/// One step of a build. The helper fixes its command line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum BuildStep {
    /// `npm ci`.
    NpmCi,
    /// `npm run build`.
    NpmRunBuild,
    /// `go build -o .rakitra/app ./<package>`.
    GoBuild {
        /// The main package, or the module's root when `None`.
        #[serde(deserialize_with = "Option::deserialize")]
        package: Option<GoPackage>,
    },
}

/// The steps of a build: 1 to [`MAX_BUILD_STEPS`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct BuildSteps(Vec<BuildStep>);

impl BuildSteps {
    /// The steps, in order.
    #[must_use]
    pub fn as_slice(&self) -> &[BuildStep] {
        &self.0
    }
}

/// A build with no step, or more than [`MAX_BUILD_STEPS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a build has 1 to 8 steps")]
pub struct BadStepCount;

impl TryFrom<Vec<BuildStep>> for BuildSteps {
    type Error = BadStepCount;

    fn try_from(steps: Vec<BuildStep>) -> Result<Self, Self::Error> {
        if steps.is_empty() || steps.len() > MAX_BUILD_STEPS {
            return Err(BadStepCount);
        }
        Ok(Self(steps))
    }
}

impl<'de> Deserialize<'de> for BuildSteps {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The frame limit bounds the list before it is counted.
        let steps = Vec::<BuildStep>::deserialize(deserializer)?;
        Self::try_from(steps).map_err(serde::de::Error::custom)
    }
}

/// Why a string is not a toolchain directory name or a Go package path.
/// The messages never repeat the rejected input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseBuildNameError {
    /// Not `<name>@<major>.<minor>.<patch>`.
    #[error("a toolchain is named like node@24.24.0")]
    Toolchain,
    /// Not a relative path of plain names.
    #[error("a Go package is a relative path of letters, digits and ._-")]
    GoPackage,
}

/// A toolchain's directory under `/srv/rakitra/toolchains`, such as
/// `node@24.24.0`: a lowercase name, `@`, and three numbers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ToolchainDir(Box<str>);

impl ToolchainDir {
    /// The name, such as `node@24.24.0`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for ToolchainDir {
    type Err = ParseBuildNameError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let bad = ParseBuildNameError::Toolchain;
        if text.len() > MAX_NAME_LEN {
            return Err(bad);
        }
        let (name, version) = text.split_once('@').ok_or(bad)?;
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(bad);
        }
        let mut parts = version.split('.');
        for _ in 0..3 {
            let part = parts.next().ok_or(bad)?;
            if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad);
            }
        }
        if parts.next().is_some() {
            return Err(bad);
        }
        Ok(Self(text.into()))
    }
}

/// A Go package inside the source, such as `cmd/server`: names of letters,
/// digits and `._-` that start with a letter or digit and have no `..`, so
/// never a pattern such as `./...`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GoPackage(Box<str>);

impl GoPackage {
    /// The path, such as `cmd/server`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for GoPackage {
    type Err = ParseBuildNameError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        // A name starts with a letter or digit and has no `..`, so no
        // `./...` or `cmd/x...` pattern reaches `go build`.
        let plain = |part: &str| {
            part.starts_with(|c: char| c.is_ascii_alphanumeric())
                && !part.contains("..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        if text.len() > MAX_NAME_LEN || !text.split('/').all(plain) {
            return Err(ParseBuildNameError::GoPackage);
        }
        Ok(Self(text.into()))
    }
}

macro_rules! text_serde {
    ($type:ty, $what:literal) => {
        impl fmt::Display for $type {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl Serialize for $type {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $type {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = String::deserialize(deserializer)?;
                text.parse().map_err(|_| {
                    serde::de::Error::invalid_value(serde::de::Unexpected::Other("text"), &$what)
                })
            }
        }
    };
}

text_serde!(ToolchainDir, "a toolchain such as node@24.24.0");
text_serde!(GoPackage, "a Go package such as cmd/server");

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const DEPLOYMENT: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f";

    fn json(steps: &str) -> String {
        format!(
            r#"{{"app":"web","deployment":"{DEPLOYMENT}","toolchain":"node@24.24.0","steps":{steps}}}"#
        )
    }

    #[test]
    fn a_build_spec_has_the_documented_json_form() {
        let spec = BuildSpec {
            app: "web".parse().unwrap(),
            deployment: DEPLOYMENT.parse().unwrap(),
            toolchain: "node@24.24.0".parse().unwrap(),
            steps: vec![
                BuildStep::NpmCi,
                BuildStep::NpmRunBuild,
                BuildStep::GoBuild { package: None },
                BuildStep::GoBuild {
                    package: Some("cmd/server".parse().unwrap()),
                },
            ]
            .try_into()
            .unwrap(),
        };
        let text = json(
            r#"["npm_ci","npm_run_build",{"go_build":{"package":null}},{"go_build":{"package":"cmd/server"}}]"#,
        );
        assert_eq!(serde_json::to_string(&spec).unwrap(), text);
        assert_eq!(serde_json::from_str::<BuildSpec>(&text).unwrap(), spec);
        assert_eq!(spec.steps.as_slice().len(), 4);
        assert_eq!(spec.toolchain.to_string(), "node@24.24.0");
    }

    const FETCH: &str = r#"{"app":"web","deployment":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","url":"https://example.com/team/web.git","branch":"main","auth":AUTH}"#;

    fn fetch_json(auth: &str) -> String {
        FETCH.replace("AUTH", auth)
    }

    fn fetch_spec(auth: Option<GitAuth>) -> FetchSpec {
        FetchSpec {
            app: "web".parse().unwrap(),
            deployment: DEPLOYMENT.parse().unwrap(),
            url: "https://example.com/team/web.git".parse().unwrap(),
            branch: "main".parse().unwrap(),
            auth,
        }
    }

    fn auth(username: &str, token: &str) -> GitAuth {
        GitAuth {
            username: username.parse().unwrap(),
            token: token.parse().unwrap(),
        }
    }

    #[test]
    fn a_fetch_spec_has_the_documented_json_form() {
        let public = fetch_spec(None);
        let text = fetch_json("null");
        assert_eq!(serde_json::to_string(&public).unwrap(), text);
        assert_eq!(serde_json::from_str::<FetchSpec>(&text).unwrap(), public);

        let private = fetch_spec(Some(auth("x-access-token", r#"a:b/c"d\e"#)));
        let text = fetch_json(r#"{"username":"x-access-token","token":"a:b/c\"d\\e"}"#);
        assert_eq!(serde_json::to_string(&private).unwrap(), text);
        assert_eq!(serde_json::from_str::<FetchSpec>(&text).unwrap(), private);
    }

    #[test]
    fn a_fetch_spec_never_shows_its_token() {
        let spec = fetch_spec(Some(auth("bot", "ghp_secret")));

        let shown = format!("{spec:?}");

        assert!(!shown.contains("ghp_secret"), "{shown}");
        assert!(shown.contains("GitToken(..)"), "{shown}");
        assert!(shown.contains("bot"), "{shown}");
    }

    #[test]
    fn credentials_are_equal_only_with_the_same_name_and_token() {
        let one = auth("bot", "ghp_one");
        assert_eq!(one, one.clone());
        assert_ne!(one, auth("bot", "ghp_two"));
        assert_ne!(one, auth("other", "ghp_one"));
    }

    #[test]
    fn a_fetch_spec_refuses_credentials_its_types_refuse() {
        let long = "a".repeat(1025);
        let longest = "a".repeat(1024);
        assert!(
            serde_json::from_str::<FetchSpec>(&fetch_json(&format!(
                r#"{{"username":"bot","token":"{longest}"}}"#
            )))
            .is_ok()
        );
        for bad in [
            FETCH.replace(r#","auth":AUTH"#, ""),
            fetch_json("{}"),
            fetch_json(r#"{"token":"ghp"}"#),
            fetch_json(r#"{"username":"bot"}"#),
            fetch_json(r#"{"username":"bot","token":""}"#),
            fetch_json(r#"{"username":"bot","token":"ghp abc"}"#),
            fetch_json(r#"{"username":"bot","token":"ghp\nabc"}"#),
            fetch_json(&format!(r#"{{"username":"bot","token":"{long}"}}"#)),
            fetch_json(r#"{"username":"b:t","token":"ghp"}"#),
            fetch_json(r#"{"username":"","token":"ghp"}"#),
            fetch_json(r#"{"username":null,"token":"ghp"}"#),
            fetch_json(r#"{"username":"bot","token":"ghp","header":"x"}"#),
            fetch_json(r#""ghp""#),
        ] {
            let result = serde_json::from_str::<FetchSpec>(&bad);
            assert!(result.is_err(), "{bad} was accepted");
        }
    }

    #[test]
    fn a_build_has_1_to_8_steps() {
        assert!(serde_json::from_str::<BuildSpec>(&json("[]")).is_err());
        let eight = format!("[{}]", [r#""npm_ci""#; 8].join(","));
        assert!(serde_json::from_str::<BuildSpec>(&json(&eight)).is_ok());
        let nine = format!("[{}]", [r#""npm_ci""#; 9].join(","));
        let error = serde_json::from_str::<BuildSpec>(&json(&nine)).unwrap_err();
        assert!(error.to_string().contains("1 to 8 steps"), "{error}");
        assert_eq!(BuildSteps::try_from(Vec::new()), Err(BadStepCount));
    }

    #[test]
    fn a_build_spec_refuses_what_its_types_refuse() {
        let good = json(r#"[{"go_build":{"package":"cmd/server"}}]"#);
        for bad in [
            good.replace("cmd/server", "cmd/$HOME"),
            good.replace("cmd/server", "cmd/%n"),
            good.replace("cmd/server", "../etc"),
            good.replace("cmd/server", "/abs"),
            good.replace("cmd/server", "cmd//x"),
            good.replace("cmd/server", "cmd/./x"),
            good.replace("cmd/server", ""),
            good.replace(r#"{"package":"cmd/server"}"#, "{}"),
            good.replace(
                r#"{"package":"cmd/server"}"#,
                r#"{"package":"x","flags":"-x"}"#,
            ),
            good.replace("node@24.24.0", "node"),
            good.replace("node@24.24.0", "Node@24.24.0"),
            good.replace("node@24.24.0", "node@24.24"),
            good.replace("node@24.24.0", "node@24.24.0.1"),
            good.replace("node@24.24.0", "node@24.24.x"),
            good.replace("node@24.24.0", "node@24..0"),
            good.replace("node@24.24.0", "@24.24.0"),
            good.replace("node@24.24.0", "../node@1.2.3"),
            good.replace("node@24.24.0", "node@1234567890.1.1"),
            good.replace(r#""app":"web""#, r#""app":"Web""#),
            good.replace(DEPLOYMENT, "latest"),
            good.replace(r#""steps""#, r#""user":"root","steps""#),
            good.replace(r#"[{"go_build"#, r#"[{"shell":"x"},{"go_build"#),
        ] {
            let result = serde_json::from_str::<BuildSpec>(&bad);
            assert!(result.is_err(), "{bad} was accepted as {result:?}");
        }
    }

    #[test]
    fn names_have_their_limits() {
        let long_package = "a".repeat(MAX_NAME_LEN);
        assert!(long_package.parse::<GoPackage>().is_ok());
        assert!(format!("{long_package}a").parse::<GoPackage>().is_err());
        let toolchain = format!("{}@1.2.3", "a".repeat(MAX_NAME_LEN - 6));
        assert!(toolchain.parse::<ToolchainDir>().is_ok());
        assert!(format!("a{toolchain}").parse::<ToolchainDir>().is_err());
        let go: ToolchainDir = "go@1.27.5".parse().unwrap();
        assert_eq!(go.as_str(), "go@1.27.5");
        assert!("go@123456789.0.0".parse::<ToolchainDir>().is_ok());
        assert_eq!(
            "x".parse::<ToolchainDir>().unwrap_err().to_string(),
            "a toolchain is named like node@24.24.0"
        );
        for pattern in [
            "",
            ".",
            "..",
            "...",
            "./...",
            "cmd/...",
            "cmd/api...",
            "a..b",
            "cmd/.x",
            "cmd/-x",
            "cmd/_x",
            "/cmd",
            "cmd/",
            "cmd//x",
            "a b",
        ] {
            assert!(pattern.parse::<GoPackage>().is_err(), "{pattern}");
        }
        assert!("v1.2/x_y".parse::<GoPackage>().is_ok());
        let package: GoPackage = "cmd/web-1.v2_x".parse().unwrap();
        assert_eq!(
            (package.as_str(), package.to_string()),
            ("cmd/web-1.v2_x", "cmd/web-1.v2_x".to_owned())
        );
        assert_eq!(BUILD_TIME_LIMIT, Duration::from_mins(30));
    }
}
