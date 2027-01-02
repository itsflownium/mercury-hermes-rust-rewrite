//! `mercury-gateway profile agents` and `profile add`: the agent marketplace from a terminal.
use anyhow::{Context, Result, ensure};
use mercury_library::{Library, agents};
use std::{fmt::Write as _, path::{Path, PathBuf}};

/// Whether these arguments belong to the marketplace instead of a profile distribution.
pub(super) fn owns(args: &[String]) -> bool {
    matches!(args.first().map(String::as_str), Some("agents" | "add")) && !args.iter().any(|arg| arg == "--help" || arg == "-h")
}

#[derive(Default)]
struct Options { store: Option<PathBuf>, name: Option<String>, json: bool, words: Vec<String> }

fn parse(args: &[String]) -> Result<Options> {
    let mut options = Options::default();
    let mut args = args.iter().skip(1);
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--data-dir" => options.store = Some(args.next().context("--data-dir requires a path")?.into()),
            "--name" => options.name = Some(args.next().context("--name requires a profile name")?.clone()),
            "--json" => options.json = true,
            word => { ensure!(!word.starts_with('-'), "Unknown option {word}"); options.words.push(word.to_owned()); }
        }
    }
    Ok(options)
}

pub(super) async fn run(root: &Path, args: &[String]) -> Result<String> {
    let options = parse(args)?;
    let library = Library::open(options.store.as_deref().unwrap_or(root))?.registry()?;
    // Offline, the shipped list and the saved withdrawals still apply.
    let fresh = agents::refresh(library.root(), agents::FEEDS).await.is_ok();
    if args[0] == "agents" {
        ensure!(options.words.is_empty() && options.name.is_none(), "profile agents takes no agent name");
        return list(&library, options.json, fresh);
    }
    let [agent] = options.words.as_slice() else { anyhow::bail!("Name one agent. List them with: profile agents") };
    let checked = agents::fetch(agent).await?;
    let name = options.name.map_or_else(|| library.free_agent_name(agent), Ok)?;
    let report = library.add_agent(&checked, &name)?;
    if options.json { return Ok(serde_json::to_string_pretty(&report)?); }
    Ok(format!("Added {agent} as {}. {} routine(s) added paused. Choose its model before your first chat.", report.name, report.jobs.len()))
}

fn list(library: &Library, json: bool, fresh: bool) -> Result<String> {
    let offers = agents::offers(library.root());
    if json {
        let rows: Vec<_> = offers.iter().map(|offer| serde_json::json!({"agent": offer.agent, "available": offer.available, "newer": offer.newer})).collect();
        return Ok(serde_json::to_string_pretty(&rows)?);
    }
    let mut out = String::new();
    for offer in &offers {
        let note = if offer.available { "" } else { " (needs a newer Mercury)" };
        writeln!(out, "{:<26}{}{note}", offer.agent.name, offer.agent.description)?;
    }
    if !fresh { out.push_str("\nCould not reach the marketplace. This is the saved list.\n"); }
    out.push_str("\nAdd one with: profile add <agent> [--name NAME]");
    Ok(out)
}
