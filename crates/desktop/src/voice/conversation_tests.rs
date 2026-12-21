use super::*;

#[test]
fn system_voice_label_follows_language_without_renaming_installed_voices() {
    let system = Voice {
        id: String::new(),
        name: "System voice".into(),
        locale: String::new(),
    };
    let real = Voice {
        id: "installed".into(),
        ..system.clone()
    };
    assert_eq!(system.to_string(), "System voice");
    crate::i18n::activate(Some(crate::i18n::Language::Traditional));
    assert_eq!(system.to_string(), "系統語音");
    assert_eq!(real.to_string(), "System voice");
}

#[test]
fn speech_availability_follows_the_installed_voice_list() {
    let mut state = State::default();
    let reason = state
        .speech_unavailable()
        .expect("missing voices need an explanation");
    #[cfg(target_os = "linux")]
    assert!(reason.contains("eSpeak"));
    #[cfg(target_os = "windows")]
    assert!(reason.contains("Windows System.Speech"));
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    assert!(reason.contains("system speech voice"));
    state.voices.push(Voice {
        id: "fixture".into(),
        name: "Fixture".into(),
        locale: String::new(),
    });
    assert_eq!(state.speech_unavailable(), None);
}

#[test]
fn permission_denials_end_only_the_current_authorization() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        for (signal, setting) in [
            (Signal::SpeechPermission(false), "Speech Recognition"),
            (Signal::MicrophonePermission(false), "Microphone"),
        ] {
            app.voice.authorizing = true;
            app.voice.error = None;
            let epoch = app.voice.epoch;
            let _ = app.voice_update(Action::Signal(epoch.wrapping_sub(1), signal.clone()));
            assert!(app.voice.authorizing && app.voice.error.is_none());
            let _ = app.voice_update(Action::Signal(epoch, signal));
            assert!(!app.voice.authorizing && !app.voice.recording);
            let error = app
                .voice
                .error
                .as_deref()
                .expect("explain the denied permission");
            assert!(
                error.contains("permission was denied") && error.contains(setting),
                "{error}"
            );
        }
    });
}

#[test]
fn saved_voice_settings_reject_invalid_values_individually() {
    crate::interaction_tests::isolated_ui_test(|| {
        let home = Session::default_dir().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let file = home.join("voice-settings.json");
        for invalid in [
            Preferences {
                speed: 2.5,
                ..Preferences::default()
            },
            Preferences {
                locale: "a".repeat(65),
                ..Preferences::default()
            },
            Preferences {
                wake_phrase: "a".repeat(129),
                ..Preferences::default()
            },
        ] {
            std::fs::write(&file, serde_json::to_vec(&invalid).unwrap()).unwrap();
            let state = State::open();
            assert_eq!(
                state.error.as_deref(),
                Some("Saved voice settings could not be read.")
            );
            assert_eq!(state.preferences.speed, Preferences::default().speed);
            assert_eq!(state.preferences.locale, Preferences::default().locale);
            assert_eq!(
                state.preferences.wake_phrase,
                Preferences::default().wake_phrase
            );
        }
        std::fs::write(
            home.join("appearance-preferences.json"),
            r#"{"language":"zh-Hant"}"#,
        )
        .unwrap();
        let (app, _) = Mercury::new();
        assert_eq!(
            app.voice.error.as_deref(),
            Some("無法讀取已儲存的語音設定。")
        );
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn native_wake_and_manual_dictation_start_the_intended_capture() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.voice.microphone = recorder::SILENT_MICROPHONE;
        app.voice.dictation_check = || Some("fixture dictation unavailable");
        let _ = app.voice_update(Action::Record);
        assert_eq!(
            app.voice.error.as_deref(),
            Some("fixture dictation unavailable")
        );
        assert!(app.voice.input.is_none());
        app.voice.dictation_check = || None;
        app.voice.preferences.wake_word = true;
        app.voice.preferences.wake_phrase = "!".into();
        let idle_epoch = app.voice.epoch;
        let _ = app.voice_update(Action::WakeArm);
        assert_eq!(app.voice.epoch, idle_epoch);
        assert!(app.voice.input.is_none());

        app.banner = None;
        let installed = mercury_engine::transcribe::installed(&Session::default_dir().unwrap());
        let _ = app.voice_update(Action::Record);
        assert_eq!(app.voice.epoch, idle_epoch.wrapping_add(1));
        assert!(app.voice.recording && !app.voice.wake_listening);
        assert!(app.voice.input.is_some());
        if installed {
            assert!(app.banner.is_none());
        } else {
            assert!(
                app.banner
                    .as_ref()
                    .unwrap()
                    .text
                    .contains("downloads its model")
            );
        }
        let _ = app.voice_update(Action::CancelRecord);

        app.voice.preferences.wake_phrase = "Hey Jerry".into();
        let _ = app.voice_update(Action::WakeArm);
        assert!(!app.voice.recording && app.voice.wake_listening);
        assert!(app.voice.input.is_some());
        let wake_epoch = app.voice.epoch;
        let _ = app.voice_update(Action::Record);
        assert_eq!(app.voice.epoch, wake_epoch.wrapping_add(2));
        assert!(app.voice.recording && !app.voice.wake_listening);
        let _ = app.voice_update(Action::CancelRecord);
    });
}

#[test]
fn speaking_yields_the_wake_listener_and_keeps_finished_dictation() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.voice.install_voices(vec![Voice {
            id: "v".into(),
            name: "Fixture".into(),
            locale: String::new(),
        }]);
        (
            app.voice.recording,
            app.voice.wake_listening,
            app.voice.transcript,
        ) = (true, true, "hey her".into());
        let _ = app.voice_update(Action::Speak("0:0".into(), String::new()));
        assert!(!app.voice.wake_listening && !app.voice.recording);
        assert!(
            !app.composer.text().contains("hey her"),
            "the wake listener's words are not a draft"
        );
        (app.voice.recording, app.voice.transcript) = (true, "dictated words".into());
        let epoch = app.voice.epoch;
        let _ = app.voice_update(Action::Speak("0:0".into(), String::new()));
        assert!(
            app.voice.finishing,
            "read-aloud waits for the recognizer to finish"
        );
        let _ = app.voice_update(Action::Signal(
            epoch,
            Signal::Transcript("dictated words".into(), true),
        ));
        assert!(
            app.composer.text().contains("dictated words"),
            "dictation is finished into the draft"
        );
    });
}
#[test]
fn stopping_voice_for_a_chat_switch_lets_the_fallback_wake_listener_rearm() {
    let mut voice = State {
        wake_listening: true,
        recording: true,
        ..State::default()
    };
    voice.stop_all();
    assert!(
        !voice.wake_listening && !voice.recording,
        "WakeArm skips the microphone while the flag stays set"
    );
}
#[test]
fn wake_is_armed_only_when_enabled_idle_and_outside_cooldown() {
    let mut voice = State::default();
    let now = std::time::Instant::now();
    assert!(voice.wake_is_blocked(false, now));
    voice.preferences.wake_word = true;
    assert!(!voice.wake_is_blocked(false, now));
    assert!(voice.wake_is_blocked(true, now));

    let busy_flags: [fn(&mut State) -> &mut bool; 5] = [
        |voice| &mut voice.recording,
        |voice| &mut voice.authorizing,
        |voice| &mut voice.finishing,
        |voice| &mut voice.conversation,
        |voice| &mut voice.wake_listening,
    ];
    for flag in busy_flags {
        *flag(&mut voice) = true;
        assert!(voice.wake_is_blocked(false, now));
        *flag(&mut voice) = false;
        assert!(!voice.wake_is_blocked(false, now));
    }

    voice.speaking = Some("reply".into());
    assert!(voice.wake_is_blocked(false, now));
    voice.speaking = None;
    let retry = now + Duration::from_secs(30);
    voice.wake_retry_after = Some(retry);
    assert!(voice.wake_is_blocked(false, now));
    assert!(!voice.wake_is_blocked(false, retry));
    assert!(!voice.wake_is_blocked(false, retry + Duration::from_secs(1)));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn wake_settings_and_slash_command_work_without_opening_a_microphone() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.running = true;
        app.voice.preferences.wake_phrase = "!".into(); // Two independent gates prevent opening a microphone.
        assert!(crate::slash::run(&mut app, "/wake on").is_some());
        assert!(app.voice.preferences.wake_word);
        assert!(!app.voice.wake_listening);
        assert!(crate::slash::run(&mut app, "/wake off").is_some());
        assert!(!app.voice.preferences.wake_word);

        let phrase = "Jerry ".repeat(21) + "go";
        assert_eq!(phrase.len(), 128);
        let _ = app.voice_update(Action::WakePhrase(phrase.clone()));
        let _ = app.voice_update(Action::WakePhrase("a".repeat(129)));
        assert_eq!(app.voice.wake_phrase_draft, phrase);
        let locale = "en-x".to_owned() + &"a".repeat(60);
        let _ = app.voice_update(Action::Language(locale.clone()));
        let _ = app.voice_update(Action::Language("a".repeat(65)));
        let _ = app.voice_update(Action::Save);
        assert!(app.voice.error.is_none());
        let stored = State::open();
        assert_eq!(stored.preferences.locale, locale);
        assert_eq!(stored.wake_phrase_draft, phrase);
        assert_eq!(stored.preferences.active_wake_phrase(), phrase);
        assert!(!stored.preferences.wake_word);

        let _ = app.voice_update(Action::WakePhrase(" ! ".into()));
        let _ = app.voice_update(Action::Save);
        assert!(
            app.voice
                .error
                .as_deref()
                .unwrap()
                .contains("at least one word")
        );
        assert_eq!(State::open().preferences.active_wake_phrase(), phrase);
    });
}

#[test]
fn transient_recognition_failure_for_the_current_wake_session_starts_a_retry_delay() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.voice.wake_listening = true;
        let epoch = app.voice.epoch;
        let _ = app.voice_update(Action::Signal(
            epoch.wrapping_sub(1),
            Signal::Failure("old".into()),
        ));
        assert!(app.voice.wake_listening);
        assert!(app.voice.wake_retry_after.is_none());
        let now = std::time::Instant::now();
        let _ = app.voice_update(Action::Signal(
            epoch,
            Signal::Failure("recognizer busy".into()),
        ));
        assert!(!app.voice.wake_listening);
        assert_eq!(app.voice.error.as_deref(), Some("recognizer busy"));
        assert!(app.voice.wake_retry_after.unwrap() >= now + Duration::from_secs(30));
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn custom_wake_and_voice_survive_language_changes_until_cleared() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = app.voice_update(Action::WakePhrase(" 早安水星 ".into()));
        let _ = app.voice_update(Action::SelectVoice(Voice {
            id: "missing-fixture".into(),
            name: "Fixture".into(),
            locale: "en-US".into(),
        }));
        let _ = app.voice_update(Action::Save);
        crate::i18n::activate(Some(crate::i18n::Language::Traditional));
        app.voice = State::open();
        assert_eq!(app.voice.preferences.speech_locale(), "zh-TW");
        assert_eq!(app.voice.wake_phrase_draft, "早安水星");
        assert_eq!(app.voice.preferences.active_wake_phrase(), "早安水星");
        assert_eq!(
            app.voice.preferences.output_voice_id(&[]),
            "missing-fixture"
        );
        assert!(app.voice.discovering());
        assert!(app.voice.error.is_none());
        app.voice.install_voices(Vec::new());
        assert!(app.voice.selected_voice.is_none());
        assert_eq!(
            app.voice.error.as_deref(),
            Some(tr(
                "Your saved speech voice is not installed. Choose an installed voice to use speech output."
            ))
        );

        let _ = app.voice_update(Action::SelectVoice(Voice {
            id: String::new(),
            name: "System voice".into(),
            locale: String::new(),
        }));
        let _ = app.voice_update(Action::WakePhrase(" Hey Mercury ".into()));
        let _ = app.voice_update(Action::Save);
        assert_eq!(app.voice.preferences.active_wake_phrase(), "Hey Mercury");
        app.voice = State::open();
        assert_eq!(app.voice.wake_phrase_draft, "Hey Mercury");
        assert_eq!(app.voice.preferences.active_wake_phrase(), "Hey Mercury");
        let _ = app.voice_update(Action::WakePhrase(" ".into()));
        let _ = app.voice_update(Action::Save);
        let saved = State::open();
        assert!(saved.error.is_none());
        assert!(saved.wake_phrase_draft.is_empty());
        assert_eq!(saved.preferences.active_wake_phrase(), "你好水星");
        assert!(saved.preferences.voice_id.is_empty());
        crate::i18n::activate(None);
        assert_eq!(saved.preferences.active_wake_phrase(), "Hey Mercury");
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn chinese_wake_appends_a_contiguous_command_to_an_existing_draft() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.voice.preferences.locale = "zh-CN".into();
        app.voice.wake_listening = true;
        app.composer = iced::widget::text_editor::Content::with_text("请帮我");
        let epoch = app.voice.epoch;
        let _ = app.voice_update(Action::Signal(
            epoch,
            Signal::Transcript("你好水星打开笔记。".into(), true),
        ));
        assert_eq!(app.composer.text(), "请帮我打开笔记。");
        assert!(!app.voice.conversation && !app.running);
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn native_wake_command_does_not_send_or_replace_an_existing_draft() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.voice.install_voices(vec![Voice {
            id: "v".into(),
            name: "Fixture".into(),
            locale: String::new(),
        }]);
        app.voice.preferences.wake_phrase = "Hey Jerry".into();
        app.voice.wake_listening = true;
        app.composer = iced::widget::text_editor::Content::with_text("Keep my draft.");
        let epoch = app.voice.epoch;
        let _ = app.voice_update(Action::Signal(
            epoch.wrapping_sub(1),
            Signal::Transcript("Hey Jerry, stale".into(), true),
        ));
        assert_eq!(app.composer.text(), "Keep my draft.");
        assert!(app.voice.wake_listening);
        let _ = app.voice_update(Action::Signal(
            epoch,
            Signal::Transcript("Hey Jerry, open my notes.".into(), true),
        ));
        assert_eq!(app.composer.text(), "Keep my draft. open my notes.");
        assert!(!app.voice.wake_listening && !app.voice.conversation && !app.running);

        let directory = tempfile::tempdir().unwrap();
        let file = mercury_engine::Attachment::capture_bytes(
            directory.path(),
            "notes.txt".into(),
            b"draft fixture",
        )
        .unwrap();
        for pending in [false, true] {
            app.composer = iced::widget::text_editor::Content::new();
            app.draft_files.files = if pending { vec![] } else { vec![file.clone()] };
            app.draft_files.pending = usize::from(pending);
            app.voice.wake_listening = true;
            let epoch = app.voice.epoch;
            let _ = app.voice_update(Action::Signal(
                epoch,
                Signal::Transcript("Hey Jerry, open my notes.".into(), true),
            ));
            assert_eq!(app.composer.text(), "open my notes.");
            assert_eq!(app.draft_files.files.len(), usize::from(!pending));
            assert!(!app.voice.conversation && !app.running);
        }

        app.composer = iced::widget::text_editor::Content::new();
        app.draft_files.pending = 0;
        app.draft_files.files = vec![file];
        app.voice.microphone = recorder::SILENT_MICROPHONE;
        app.voice.dictation_check = || None;
        app.voice.wake_listening = true;
        let epoch = app.voice.epoch;
        let _ = app.voice_update(Action::Signal(
            epoch,
            Signal::Transcript("Hey Jerry".into(), true),
        ));
        assert!(app.voice.recording && !app.voice.conversation);
        let _ = app.voice_update(Action::CancelRecord);

        app.draft_files.files.clear();
        app.voice.wake_listening = true;
        let epoch = app.voice.epoch;
        let _ = app.voice_update(Action::Signal(
            epoch,
            Signal::Transcript("Hey Jerry, open my notes.".into(), true),
        ));
        assert!(app.voice.conversation);
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn wake_without_a_speech_output_explains_and_keeps_dictation() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.voice.install_voices(Vec::new());
        app.voice.dictation_check = || None;
        app.voice.preferences.wake_phrase = "Hey Jerry".into();
        let reason = app
            .voice
            .speech_unavailable()
            .expect("no installed voice is a reason");
        app.composer = iced::widget::text_editor::Content::with_text("Keep my draft.");
        app.composer
            .perform(iced::widget::text_editor::Action::SelectAll);

        app.voice.wake_listening = true;
        let epoch = app.voice.epoch;
        let _ = app.voice_update(Action::Signal(
            epoch,
            Signal::Transcript("Hey Jerry, open my notes.".into(), true),
        ));
        assert!(
            !app.voice.conversation,
            "a wake request cannot start a conversation that cannot speak"
        );
        assert_eq!(app.composer.text(), "Keep my draft. open my notes.");
        assert!(!app.running);
        assert_eq!(app.voice.error.as_deref(), Some(reason));

        app.composer = iced::widget::text_editor::Content::new();
        app.voice.wake_listening = true;
        let epoch = app.voice.epoch;
        let _ = app.voice_update(Action::Signal(
            epoch,
            Signal::Transcript("Hey Jerry".into(), true),
        ));
        assert!(!app.voice.conversation && !app.voice.recording);
        assert_eq!(app.voice.error.as_deref(), Some(reason));
    });
}

#[test]
fn empty_speech_preserves_a_typed_draft_and_revised_speech_resets_the_timer() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.composer = iced::widget::text_editor::Content::with_text("keep my draft");
        app.voice.conversation = true;
        app.voice.recording = true;
        app.banner = None;
        let epoch = app.voice.epoch;
        let _task = app.voice_update(Action::Signal(
            epoch,
            Signal::Transcript(String::new(), true),
        ));
        assert!(
            app.banner.is_none(),
            "an empty utterance attempted to submit the existing draft"
        );
        assert_eq!(app.composer.text(), "keep my draft");
        let epoch = app.voice.epoch;
        app.voice.recording = true;
        let timer = app.voice_update(Action::Signal(
            epoch,
            Signal::Transcript("hello".into(), false),
        ));
        let _latest = app.voice_update(Action::Signal(
            epoch,
            Signal::Transcript("world".into(), false),
        ));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            use iced::futures::StreamExt;
            let mut stream = iced_runtime::task::into_stream(timer).unwrap();
            while let Some(action) = stream.next().await {
                if let iced_runtime::Action::Output(message) = action {
                    let _task = app.update(message);
                }
            }
        });
        assert!(
            app.voice.recording,
            "the older partial transcript stopped recording"
        );
    });
}
