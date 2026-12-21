//! Optional photographs live in the installed package. Never search the working
//! directory or a profile. A missing image leaves the normal theme ground visible.
use std::{
    io::{Cursor, Read},
    path::{Path, PathBuf},
};

fn resource_dir(exe: &Path) -> Option<PathBuf> {
    let bin = exe.parent()?;
    if cfg!(target_os = "macos") {
        Some(bin.parent()?.join("Resources/mercury-art"))
    } else if cfg!(windows) {
        Some(bin.join("mercury-art"))
    } else {
        Some(bin.parent()?.join("share/mercury/mercury-art"))
    }
}

pub(super) fn jpeg(group: &'static str, id: &'static str) -> Option<Vec<u8>> {
    let name = Path::new(group).join(format!("{id}.jpg"));
    let installed = std::env::current_exe()
        .ok()
        .and_then(|exe| resource_dir(&exe))
        .and_then(|dir| read(&dir.join(&name)));
    #[cfg(any(debug_assertions, test))]
    let installed = installed.or_else(|| {
        read(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("assets")
                .join(name),
        )
    });
    installed
}

fn read(path: &Path) -> Option<Vec<u8>> {
    const MAX: u64 = 4 * 1024 * 1024;
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX {
        return None;
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    std::fs::File::open(path)
        .ok()?
        .take(MAX + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX {
        return None;
    }
    let reader = image::ImageReader::with_format(Cursor::new(&bytes), image::ImageFormat::Jpeg);
    let (w, h) = reader.into_dimensions().ok()?;
    (w > 0 && h > 0 && w <= 4096 && h <= 4096).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_photos_are_valid_and_missing_or_malformed_files_are_optional() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        let mut total = 0;
        for group in ["artwork", "catalog"] {
            for item in root.join(group).read_dir().unwrap() {
                let path = item.unwrap().path();
                if path.extension().is_some_and(|s| s == "jpg") {
                    let bytes = read(&path).unwrap_or_else(|| panic!("unreadable {path:?}"));
                    assert_eq!(
                        image::guess_format(&bytes).unwrap(),
                        image::ImageFormat::Jpeg
                    );
                    total += 1;
                }
            }
        }
        assert_eq!(total, 12);
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("absent.jpg");
        assert!(read(&file).is_none());
        std::fs::write(&file, b"bad JPEG").unwrap();
        assert!(read(&file).is_none());
        std::fs::File::create(&file)
            .unwrap()
            .set_len(4 * 1024 * 1024 + 1)
            .unwrap();
        assert!(read(&file).is_none());
    }
}
