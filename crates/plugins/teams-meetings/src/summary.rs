use super::graph::ResolvedMeeting;

pub(super) fn build(
    meeting: &ResolvedMeeting,
    transcript: &str,
    strategy: &str,
    artifact_id: &str,
) -> String {
    let lines: Vec<&str> = transcript
        .lines()
        .map(|line| line.trim().trim_start_matches(['-', '*', ' ', '\t']))
        .filter(|line| !line.is_empty())
        .collect();
    let lowered: Vec<String> = lines.iter().map(|line| line.to_lowercase()).collect();
    let summary: String = lines.iter().take(3).copied().collect::<Vec<_>>().join(" ");
    let summary = truncate(summary.trim(), 1200);
    let decisions: Vec<&str> = lines
        .iter()
        .zip(&lowered)
        .filter(|(_, low)| low.contains("decide") || low.contains("decision"))
        .map(|(line, _)| *line)
        .take(6)
        .collect();
    let actions: Vec<&str> = lines
        .iter()
        .zip(&lowered)
        .filter(|(_, low)| {
            low.starts_with("action:")
                || low.starts_with("todo:")
                || low.starts_with("next step:")
                || low.starts_with("follow up:")
        })
        .map(|(line, _)| *line)
        .take(8)
        .collect();
    let risks: Vec<&str> = lines
        .iter()
        .zip(&lowered)
        .filter(|(_, low)| low.contains("risk") || low.contains("blocker"))
        .map(|(line, _)| *line)
        .take(6)
        .collect();
    let title = meeting
        .subject
        .as_deref()
        .filter(|subject| !subject.trim().is_empty())
        .unwrap_or("Teams meeting");
    let confidence = if transcript.trim().len() < 300 {
        "low"
    } else {
        "medium"
    };
    let source = match strategy {
        "transcript" => format!("transcript {artifact_id}"),
        "recording" => format!("recording {artifact_id} (speech to text)"),
        other => format!("{other} {artifact_id}"),
    };
    let bullets = |items: &[&str]| {
        if items.is_empty() {
            "- None".to_owned()
        } else {
            items
                .iter()
                .map(|item| format!("- {item}"))
                .collect::<Vec<_>>()
                .join("\n")
        }
    };
    let mut metadata = Vec::new();
    if let Some(start) = meeting
        .start
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        let end = meeting
            .end
            .as_deref()
            .filter(|value| !value.trim().is_empty());
        metadata.push(match end {
            Some(end) => format!("When: {start} to {end}"),
            None => format!("When: {start}"),
        });
    }
    if !meeting.participants.is_empty() {
        metadata.push(format!("Participants: {}", meeting.participants.join(", ")));
    }
    let metadata = if metadata.is_empty() {
        String::new()
    } else {
        format!("\n{}", metadata.join("\n"))
    };
    format!(
        "Meeting summary: {title}\nSource: {source}{metadata}\n\nSummary:\n{}\n\nKey decisions:\n{}\n\nAction items:\n{}\n\nRisks:\n{}\n\nConfidence: {confidence}",
        if summary.is_empty() {
            "No transcript content was available."
        } else {
            &summary
        },
        bullets(&decisions),
        bullets(&actions),
        bullets(&risks),
    )
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    text.chars().take(max).collect()
}
