use super::*;

/// How long one git invocation in [`checkout_pinned`] may run before it is
/// killed. The fetch behind `inspect`/`install` is a single-pinned-SHA
/// shallow fetch; without a bound a hung remote holds the caller forever.
pub(super) const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

pub(super) const GIT_OUTPUT_BYTES: usize = 8192;

/// Continuously drain even after the retained prefix has reached its cap.
pub(super) fn drain_git_pipe(mut pipe: impl std::io::Read) -> std::io::Result<(Vec<u8>, bool)> {
    use std::io::Read as _;
    let mut retained = Vec::with_capacity(GIT_OUTPUT_BYTES);
    pipe.by_ref()
        .take(GIT_OUTPUT_BYTES as u64)
        .read_to_end(&mut retained)?;
    let discarded = std::io::copy(&mut pipe, &mut std::io::sink())?;
    Ok((retained, discarded != 0))
}

pub(super) fn git_pipe_reader(
    pipe: impl std::io::Read + Send + 'static,
) -> std::sync::mpsc::Receiver<std::io::Result<(Vec<u8>, bool)>> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = sender.send(drain_git_pipe(pipe));
    });
    receiver
}

pub(super) fn git_output(
    command: &mut Command,
    label: &str,
    timeout: std::time::Duration,
) -> Result<Vec<u8>> {
    let mut child = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("git is not available on this computer")?;
    let stdout = git_pipe_reader(child.stdout.take().expect("piped git stdout"));
    let stderr = git_pipe_reader(child.stderr.take().expect("piped git stderr"));
    let started = std::time::Instant::now();
    let remaining = || timeout.saturating_sub(started.elapsed());
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if !remaining().is_zero() => {
                std::thread::sleep(remaining().min(std::time::Duration::from_millis(25)));
            }
            status => {
                let _ = child.kill();
                let _ = child.wait();
                status.context("Could not wait for git")?;
                bail!("git {label} timed out");
            }
        }
    };
    let (stderr, _) = stderr
        .recv_timeout(remaining())
        .context("Could not finish reading git stderr")??;
    let stderr_text: String = String::from_utf8_lossy(&stderr)
        .trim()
        .chars()
        .take(500)
        .collect();
    ensure!(status.success(), "git {label} failed: {stderr_text}");

    let (stdout, truncated) = stdout
        .recv_timeout(remaining())
        .context("Could not finish reading git stdout")??;
    ensure!(!truncated, "git {label} returned too much output");
    Ok(stdout)
}

pub(super) fn checkout_pinned(staging: &Path, repo: &str, sha: &str) -> Result<()> {
    let git = |args: &[&str]| {
        git_output(
            Command::new("git")
                .args(["-c", "http.followRedirects=false"])
                .args(args)
                .current_dir(staging)
                .env("GIT_TERMINAL_PROMPT", "0"),
            args.first().copied().unwrap_or_default(),
            GIT_TIMEOUT,
        )
    };
    git(&["init", "-q"])?;
    let destination = git(&["ls-remote", "--get-url", "--", repo])?;
    ensure!(
        String::from_utf8_lossy(&destination).trim() == repo,
        "Git configuration rewrote the reviewed plugin repository URL"
    );
    git(&["fetch", "-q", "--no-tags", "--depth", "1", repo, sha])?;
    git(&["checkout", "-q", "--detach", "FETCH_HEAD"])?;
    let head = git(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    ensure!(
        String::from_utf8_lossy(&head).trim() == sha,
        "The fetched plugin did not match its exact commit pin"
    );
    Ok(())
}

pub(super) fn check_update_source(
    list: &[Installed],
    name: &str,
    pin: &PluginSource,
    expected: Option<&PluginSource>,
) -> Result<()> {
    let previous = list.iter().find(|p| p.name == name);
    if let Some(expected) = expected {
        ensure!(
            previous.is_some_and(|p| p.sha == expected.commit
                && p.provenance
                    .as_ref()
                    .is_some_and(|proof| proof.version == 1 && proof.source == *expected)),
            "The installed plugin changed while the automatic update was pending"
        );
    }
    if let Some(previous) = previous.and_then(|p| p.provenance.as_ref()) {
        ensure!(
            previous.source.same_location(pin),
            "The plugin source changed. Review the new source, then uninstall and reinstall to use it"
        );
    }
    Ok(())
}

pub(super) fn stage_tree(source: &Path, parent: &Path) -> Result<tempfile::TempDir> {
    fs::create_dir_all(parent)?;
    let checkout = tempfile::Builder::new()
        .prefix(".checkout-")
        .tempdir_in(parent)?;
    copy_tree(source, checkout.path())
        .context("Could not materialize the pinned plugin checkout")?;
    Ok(checkout)
}

pub(super) fn replace_tree(incoming: &Path, target: &Path) -> Result<Replaced> {
    let parent = target.parent().context("Invalid plugin folder")?;
    let backup = if target.try_exists()? {
        let dir = tempfile::Builder::new()
            .prefix(".previous-")
            .tempdir_in(parent)?;
        let retired = dir.path().join("checkout");
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_secs(if cfg!(windows) { 20 } else { 0 });
        loop {
            match fs::rename(target, &retired) {
                Ok(()) => break,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(250))
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "Could not move the previous plugin checkout at {}",
                            target.display()
                        )
                    });
                }
            }
        }
        Some(dir)
    } else {
        None
    };
    let mut replaced = Replaced {
        target: target.to_path_buf(),
        backup,
        replaced: false,
        finished: false,
    };
    if let Err(error) = fs::rename(incoming, target) {
        replaced
            .restore()
            .with_context(|| format!("The plugin update could not be published: {error}"))?;
        return Err(error).context("Could not publish the plugin update");
    }
    replaced.replaced = true;
    Ok(replaced)
}

pub(super) fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if entry.file_name() == ".git" || kind.is_symlink() {
            continue;
        }
        let dest = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &dest)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- package
