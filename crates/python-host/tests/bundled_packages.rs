//! The packages that the bundled runtime ships are there for a plugin, with no packages folder.

use std::path::Path;
use std::process::Command;

#[test]
fn the_runtime_imports_its_pinned_packages() {
    let check = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/check-runtime-packages.py");
    let output = Command::new(env!("CARGO_BIN_EXE_mercury-python-host"))
        .arg("run")
        .arg(check)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "the embedded Python does not hold the pinned packages\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
