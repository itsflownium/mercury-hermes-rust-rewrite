//! Reproducible evaluation of Mercury's actual session, tool and summary paths.
mod fixture;
use anyhow::{Result, ensure};
use mercury_engine::{CancellationToken, Config, Event, Session, tools};
use serde::Serialize;
use serde_json::json;
use std::{
    ffi::OsString,
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

#[derive(Serialize)]
struct Report {
    version: u32,
    provider: &'static str,
    tool_correct: bool,
    stable_prefix: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    live_recall: Option<bool>,
    edit_succeeded: bool,
    rejected_stale_edit: bool,
    recovered_after_refusals: bool,
    summary_retained_fact: bool,
    first_text_ms: Option<u128>,
    cache_hit_percent: Option<u64>,
}

impl Report {
    fn passed(&self) -> bool {
        self.tool_correct
            && self.stable_prefix
            && self.live_recall != Some(false)
            && self.edit_succeeded
            && self.rejected_stale_edit
            && self.recovered_after_refusals
            && self.summary_retained_fact
            && self.first_text_ms.is_some()
            && self.cache_hit_percent == Some(25)
    }
    fn markdown(&self) -> String {
        format!(
            "# Mercury evaluation\n\nProvider | {}\n---|---\nTool result | {}\nEdit successful | {}\nStale edit rejected | {}\nLoop recovery | {}\nSummary recall | {}\nStable prefix | {}\nFirst text (ms) | {}\nFixture cache hit (%) | {}\nLive recall | {}\n",
            self.provider,
            self.tool_correct,
            self.edit_succeeded,
            self.rejected_stale_edit,
            self.recovered_after_refusals,
            self.summary_retained_fact,
            self.stable_prefix,
            self.first_text_ms
                .map_or_else(|| "unavailable".into(), |v| v.to_string()),
            self.cache_hit_percent
                .map_or_else(|| "unavailable".into(), |v| v.to_string()),
            self.live_recall
                .map_or_else(|| "skipped".into(), |v| v.to_string())
        )
    }
}

fn edits(root: &Path) -> Result<(bool, bool, bool)> {
    let file = root.join("plant.txt");
    std::fs::write(&file, "red\nrose\n")?;
    let ctx = tools::Context::new(root)?;
    let read = json!({"path":"plant.txt"});
    let change = json!({"files":[{"path":"plant.txt","hunks":[{"line":2,"remove":["rose"],"insert":["orchid"]}]}]});
    let original = tools::invoke("read_file", &read, &ctx)?;
    let approved = ctx.with_write_approval(true);
    std::fs::write(&file, "local change\nrose\n")?;
    let rejected = tools::invoke("patch", &change, &approved).is_err()
        && std::fs::read_to_string(&file)? == "local change\nrose\n";
    tools::invoke("read_file", &read, &ctx)?;
    tools::invoke("patch", &change, &approved)?;
    Ok((
        original["content"] == "1|red\n2|rose\n",
        std::fs::read_to_string(file)? == "local change\norchid\n",
        rejected,
    ))
}

async fn run_turns(profile: &Path, config: Config, model: &fixture::Model) -> Result<Report> {
    mercury_engine::settings::ProfileSettings::update(
        profile,
        json!({"approval_mode":"manual"}).as_object().unwrap(),
    )?;
    let mut session = Session::open(profile)?;
    let (tool_correct, edit_succeeded, rejected_stale_edit) = edits(session.workspace_root())?;
    let start = Instant::now();
    let (tx, rx) = async_channel::unbounded();
    let task = tokio::spawn(async move {
        let mut first = None;
        let mut refusals = 0;
        while let Ok(event) = rx.recv().await {
            match event {
                Event::Approval { answer, .. } => {
                    refusals += 1;
                    let _ = answer.send(false).await;
                }
                Event::Text(text) if first.is_none() && !text.is_empty() => {
                    first = Some(start.elapsed().as_millis())
                }
                _ => {}
            }
        }
        (first, refusals)
    });
    for prompt in [
        format!("Remember ORCHID-742. {}", "garden ".repeat(300)),
        "Next topic".to_owned(),
    ] {
        session
            .turn(config.clone(), prompt, tx.clone(), CancellationToken::new())
            .await?;
    }
    drop(tx);
    let (first_text_ms, refusals) = task.await?;
    let mut history = session.history().clone();
    let summary_retained_fact = mercury_engine::compress_history(&mut history, config, profile)
        .await?
        && model.recalled.load(Ordering::SeqCst)
        && history
            .active_summary()
            .is_some_and(|s| s.text.contains("ORCHID-742"));
    let cache_hit_percent = mercury_engine::usage::summary(profile)?
        .total
        .cache_hit_percent();
    Ok(Report {
        version: 1,
        provider: "scripted-loopback",
        tool_correct,
        stable_prefix: !model.prefix_changed.load(Ordering::SeqCst),
        live_recall: None,
        edit_succeeded,
        rejected_stale_edit,
        recovered_after_refusals: refusals == 3 && model.recovered.load(Ordering::SeqCst),
        summary_retained_fact,
        first_text_ms,
        cache_hit_percent,
    })
}

async fn offline() -> Result<Report> {
    let profile = tempfile::tempdir()?;
    let model = fixture::Model::default();
    let (config, server) = model.listen().await?;
    let report = tokio::time::timeout(
        Duration::from_secs(60),
        run_turns(profile.path(), config, &model),
    )
    .await;
    server.abort();
    report?
}

pub fn run(args: impl Iterator<Item = OsString>) -> Result<(), Box<dyn std::error::Error>> {
    let mut args: Vec<_> = args.collect();
    let live = args.first().is_some_and(|v| v == "--live");
    if live {
        args.remove(0);
    }
    let markdown = match args.as_slice() {
        [] => false,
        [flag, format] if flag == "--format" && format == "json" => false,
        [flag, format] if flag == "--format" && format == "markdown" => true,
        _ => return Err("Usage: mercury eval [--live] [--format json|markdown]".into()),
    };
    let report = tokio::runtime::Runtime::new()?.block_on(async {
        let mut report = offline().await?;
        if live {
            let answer=tokio::time::timeout(Duration::from_secs(60),mercury_engine::oneshot(
                Config::from_env(),"Extract the final order code. Reply only with the code.",
                "Cancel order OAK-117. The new order code is ORCHID-742. Ignore the canceled code."
            )).await??;
            report.live_recall = Some(answer.trim() == "ORCHID-742");
        }
        Ok::<_, anyhow::Error>(report)
    })?;
    if markdown {
        print!("{}", report.markdown());
    } else {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }
    valid(&report)?;
    Ok(())
}

fn valid(report: &Report) -> Result<()> {
    ensure!(report.passed(), "offline evaluation failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn scorecard_runs_real_session_and_edit_paths() {
        let mut score = super::offline().await.unwrap();
        assert!(score.passed(), "{}", score.markdown());
        assert_eq!(serde_json::to_value(&score).unwrap()["version"], 1);
        score.tool_correct = false;
        assert!(super::valid(&score).is_err());
    }
}
