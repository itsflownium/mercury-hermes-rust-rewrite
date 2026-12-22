//! Opt-in child-process confinement. A required but unavailable control prevents spawn.
use anyhow::{Result, ensure};
use process_wrap::tokio::CommandWrap;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::process::Command;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SandboxPolicy {
    pub read_only: Vec<PathBuf>,
    pub filesystem: bool,
    pub writable_workspace: bool,
    pub network: bool,
    pub memory_bytes: Option<u64>,
    pub cpu_seconds: Option<u32>,
    pub processes: Option<u32>,
    pub restrict_ui: bool,
}

impl Default for SandboxPolicy {
    fn default() -> Self {
        Self {
            read_only: vec![],
            filesystem: true,
            writable_workspace: true,
            network: false,
            memory_bytes: None,
            cpu_seconds: None,
            processes: None,
            restrict_ui: false,
        }
    }
}
impl SandboxPolicy {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.read_only
                .iter()
                .all(|p| p.is_absolute() && p.parent().is_some()),
            "Expected absolute read-only roots"
        );
        ensure!(
            self.filesystem || self.read_only.is_empty(),
            "Read-only roots require filesystem confinement"
        );
        ensure!(
            self.cpu_seconds != Some(0)
                && self.memory_bytes != Some(0)
                && self.processes != Some(0),
            "Invalid sandbox limits"
        );
        Ok(())
    }
    fn supported(&self) -> bool {
        #[cfg(windows)]
        {
            return self.network
                && !self.filesystem
                && (self.restrict_ui
                    || self.memory_bytes.is_some()
                    || self.cpu_seconds.is_some()
                    || self.processes.is_some());
        }
        #[cfg(unix)]
        {
            !self.restrict_ui
                && (cfg!(target_os = "linux") || cfg!(target_os = "macos"))
                && (!cfg!(target_os = "macos") || Path::new("/usr/bin/sandbox-exec").is_file())
                && (self.filesystem
                    || !self.network
                    || self.memory_bytes.is_some()
                    || self.cpu_seconds.is_some()
                    || self.processes.is_some())
        }
    }
}
#[derive(Serialize)]
pub struct Status {
    pub backend: &'static str,
    pub state: &'static str,
    pub filesystem: bool,
    pub network_deny: bool,
    pub resource_limits: bool,
    pub ui_restrictions: bool,
}
impl Status {
    pub fn blocked() -> Self {
        Self {
            backend: "unknown",
            state: "blocked",
            filesystem: false,
            network_deny: false,
            resource_limits: false,
            ui_restrictions: false,
        }
    }
}
pub fn status(policy: Option<&SandboxPolicy>) -> Status {
    let backend = if cfg!(target_os = "macos") {
        "seatbelt"
    } else if cfg!(target_os = "linux") {
        "landlock"
    } else if cfg!(windows) {
        "job_object"
    } else {
        "unsupported"
    };
    let Some(p) = policy else {
        return Status {
            backend,
            state: "off",
            ..Status::blocked()
        };
    };
    Status {
        backend,
        state: if p.supported() { "required" } else { "blocked" },
        filesystem: p.filesystem,
        network_deny: !p.network,
        resource_limits: p.cpu_seconds.is_some()
            || p.processes.is_some()
            || p.memory_bytes.is_some(),
        ui_restrictions: p.restrict_ui,
    }
}

/// The terminal may select a subdirectory but never the sandbox boundary.
pub fn terminal(
    policy: Option<&SandboxPolicy>,
    executable: &Path,
    workspace: &Path,
    cwd: &Path,
) -> Result<Command> {
    let Some(policy) = policy else {
        let mut command = Command::new(executable);
        command.current_dir(cwd);
        return Ok(command);
    };
    let directory = terminal_directory(workspace, cwd)?;
    let mut command = launch(Some(policy), executable, workspace, false)?;
    ensure!(
        workspace.canonicalize()? == workspace,
        "Sandbox workspace changed"
    );
    command.current_dir(directory);
    Ok(command)
}

fn terminal_directory(workspace: &Path, cwd: &Path) -> Result<PathBuf> {
    let directory = cwd.canonicalize()?;
    ensure!(
        workspace.canonicalize()? == workspace
            && directory.starts_with(workspace)
            && directory.is_dir(),
        "Terminal working directory must be inside the bound sandbox workspace"
    );
    Ok(directory)
}

/// Build every argument before fork. The original executable and arguments never
/// become part of a shell expression. Plugin working directories are read-only.
pub fn launch(
    policy: Option<&SandboxPolicy>,
    executable: &Path,
    cwd: &Path,
    plugin: bool,
) -> Result<Command> {
    let Some(p) = policy else {
        return Ok(Command::new(executable));
    };
    p.validate()?;
    ensure!(
        p.supported(),
        "A required sandbox control is unavailable on this host"
    );
    let root = cwd.canonicalize()?;
    ensure!(
        root.parent().is_some() && root.is_dir(),
        "Invalid sandbox root"
    );
    let mut p = p.clone();
    if plugin {
        p.writable_workspace = false;
    }
    #[cfg(unix)]
    let mut command = unix::prepare(&p, executable, &root)?;
    #[cfg(windows)]
    let mut command = {
        ensure!(
            !plugin,
            "Plugin host cannot enforce this Windows job policy"
        );
        Command::new(executable)
    };
    command.current_dir(&root).env_clear();
    Ok(command)
}

/// Apply after the caller has assembled its normal environment and before its job wrapper.
pub fn restrict(policy: Option<&SandboxPolicy>, cmd: &mut CommandWrap) -> Result<()> {
    let Some(p) = policy else { return Ok(()) };
    ensure!(p.supported(), "Sandbox unavailable");
    scrub(cmd.command_mut());
    #[cfg(windows)]
    cmd.wrap(windows::Limit(p.clone()));
    Ok(())
}
pub fn scrub(cmd: &mut Command) {
    cmd.env_clear();
    #[cfg(unix)]
    cmd.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LANG", "C");
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", &root)
            .env("PATH", PathBuf::from(root).join("System32"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_and_unsupported_requirements_are_explicit() {
        assert_eq!(status(None).state, "off");
        let p = SandboxPolicy {
            restrict_ui: true,
            ..Default::default()
        };
        assert_eq!(status(Some(&p)).state, "blocked");
        assert!(launch(Some(&p), Path::new("unused"), Path::new("."), false).is_err());
        assert!(
            SandboxPolicy {
                processes: Some(0),
                ..p
            }
            .validate()
            .is_err()
        );
    }
    #[test]
    fn workdir_cannot_extend_the_workspace() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = temp.path().canonicalize()?;
        let workspace = parent.join("project");
        let nested = workspace.join("nested");
        let other = parent.join("project-other");
        std::fs::create_dir_all(&nested)?;
        std::fs::create_dir(&other)?;
        assert_eq!(terminal_directory(&workspace, &nested)?, nested);
        assert!(terminal_directory(&workspace, &nested.join("../..")).is_err());
        assert!(terminal_directory(&workspace, &other).is_err());
        assert!(terminal(None, Path::new("unused"), &workspace, &other).is_ok());
        #[cfg(unix)]
        {
            let link = workspace.join("outside");
            std::os::unix::fs::symlink(&other, &link)?;
            assert!(terminal_directory(&workspace, &link).is_err());
            std::fs::rename(&workspace, parent.join("previous"))?;
            std::os::unix::fs::symlink(&other, &workspace)?;
            assert!(terminal_directory(&workspace, &workspace).is_err());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn isolation_applies_to_descendants() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let workspace = temp.path().join("project");
        std::fs::create_dir(&workspace)?;
        std::fs::write(temp.path().join("private"), "outside")?;
        let p = SandboxPolicy {
            network: true,
            ..Default::default()
        };
        let workspace = workspace.canonicalize()?;
        let mut cmd = match terminal(Some(&p), Path::new("/bin/sh"), &workspace, &workspace) {
            Ok(cmd) => cmd,
            #[cfg(target_os = "linux")]
            Err(e) if e.to_string().contains("Landlock unavailable") => return Ok(()),
            Err(e) => return Err(e),
        };
        scrub(&mut cmd);
        let out=cmd.arg("-c").arg("/bin/sh -c 'echo allowed > inside && ! cat ../private && ! echo denied > ../outside'").output().await?;
        assert!(out.status.success(), "{out:?}");
        assert!(workspace.join("inside").is_file());
        assert!(!temp.path().join("outside").exists());
        Ok(())
    }
}
