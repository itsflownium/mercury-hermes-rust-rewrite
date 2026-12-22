use super::*;
use std::io;

pub(super) fn prepare(p: &SandboxPolicy, executable: &Path, root: &Path) -> Result<Command> {
    #[cfg(target_os = "macos")]
    let mut cmd = seatbelt(p, executable, root)?;
    #[cfg(not(target_os = "macos"))]
    let mut cmd = Command::new(executable);
    #[cfg(target_os = "linux")]
    let rules = landlock_rules(p, root)?;
    #[cfg(target_os = "linux")]
    let isolate = !p.network;
    let (memory, cpu, count) = (p.memory_bytes, p.cpu_seconds, p.processes);
    // SAFETY: Only direct kernel operations on inherited descriptors and copied
    // limits run in the child. No allocation, environment lookup, locks or logging.
    unsafe {
        cmd.pre_exec(move || {
            #[cfg(target_os = "linux")]
            linux_restrict(rules.as_ref(), isolate)?;
            macro_rules! limit {
                ($kind:expr,$value:expr) => {
                    if let Some(value) = $value {
                        let value = value as libc::rlim_t;
                        let limit = libc::rlimit {
                            rlim_cur: value,
                            rlim_max: value,
                        };
                        if libc::setrlimit($kind, &limit) != 0 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                };
            }
            limit!(libc::RLIMIT_CPU, cpu);
            limit!(libc::RLIMIT_AS, memory);
            limit!(libc::RLIMIT_NPROC, count);
            Ok(())
        });
    }
    Ok(cmd)
}

#[cfg(target_os = "linux")]
fn landlock_rules(p: &SandboxPolicy, root: &Path) -> Result<Option<std::os::fd::OwnedFd>> {
    use anyhow::Context;
    use landlock::{
        ABI, Access, AccessFs, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset, RulesetAttr,
        RulesetCreatedAttr,
    };
    if !p.filesystem {
        return Ok(None);
    }
    let read = AccessFs::from_read(ABI::V3);
    let all = AccessFs::from_all(ABI::V3);
    let mut rules = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(all)
        .context("Landlock unavailable")?
        .create()
        .context("Landlock unavailable")?;
    for dir in ["/usr", "/bin", "/sbin", "/lib", "/lib64"]
        .into_iter()
        .map(Path::new)
        .filter(|d| d.exists())
        .chain(p.read_only.iter().map(PathBuf::as_path))
    {
        ensure!(
            dir.is_dir() && dir.canonicalize()?.parent().is_some(),
            "Invalid read-only directory"
        );
        rules = rules.add_rule(PathBeneath::new(PathFd::new(dir)?, read))?;
    }
    rules = rules.add_rule(PathBeneath::new(
        PathFd::new(root)?,
        if p.writable_workspace { all } else { read },
    ))?;
    let fd: Option<std::os::fd::OwnedFd> = rules.into();
    Ok(Some(fd.context("Landlock unavailable")?))
}

#[cfg(target_os = "linux")]
fn linux_restrict(rules: Option<&std::os::fd::OwnedFd>, isolate: bool) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: No borrowed pointers are passed. The ruleset descriptor remains
    // owned by the pre-exec closure until exec closes it.
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return Err(io::Error::last_os_error());
        }
        if isolate && libc::unshare(libc::CLONE_NEWNET) != 0 {
            return Err(io::Error::last_os_error());
        }
        if let Some(fd) = rules
            && libc::syscall(libc::SYS_landlock_restrict_self, fd.as_raw_fd(), 0) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn seatbelt(p: &SandboxPolicy, executable: &Path, root: &Path) -> Result<Command> {
    use anyhow::Context;
    fn literal(path: &Path) -> Result<String> {
        let path = path.canonicalize()?;
        ensure!(
            path.is_dir() && path.parent().is_some(),
            "Invalid sandbox path"
        );
        let s = path.to_str().context("Sandbox path must be UTF-8")?;
        ensure!(!s.chars().any(char::is_control), "Invalid sandbox path");
        Ok(s.replace('\\', "\\\\").replace('"', "\\\""))
    }
    let mut profile = String::from(
        "(version 1)(deny default)(import \"dyld-support.sb\")(allow process-exec process-fork)(allow signal (target self))(allow sysctl-read mach-lookup file-map-executable process-info* mach-per-user-lookup)",
    );
    if p.network {
        profile.push_str("(allow network*)");
    }
    if p.filesystem {
        profile.push_str(r#"(allow file-read-metadata)(allow file-read* (subpath "/usr") (subpath "/bin") (subpath "/sbin") (subpath "/System") (subpath "/Library/Apple") (literal "/dev/null") (literal "/dev/urandom"))(allow file-write* (literal "/dev/null"))"#);
        for path in &p.read_only {
            profile.push_str(&format!(
                r#"(allow file-read* (subpath "{}"))"#,
                literal(path)?
            ));
        }
        let access = if p.writable_workspace {
            "file-read* file-write*"
        } else {
            "file-read*"
        };
        profile.push_str(&format!(
            r#"(allow {access} (subpath "{}"))"#,
            literal(root)?
        ));
    } else {
        profile.push_str("(allow file-read* file-write*)");
    }
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command.arg("-p").arg(profile).arg(executable);
    Ok(command)
}
