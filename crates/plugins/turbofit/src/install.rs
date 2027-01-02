//! Install the pinned llama.cpp server from its official release.
use crate::{
    download::Asset,
    hardware::Backend,
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::Client;
use std::{
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
};

pub const VERSION: &str = "b13895";
const RELEASES: &str = "https://github.com/ggml-org/llama.cpp/releases/download/b13895";
/// Far more than any release unpacks to, so a damaged archive cannot fill the disk.
const MAX_UNPACKED: u64 = 4 * 1024 * 1024 * 1024;

fn packages(os: &str, arch: &str, backend: Option<Backend>) -> Option<&'static [Asset]> {
    Some(match (os, arch, backend) {
        ("macos", "aarch64", Some(Backend::Metal)) => &[Asset {
            path: "llama-b13895-bin-macos-arm64.tar.gz",
            bytes: 18000338,
            sha256: "64fbdb46d3868fc7782ecd2f1e4e17d6002773afa1a6c900b7d7fef910c90fc1",
        }],
        ("linux", "x86_64", Some(Backend::Cuda)) => &[
            Asset {
                path: "llama-b13895-bin-ubuntu-cuda-12.8-x64.tar.gz",
                bytes: 245921624,
                sha256: "1fc64cc5bdc1d241acf3b6fd7cb8222c35f7b1e608755905f0bfcf444d115d93",
            },
            Asset {
                path: "cudart-llama-b13895-bin-ubuntu-cuda-12.8-x64.tar.gz",
                bytes: 594379768,
                sha256: "e734aab80209c0b64e6221a5166f9318a69bfc48122348db9deb61438f37afa7",
            },
        ],
        ("linux", "aarch64", Some(Backend::Cuda)) => &[
            Asset {
                path: "llama-b13895-bin-ubuntu-cuda-13.5-arm64.tar.gz",
                bytes: 224822965,
                sha256: "001368a35a492e3e2cbacbc5f03ed0f65ca324261c6af532d5537d19f268aa2f",
            },
            Asset {
                path: "cudart-llama-b13895-bin-ubuntu-cuda-13.5-arm64.tar.gz",
                bytes: 559873936,
                sha256: "4da4d1ef730e62ad92150675af571d5424e746e8622ef89faae58a4fd9baa616",
            },
        ],
        ("linux", "x86_64", Some(Backend::Rocm | Backend::Vulkan)) => &[Asset {
            path: "llama-b13895-bin-ubuntu-vulkan-x64.tar.gz",
            bytes: 33147330,
            sha256: "f17b1e82308365ed0a097a7737816b80e0fde820843edd4412f9ae25b11dee75",
        }],
        ("linux", "aarch64", Some(Backend::Rocm | Backend::Vulkan)) => &[Asset {
            path: "llama-b13895-bin-ubuntu-vulkan-arm64.tar.gz",
            bytes: 28558385,
            sha256: "2e27a8378ecd39221058e6ddb20d53bc8bdb7a0bc465f4a3ee4bcbb22b56cd26",
        }],
        ("linux", "x86_64", None) => &[Asset {
            path: "llama-b13895-bin-ubuntu-x64.tar.gz",
            bytes: 24937604,
            sha256: "81ceae9d635a396eb11a4e4d57249a70f5a59861aa32b8f43ff191abae753ae3",
        }],
        ("linux", "aarch64", None) => &[Asset {
            path: "llama-b13895-bin-ubuntu-arm64.tar.gz",
            bytes: 20365911,
            sha256: "93bfb9d08bb6fe02f9434aed0e5a017cb89d4ae7da1f1017477b5e3bfc61b706",
        }],
        ("windows", "x86_64", Some(Backend::Cuda)) => &[
            Asset {
                path: "llama-b13895-bin-win-cuda-12.4-x64.zip",
                bytes: 394650831,
                sha256: "a01e1f985126810ec4fa047671e15d94a0c329ab8982a23214714c0cf077388f",
            },
            Asset {
                path: "cudart-llama-bin-win-cuda-12.4-x64.zip",
                bytes: 391443627,
                sha256: "8c79a9b226de4b3cacfd1f83d24f962d0773be79f1e7b75c6af4ded7e32ae1d6",
            },
        ],
        ("windows", "x86_64", Some(Backend::Vulkan)) => &[Asset {
            path: "llama-b13895-bin-win-vulkan-x64.zip",
            bytes: 31271768,
            sha256: "6ac73346eb5f5f1b561ea5e15e33f1db6199ea00d85c093d8ba399024a752c40",
        }],
        ("windows", "x86_64", None) => &[Asset {
            path: "llama-b13895-bin-win-cpu-x64.zip",
            bytes: 27846400,
            sha256: "9e87a9f60fbe5dede619faf3e40b4926008b3c6f6c8e9438ec98ce192b1e9fe4",
        }],
        ("windows", "aarch64", None) => &[Asset {
            path: "llama-b13895-bin-win-cpu-arm64.zip",
            bytes: 15674744,
            sha256: "06622ab3aff65531f51c9c359013c6df919951a8e369caaa3035b5012bcf4226",
        }],
        _ => return None,
    })
}

/// Return the server program, downloading and unpacking it on first use.
pub async fn server(
    client: &Client,
    root: &Path,
    os: &str,
    arch: &str,
    backend: Option<Backend>,
    progress: impl Fn(u64),
) -> Result<PathBuf> {
    let assets = packages(os, arch, backend)
        .context("llama.cpp has no ready-made build for this computer")?;
    install(client, RELEASES, assets, root, os, progress).await
}

async fn install(
    client: &Client,
    base: &str,
    assets: &[Asset],
    root: &Path,
    os: &str,
    progress: impl Fn(u64),
) -> Result<PathBuf> {
    let name = if os == "windows" {
        "llama-server.exe"
    } else {
        "llama-server"
    };
    let kind = assets
        .first()
        .context("No package")?
        .path
        .trim_end_matches(".tar.gz")
        .trim_end_matches(".zip");
    let target = root.join(kind);
    if target.join(name).is_file() {
        return Ok(target.join(name));
    }
    // Unpack beside the final folder, so an interrupted install is never mistaken for a finished one.
    let staging = root.join(format!("{kind}.partial"));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    let downloads = root.join("downloads");
    let mut archives = Vec::new();
    for asset in assets {
        archives.push(download::fetch(client, base, asset, &downloads, &progress).await?);
    }
    fs::create_dir_all(&staging)?;
    let (from, into) = (archives.clone(), staging.clone());
    tokio::task::spawn_blocking(move || from.iter().try_for_each(|archive| unpack(archive, &into)))
        .await??;
    ensure!(
        staging.join(name).is_file(),
        "The llama.cpp package has no server program"
    );
    if target.exists() {
        fs::remove_dir_all(&target)?;
    }
    fs::rename(&staging, &target)?;
    for archive in archives {
        fs::remove_file(archive)?;
    }
    Ok(target.join(name))
}

fn unpack(archive: &Path, into: &Path) -> Result<()> {
    let name = archive.to_string_lossy();
    let file = File::open(archive)?;
    if name.ends_with(".zip") {
        unpack_zip(file, into)
    } else {
        unpack_tar(file, into)
    }
}

/// Releases are flat apart from one top folder, which is dropped. Anything else is refused.
fn flat_name(path: &Path) -> Result<Option<PathBuf>> {
    let parts: Vec<_> = path
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect();
    match parts[..] {
        [Component::Normal(name)] | [Component::Normal(_), Component::Normal(name)] => {
            Ok(Some(name.into()))
        }
        [] => Ok(None),
        _ => bail!(
            "Unexpected path in the llama.cpp package: {}",
            path.display()
        ),
    }
}

fn unpack_tar(file: File, into: &Path) -> Result<()> {
    let mut left = MAX_UNPACKED;
    for entry in tar::Archive::new(flate2::read::GzDecoder::new(file)).entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            continue;
        }
        let Some(name) = flat_name(&entry.path()?)? else {
            continue;
        };
        left = left
            .checked_sub(entry.size())
            .context("The llama.cpp package is too large")?;
        if kind.is_symlink() {
            let link = entry.link_name()?.context("A link has no target")?;
            // Library links must point at a file in the same folder.
            ensure!(
                link.components().count() == 1 && flat_name(&link)?.is_some(),
                "Unexpected link in the llama.cpp package"
            );
            make_link(&link, &into.join(name))?;
        } else {
            ensure!(kind.is_file(), "Unexpected entry in the llama.cpp package");
            entry.unpack(into.join(name))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn make_link(link: &Path, at: &Path) -> Result<()> {
    Ok(std::os::unix::fs::symlink(link, at)?)
}
#[cfg(not(unix))]
fn make_link(_: &Path, _: &Path) -> Result<()> {
    bail!("Links are not expected on this system")
}

fn unpack_zip(file: File, into: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(file)?;
    let mut left = MAX_UNPACKED;
    for at in 0..archive.len() {
        let mut entry = archive.by_index(at)?;
        if entry.is_dir() {
            continue;
        }
        let path = entry
            .enclosed_name()
            .context("Unexpected path in the llama.cpp package")?;
        let Some(name) = flat_name(&path)? else {
            continue;
        };
        left = left
            .checked_sub(entry.size())
            .context("The llama.cpp package is too large")?;
        io::copy(&mut entry, &mut File::create(into.join(name))?)?;
    }
    Ok(())
}

pub mod download {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};

    fn archive(path: &Path, files: &[(&str, &str)], link: Option<(&str, &str)>) {
        let mut tar = tar::Builder::new(GzEncoder::new(
            File::create(path).unwrap(),
            Compression::fast(),
        ));
        for (name, body) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o755);
            header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            header.set_cksum();
            tar.append(&header, body.as_bytes()).unwrap();
        }
        if let Some((name, target)) = link {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            tar.append_link(&mut header, name, target).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_release_unpacks_flat_with_its_library_links() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("a.tar.gz");
        archive(
            &path,
            &[
                ("llama-b1/llama-server", "server"),
                ("llama-b1/lib.1.so", "lib"),
            ],
            Some(("llama-b1/lib.so", "lib.1.so")),
        );
        let into = tempfile::tempdir().unwrap();
        unpack(&path, into.path()).unwrap();
        assert_eq!(
            fs::read_to_string(into.path().join("llama-server")).unwrap(),
            "server"
        );
        assert_eq!(
            fs::read_to_string(into.path().join("lib.so")).unwrap(),
            "lib"
        );
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(
            fs::metadata(into.path().join("llama-server"))
                .unwrap()
                .permissions()
                .mode()
                & 0o100,
            0
        );
    }

    #[test]
    fn paths_and_links_cannot_leave_the_folder() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("a.tar.gz");
        for name in ["../evil", "a/../evil", "a/b/c"] {
            archive(&path, &[(name, "x")], None);
            assert!(
                unpack(&path, tempfile::tempdir().unwrap().path()).is_err(),
                "{name}"
            );
        }
        for target in ["../evil", "/etc/passwd"] {
            archive(&path, &[], Some(("a/link", target)));
            assert!(
                unpack(&path, tempfile::tempdir().unwrap().path()).is_err(),
                "{target}"
            );
        }
        assert!(!root.path().join("evil").exists());
    }

    #[test]
    fn supported_computers_have_a_pinned_package() {
        for (os, arch, backend) in [
            ("macos", "aarch64", Some(Backend::Metal)),
            ("linux", "x86_64", Some(Backend::Cuda)),
            ("linux", "x86_64", Some(Backend::Rocm)),
            ("linux", "aarch64", None),
            ("windows", "x86_64", Some(Backend::Cuda)),
            ("windows", "x86_64", Some(Backend::Vulkan)),
        ] {
            let assets = packages(os, arch, backend).unwrap();
            assert!(
                assets
                    .iter()
                    .all(|asset| asset.sha256.len() == 64 && asset.path.contains("llama"))
            );
            assert_eq!(
                assets.len(),
                if backend == Some(Backend::Cuda) { 2 } else { 1 }
            );
        }
        assert!(packages("macos", "x86_64", None).is_none());
        assert!(RELEASES.ends_with(VERSION));
    }

    #[tokio::test]
    async fn an_installed_server_is_reused_without_a_request() {
        const ASSET: Asset = Asset {
            path: "llama-x.tar.gz",
            bytes: 1,
            sha256: "",
        };
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("llama-x")).unwrap();
        fs::write(root.path().join("llama-x/llama-server"), "").unwrap();
        let found = install(
            &Client::new(),
            "http://127.0.0.1:1",
            &[ASSET],
            root.path(),
            "linux",
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(found, root.path().join("llama-x/llama-server"));
        fs::remove_file(&found).unwrap();
        assert!(
            install(
                &Client::new(),
                "http://127.0.0.1:1",
                &[ASSET],
                root.path(),
                "linux",
                |_| {}
            )
            .await
            .is_err()
        );
    }
}
