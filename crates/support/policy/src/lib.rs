//! Process-wide administrator policy. Unreadable or untrusted policy blocks protected actions.
use anyhow::{Context, Result, ensure};
use regex::RegexSet;
use serde::Deserialize;
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::OnceLock,
};
use url::Url;
mod budget;
pub use budget::{reserve, scope};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct File {
    allowed_providers: Option<Vec<String>>,
    allowed_tools: Option<Vec<String>>,
    denied_tools: Vec<String>,
    require_approval: Vec<String>,
    forbidden_commands: Vec<String>,
    sandbox: Option<mercury_sandbox::SandboxPolicy>,
    budget: Option<budget::Limits>,
}

pub struct Policy {
    rules: File,
    providers: Option<Vec<Url>>,
    forbidden: RegexSet,
}

fn base(raw: &str) -> Result<Url> {
    let mut url = Url::parse(raw).context("Invalid provider origin in policy")?;
    ensure!(
        matches!(url.scheme(), "https" | "http")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Invalid provider base URL"
    );
    if !url.path().ends_with('/') {
        url.path_segments_mut()
            .ok()
            .context("Invalid path")?
            .push("");
    }
    Ok(url)
}
fn listed(names: &[String], name: &str) -> bool {
    names.iter().any(|n| n == name || n == "*")
}

impl Policy {
    fn parse(bytes: &[u8]) -> Result<Self> {
        let rules: File = toml::from_str(std::str::from_utf8(bytes)?)
            .map_err(|_| anyhow::anyhow!("Invalid policy TOML"))?;
        let providers = rules
            .allowed_providers
            .as_ref()
            .map(|items| items.iter().map(|s| base(s)).collect::<Result<Vec<_>>>())
            .transpose()?;
        let forbidden = RegexSet::new(&rules.forbidden_commands)
            .map_err(|_| anyhow::anyhow!("Invalid forbidden command pattern"))?;
        if let Some(budget) = &rules.budget {
            budget.validate()?;
        }
        if let Some(sandbox) = &rules.sandbox {
            sandbox.validate()?;
        }
        Ok(Self {
            rules,
            providers,
            forbidden,
        })
    }
    pub fn provider(&self, url: &str) -> Result<()> {
        if let Some(allowed) = &self.providers {
            ensure!(
                allowed.contains(&base(url)?),
                "Provider base URL denied by administrator policy"
            );
        }
        Ok(())
    }
    pub fn tool(&self, name: &str) -> Result<()> {
        ensure!(
            !listed(&self.rules.denied_tools, name)
                && self
                    .rules
                    .allowed_tools
                    .as_ref()
                    .is_none_or(|names| listed(names, name)),
            "Tool denied by administrator policy"
        );
        Ok(())
    }
    pub fn approval(&self, name: &str) -> bool {
        listed(&self.rules.require_approval, name)
    }
    pub fn command(&self, text: &str) -> Result<()> {
        ensure!(
            !self.forbidden.is_match(text),
            "Command denied by administrator policy"
        );
        Ok(())
    }
    pub fn sandbox(&self) -> Option<&mercury_sandbox::SandboxPolicy> {
        self.rules.sandbox.as_ref()
    }
    pub fn require_unrestricted(&self) -> Result<()> {
        ensure!(
            self.sandbox().is_none(),
            "This launch cannot enforce the required sandbox"
        );
        Ok(())
    }
    pub fn restricted_host(&self) -> Result<()> {
        self.require_unrestricted()?;
        ensure!(
            self.rules.forbidden_commands.is_empty(),
            "Host execution disabled by command policy"
        );
        Ok(())
    }
}

fn system_path() -> PathBuf {
    if let Some(path) = option_env!("MERCURY_SYSTEM_POLICY_PATH") {
        return path.into();
    }
    if cfg!(target_os = "macos") {
        "/Library/Application Support/Mercury/mercury-policy.toml".into()
    } else if cfg!(windows) {
        r"C:\ProgramData\Mercury\mercury-policy.toml".into()
    } else {
        "/etc/mercury/mercury-policy.toml".into()
    }
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    file.take(65537).read_to_end(&mut bytes)?;
    if bytes.len() > 65536 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

fn load(system: &Path, local: Option<PathBuf>, key: Option<&str>) -> Result<Policy> {
    ensure!(
        system.is_absolute(),
        "Expected absolute system configuration path"
    );
    let path = match fs::symlink_metadata(system) {
        Ok(_) => system.to_owned(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => match local {
            Some(path) => path,
            None if key.is_none() => return Policy::parse(b""),
            None => anyhow::bail!("Signed policy required"),
        },
        Err(error) => return Err(error.into()),
    };
    ensure!(path.is_absolute(), "Expected absolute policy path");
    let bytes = read(&path)?;
    if let Some(hex) = key {
        ensure!(hex.is_ascii() && hex.len() == 64, "Invalid policy key");
        let key = (0..64)
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
            .collect::<Result<Vec<_>, _>>()?;
        let mut signature = path.into_os_string();
        signature.push(".sig");
        ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
            .verify(&bytes, &read(Path::new(&signature))?)
            .map_err(|_| anyhow::anyhow!("Invalid policy signature"))?;
    }
    Policy::parse(&bytes)
}

pub fn current() -> Result<&'static Policy> {
    static POLICY: OnceLock<Result<Policy, String>> = OnceLock::new();
    POLICY
        .get_or_init(|| {
            load(
                &system_path(),
                std::env::var_os("MERCURY_POLICY_PATH").map(PathBuf::from),
                option_env!("MERCURY_POLICY_PUBLIC_KEY_HEX"),
            )
            .map_err(|_| "Administrator policy could not be read or verified".to_owned())
        })
        .as_ref()
        .map_err(|message| anyhow::anyhow!("{message}"))
}
pub fn sandbox_status() -> mercury_sandbox::Status {
    match current() {
        Ok(policy) => mercury_sandbox::status(policy.sandbox()),
        Err(_) => mercury_sandbox::Status::blocked(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mandatory_policy_precedes_local_settings() -> Result<()> {
        let root = tempfile::tempdir()?;
        let system = root.path().join("system.toml");
        let local = root.path().join("local.toml");
        fs::write(&local, "")?;
        fs::write(
            &system,
            r#"
allowed_providers=["https://example.org/v1/"]
allowed_tools=["read_file","patch"]
denied_tools=["patch"]
require_approval=["read_file"]
forbidden_commands=["(?i)shutdown"]
"#,
        )?;
        let p = load(&system, Some(local.clone()), None)?;
        p.provider("https://EXAMPLE.org:443/v1")?;
        for url in [
            "https://elsewhere.example/v1",
            "https://example.org/v11",
            "https://example.org/v1?x",
            "http://example.org/v1",
        ] {
            assert!(p.provider(url).is_err());
        }
        p.tool("read_file")?;
        assert!(p.approval("read_file") && p.tool("patch").is_err() && p.tool("other").is_err());
        assert!(p.command("Shutdown").is_err());
        fs::write(&system, "allowd_tools=[]")?;
        assert!(load(&system, Some(local), None).is_err());
        Ok(())
    }
    #[test]
    fn signed_policy_is_required_when_key_is_pinned() -> Result<()> {
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let root = tempfile::tempdir()?;
        let path = root.path().join("policy.toml");
        let pair = Ed25519KeyPair::from_seed_unchecked(&[42; 32]).unwrap();
        let hex = pair
            .public_key()
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let check = || load(&path, None, Some(&hex));
        assert!(check().is_err());
        fs::write(&path, b"")?;
        assert!(check().is_err());
        fs::write(path.with_extension("toml.sig"), pair.sign(b"").as_ref())?;
        check()?;
        fs::write(&path, "denied_tools=[]")?;
        assert!(check().is_err());
        Ok(())
    }
}
