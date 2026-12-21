use super::*;

#[test]
fn model_override_keeps_the_saved_endpoint() {
    if !in_profile_with(&[("MERCURY_MODEL", "override")]) {
        return;
    }
    Preferences::update_at(&Preferences::path().unwrap(), |p| {
        p.endpoint = Some("saved".into())
    })
    .unwrap();
    let (config, endpoint) = Preferences::load();
    assert_eq!(config.model, "override");
    assert_eq!(endpoint.as_deref(), Some("saved"));
}

#[test]
fn explicit_url_wins_over_legacy_url_and_saved_account() {
    let old = mercury_engine::environment::legacy("MERCURY_BASE_URL").unwrap();
    if !in_profile_with(&[
        (old, "https://legacy.example"),
        ("MERCURY_BASE_URL", "https://new.example"),
    ]) {
        return;
    }
    Preferences::update_at(&Preferences::path().unwrap(), |p| {
        p.endpoint = Some("saved".into())
    })
    .unwrap();
    let (config, endpoint) = Preferences::load();
    assert_eq!(config.base_url, "https://new.example");
    assert_eq!(endpoint, None);
}

#[test]
fn legacy_provider_alone_disables_the_saved_account() {
    let old = mercury_engine::environment::legacy("MERCURY_PROVIDER_KIND").unwrap();
    if !in_profile_with(&[(old, "commandcode")]) {
        return;
    }
    Preferences::update_at(&Preferences::path().unwrap(), |p| {
        p.endpoint = Some("saved".into())
    })
    .unwrap();
    let (config, endpoint) = Preferences::load();
    assert_eq!(config.kind, ProviderKind::CommandCode);
    assert_eq!(endpoint, None);
}

#[test]
fn diagnostics_do_not_echo_user_content() {
    let sample = "example-clipboard-secret";
    let messages = [
        Message::ApiKey(sample.into()),
        Message::Copy(sample.into()),
        Message::PasteIntoComposer(3, 4, Some(sample.into())),
        Message::Link(sample.into()),
        Message::Search(sample.into()),
        Message::Voice(crate::voice::Action::Speak(sample.into(), sample.into())),
    ];
    for message in messages {
        assert!(!format!("{message:?}").contains(sample));
    }
}
