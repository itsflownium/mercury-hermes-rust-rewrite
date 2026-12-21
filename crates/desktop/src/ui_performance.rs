//! Headless view/layout/draw measurements. Run with scripts/dev.sh bench.
use super::*;
use iced::futures::{StreamExt, stream};
use iced_core::renderer::Headless;
use mercury_engine::{Status, Turn};
use std::time::{Duration, Instant};

const WIDTH: u32 = 1220;
const HEIGHT: u32 = 800;
const BURST: usize = 128;
const TOKEN: &str = "界🚀 ";

#[tokio::test]
async fn composer_frame_timings() {
    measure(Scene::Composer).await;
}

#[tokio::test]
#[ignore = "full transcript and streaming benchmark"]
async fn transcript_frame_timings() {
    measure(Scene::All).await;
}

#[tokio::test]
#[ignore = "page the same transcript as the live chat"]
async fn paged_transcript_frame_timings() {
    measure(Scene::Paged).await;
}

#[derive(Clone, Copy)]
enum Scene {
    Composer,
    Paged,
    All,
}

fn transcript(app: &mut Mercury, scene: Scene) {
    app.history.turns = (0..100).map(|i| Turn {
        prompt: format!("Explain example {i}"),
        message_times: vec![], attachments: vec![], context: String::new(), model: "fixture".into(),
        entries: vec![
            Entry::Tool { id: format!("read-{i}"), name: "read_file".into(), approved: true, result: format!("Example {i} loaded"), content: None },
            Entry::Assistant { continuation: None, calls: vec![], text: format!("### Example {i}\n\n**Summary** with 日本語 and `inline` code.\n\n```rust\nlet n = {i};\n```\n\n") }
        ],
        status: if i == 99 { Status::Running } else { Status::Complete },
    }).collect();
    if matches!(scene, Scene::All) {
        app.mount_turns(0..100, None);
        assert_eq!(app.rendered.len(), 100);
    } else {
        app.rebuild_markdown();
        assert_eq!(app.visible_turns(), chat_scroll::latest(&app.history.turns));
        assert!(app.rendered.len() < 100);
    }
}

async fn stream_burst(app: &mut Mercury) {
    let input = stream::iter((0..BURST).map(|_| {
        remote::Update::Event(
            serde_json::json!({"type": "message.delta", "payload": {"text": TOKEN}}),
        )
    }));
    let (_tx, mode) = tokio::sync::watch::channel(stream_pacing::Mode::Visible);
    let mut updates = std::pin::pin!(stream_pacing::paced(input, mode));
    while let Some(batch) = updates.next().await {
        let _ = app.gateway_update(batch);
    }
}

async fn measure(scene: Scene) {
    let long = !matches!(scene, Scene::Composer);
    if !crate::interaction_tests::in_isolated_profile() {
        return;
    }
    let dir = std::env::var_os("MERCURY_DATA_DIR")
        .map(PathBuf::from)
        .unwrap();
    assert!(dir.is_absolute() && dir.is_dir() && dir.read_dir().unwrap().next().is_none());
    assert!(std::env::var_os("HERMES_HOME").is_some());
    let (mut app, _) = Mercury::new();
    app.onboarding.open = false;
    app.screen = Screen::Chat;
    if long {
        transcript(&mut app, scene);
    }
    let mut renderer = <iced::Renderer as Headless>::new(iced::Font::DEFAULT, 16.into(), None)
        .await
        .unwrap();
    let mut cache = iced_runtime::user_interface::Cache::new();
    let mut layouts = Vec::new();
    let mut frames = Vec::new();
    let theme = ui::theme_for(false);
    for i in 0..11 {
        let started = Instant::now();
        appearance::begin_text_frame();
        if long {
            stream_burst(&mut app).await;
        } else {
            let _ = app.update(Message::Edit(text_editor::Action::Edit(
                text_editor::Edit::Insert('x'),
            )));
        }
        let mut tree = iced_runtime::UserInterface::build(
            app.view(),
            iced::Size::new(WIDTH as f32, HEIGHT as f32),
            cache,
            &mut renderer,
        );
        tree.draw(
            &mut renderer,
            &theme,
            &iced_core::renderer::Style::default(),
            iced::mouse::Cursor::Unavailable,
        );
        let layout = started.elapsed();
        let pixels = Headless::screenshot(
            &mut renderer,
            iced::Size::new(WIDTH, HEIGHT),
            1.0,
            iced::Color::WHITE,
        );
        let elapsed = started.elapsed();
        assert_eq!(pixels.len(), (WIDTH * HEIGHT * 4) as usize);
        cache = tree.into_cache();
        if i > 0 {
            layouts.push(layout);
            frames.push(elapsed);
        }
    }
    if long {
        let Some(Entry::Assistant { text, .. }) = app.history.turns[99].entries.last() else {
            panic!("missing assistant reply")
        };
        assert!(text.ends_with(&TOKEN.repeat(11 * BURST)));
    }
    let scenario = match scene {
        Scene::Composer => "composer edit",
        Scene::All => "100 mounted turns + 128 deltas",
        Scene::Paged => "100 turns, latest page + 128 deltas",
    };
    report(scenario, "layout + draw preparation", layouts);
    report(scenario, "through 1220x800 raster readback", frames);
}

fn report(scenario: &str, phase: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let median = (samples[4] + samples[5]) / 2;
    eprintln!(
        "UI benchmark {scenario} {phase}: median {:.2} ms, maximum {:.2} ms (10 warmed frames)",
        median.as_secs_f64() * 1000.0,
        samples[9].as_secs_f64() * 1000.0
    );
}
