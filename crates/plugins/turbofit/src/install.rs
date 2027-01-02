//! Install the pinned llama.cpp server from its official release.
use crate::{
    download::{self, Asset},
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
