//! Resumable downloads that are only kept when their size and SHA-256 match the pinned values.
use anyhow::{Context, Result, ensure};
use reqwest::{Client, StatusCode, header::RANGE};
use ring::digest::{Context as Hasher, SHA256};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// Free space to leave after a download.
const DISK_RESERVE: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Asset {
    pub path: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

pub fn client() -> Result<Client> {
    Ok(Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .https_only(true)
        .build()?)
}

/// Fetch `asset` into `dir`, continuing an interrupted download. An intact file is left alone.
pub async fn fetch(
    client: &Client,
    base: &str,
    asset: &Asset,
    dir: &Path,
    progress: impl Fn(u64),
) -> Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let target = dir.join(asset.path);
    if length(&target)? == Some(asset.bytes) && verified(target.clone(), asset.sha256).await? {
        return Ok(target);
    }
    let part = dir.join(format!("{}.part", asset.path));
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".download.lock"))?;
    ensure!(
        fs2::FileExt::try_lock_exclusive(&lock).is_ok(),
        "Another download is already running"
    );
    let have = length(&part)?
        .filter(|have| *have <= asset.bytes)
        .unwrap_or(0);
    let free = fs2::available_space(dir)?;
    ensure!(
        free >= (asset.bytes - have).saturating_add(DISK_RESERVE),
        "Not enough disk space: {} needs {} MB more",
        asset.path,
        (asset.bytes - have)
            .saturating_add(DISK_RESERVE)
            .saturating_sub(free)
            / 1_000_000
    );
    if have < asset.bytes {
        receive(
            client,
            &format!("{base}/{}", asset.path),
            asset,
            &part,
            have,
            progress,
        )
        .await?;
    }
    if !verified(part.clone(), asset.sha256).await? {
        fs::remove_file(&part)?;
        anyhow::bail!(
            "{} did not match its expected checksum and was deleted",
            asset.path
        );
    }
    fs::rename(&part, &target)?;
    Ok(target)
}

async fn receive(
    client: &Client,
    url: &str,
    asset: &Asset,
    part: &Path,
    have: u64,
    progress: impl Fn(u64),
) -> Result<()> {
    let mut request = client.get(url);
    if have > 0 {
        request = request.header(RANGE, format!("bytes={have}-"));
    }
    let mut response = request
        .send()
        .await?
        .error_for_status()
        .context("The model download was refused")?;
    // A server that ignores the range sends the whole file again.
    let resumed = have > 0 && response.status() == StatusCode::PARTIAL_CONTENT;
    let mut received = if resumed { have } else { 0 };
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(resumed)
        .truncate(!resumed)
        .open(part)?;
    while let Some(chunk) = response
        .chunk()
        .await
        .context("The download was interrupted. Try again to continue it")?
    {
        received += chunk.len() as u64;
        ensure!(
            received <= asset.bytes,
            "{} is larger than expected",
            asset.path
        );
        file.write_all(&chunk)?;
        progress(received);
    }
    file.sync_all()?;
    ensure!(
        received == asset.bytes,
        "The download stopped early. Try again to continue it"
    );
    Ok(())
}

fn length(path: &Path) -> Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                meta.is_file(),
                "Expected a regular file at {}",
                path.display()
            );
            Ok(Some(meta.len()))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn verified(path: PathBuf, sha256: &'static str) -> Result<bool> {
    tokio::task::spawn_blocking(move || {
        let (mut file, mut hasher) = (File::open(path)?, Hasher::new(&SHA256));
        let mut buffer = vec![0; 1024 * 1024];
        loop {
            match file.read(&mut buffer)? {
                0 => break,
                count => hasher.update(&buffer[..count]),
            }
        }
        let digest: String = hasher
            .finish()
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok(digest == sha256)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    const BODY: &str = "abc";
    const ASSET: Asset = Asset {
        path: "model.gguf",
        bytes: 3,
        sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    };

    /// Answer one request with `body`, honoring a range when `ranges` is set.
    async fn serve(body: &'static str, ranges: bool) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
            let from = request
                .split("bytes=")
                .nth(1)
                .and_then(|rest| rest.split('-').next()?.parse().ok());
            let (status, body) = match from.filter(|_| ranges) {
                Some(from) => ("206 Partial Content", &body[from..]),
                None => ("200 OK", body),
            };
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            socket
                .write_all(format!("{head}{body}").as_bytes())
                .await
                .unwrap();
            request
        });
        (base, task)
    }

    async fn get(base: &str, dir: &Path) -> Result<PathBuf> {
        fetch(&Client::new(), base, &ASSET, dir, |_| {}).await
    }

    #[tokio::test]
    async fn an_interrupted_download_continues_and_an_intact_file_is_reused() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("model.gguf.part"), "a").unwrap();
        let (base, request) = serve(BODY, true).await;
        let path = get(&base, root.path()).await.unwrap();
        assert!(request.await.unwrap().contains("range: bytes=1-"));
        assert_eq!(fs::read_to_string(&path).unwrap(), BODY);
        assert!(!root.path().join("model.gguf.part").exists());
        assert_eq!(
            get("http://127.0.0.1:1", root.path()).await.unwrap(),
            path,
            "no request is needed"
        );
    }

    #[tokio::test]
    async fn a_server_without_ranges_restarts_the_file() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("model.gguf.part"), "a").unwrap();
        let (base, _) = serve(BODY, false).await;
        assert_eq!(
            fs::read_to_string(get(&base, root.path()).await.unwrap()).unwrap(),
            BODY
        );
    }

    #[tokio::test]
    async fn wrong_or_oversized_content_is_never_installed() {
        let root = tempfile::tempdir().unwrap();
        let (base, _) = serve("abd", true).await;
        assert!(
            get(&base, root.path())
                .await
                .unwrap_err()
                .to_string()
                .contains("checksum")
        );
        assert!(!root.path().join("model.gguf.part").exists());
        let (base, _) = serve("abcd", true).await;
        assert!(
            get(&base, root.path())
                .await
                .unwrap_err()
                .to_string()
                .contains("larger")
        );
        assert!(!root.path().join("model.gguf").exists());
    }

    #[tokio::test]
    async fn a_short_response_keeps_what_arrived() {
        let root = tempfile::tempdir().unwrap();
        let (base, _) = serve("ab", true).await;
        assert!(
            get(&base, root.path())
                .await
                .unwrap_err()
                .to_string()
                .contains("stopped early")
        );
        assert_eq!(
            fs::read_to_string(root.path().join("model.gguf.part")).unwrap(),
            "ab"
        );
    }
}
