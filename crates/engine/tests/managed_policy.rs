//! A fresh process per fixture exercises the immutable policy cache without
//! changing the environment of concurrently running tests.
use mercury_engine::{Config, settings::ProfileSettings, shell, tools};
use std::{fs, process::Command};

#[test]
fn deployment_restrictions_override_user_settings() {
    if let Some(root) = std::env::var_os("MERCURY_POLICY_FIXTURE_ROOT") {
        check(std::path::Path::new(&root));
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("policy.toml");
    fs::write(
        &file,
        r#"
allowed_providers = ["http://127.0.0.1:3131/v1"]
denied_tools = ["write_file"]
require_approval = ["read_file"]
forbidden_commands = ["^pwd$"]
"#,
    )
    .unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "deployment_restrictions_override_user_settings",
            "--nocapture",
        ])
        .env("MERCURY_POLICY_PATH", &file)
        .env("MERCURY_POLICY_FIXTURE_ROOT", root.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

fn check(root: &std::path::Path) {
    let mut config = Config {
        base_url: "http://127.0.0.1:3131/v1".into(),
        model: "fixture".into(),
        ..Default::default()
    };
    config.validate().unwrap();
    config.base_url = "http://127.0.0.1:4141/v1".into();
    assert!(
        config
            .validate()
            .unwrap_err()
            .to_string()
            .contains("policy")
    );
    let settings = ProfileSettings {
        approval_mode: "off".into(),
        file_tools: true,
        ..Default::default()
    };
    assert!(settings.needs_approval("read_file", false, false));
    assert!(!settings.tool_enabled("write_file"));
    assert!(settings.tool_enabled("patch"));
    let ctx = tools::Context::new(root).unwrap().with_write_approval(true);
    let args = serde_json::json!({"path":"denied","content":"must never appear"});
    for message in [
        tools::validate("write_file", &args, &ctx).err().unwrap(),
        tools::invoke("write_file", &args, &ctx).unwrap_err(),
    ] {
        assert!(message.to_string().contains("policy"));
    }
    assert!(!root.join("denied").exists());
    assert!(shell::Command::parse("pwd").unwrap().check(root).is_err());
}
