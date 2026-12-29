use super::{
    graph::{self, GraphClient, GraphError},
    settings::Settings,
    summary,
};
use mercury_gateway_core::stock_plugins::{
    MeetingDeliveryInput, MeetingDeliveryOutcome, MeetingFailure, MeetingFailureKind,
    MeetingJobInput, MeetingProcessOutcome,
};
use reqwest::{Client, redirect::Policy};
use serde_json::Value;
use std::{path::Path, process::Stdio, time::Duration};
use tokio_util::sync::CancellationToken;

fn failure(kind: MeetingFailureKind, message: impl Into<String>) -> MeetingFailure {
    MeetingFailure {
        kind,
        message: message.into(),
    }
}

fn map_graph(error: GraphError) -> MeetingFailure {
    match error {
        GraphError::Permission(message) => failure(MeetingFailureKind::PermissionDenied, message),
        GraphError::RateLimited(message)
        | GraphError::Server(message)
        | GraphError::Transport(message) => failure(MeetingFailureKind::Retryable, message),
        GraphError::NotFound(message) => failure(MeetingFailureKind::ArtifactsUnavailable, message),
        GraphError::Rejected(message) | GraphError::Invalid(message) => {
            failure(MeetingFailureKind::Invalid, message)
        }
    }
}

fn artifacts_failure(meeting_id: &str, permission_error: Option<String>) -> MeetingFailure {
    match permission_error {
        Some(message) => failure(MeetingFailureKind::PermissionDenied, message),
        None => failure(
            MeetingFailureKind::ArtifactsUnavailable,
            format!("No usable transcript or recording is available for meeting {meeting_id}"),
        ),
    }
}

pub(super) async fn process(
    input: MeetingJobInput,
) -> Result<MeetingProcessOutcome, MeetingFailure> {
    let settings: Settings = serde_json::from_value(input.settings.clone())
        .map_err(|error| failure(MeetingFailureKind::Invalid, error.to_string()))?;
    let settings = settings.normalize();
    settings
        .validate()
        .map_err(|message| failure(MeetingFailureKind::Invalid, message))?;
    let client = GraphClient::new(&settings).map_err(map_graph)?;
    let parsed = graph::meeting_ids_from_notification(
        &input.notification.raw,
        &input.notification.notification_id,
    );
    let meeting = client
        .resolve_meeting(
            Some(&parsed.meeting_id),
            parsed.organizer_user_id.as_deref(),
            parsed.join_web_url.as_deref(),
        )
        .await
        .map_err(map_graph)?;
    let mut permission_error = None;
    let mut transcript = None;
    let mut strategy = "transcript";
    let mut artifact_id = String::new();
    match client.fetch_transcript(&meeting).await {
        Ok(Some((id, text))) if text.trim().len() >= settings.transcript_min_chars => {
            transcript = Some(text);
            artifact_id = id;
        }
        Ok(_) => {}
        Err(error) if error.is_permission() => permission_error = Some(error.message()),
        Err(error) => return Err(map_graph(error)),
    }
    if transcript.is_none() {
        if !settings.transcription_fallback {
            return Err(failure(
                MeetingFailureKind::ArtifactsUnavailable,
                format!(
                    "No usable transcript is available for meeting {} and recording transcription fallback is disabled",
                    meeting.meeting_id
                ),
            ));
        }
        let recording = match client.fetch_recording(&meeting).await {
            Ok(Some(recording)) => recording,
            Ok(None) => return Err(artifacts_failure(&meeting.meeting_id, permission_error)),
            Err(error) if error.is_permission() => {
                permission_error = Some(error.message());
                return Err(artifacts_failure(&meeting.meeting_id, permission_error));
            }
            Err(error) => return Err(map_graph(error)),
        };
        let samples = prepare_samples(&input.profile_root, &input.job_id, &recording).await?;
        let text = transcribe(&input.profile_root, &input.job_id, &samples).await?;
        if text.trim().is_empty() {
            return Err(failure(
                MeetingFailureKind::ArtifactsUnavailable,
                format!(
                    "Speech to text returned an empty transcript for meeting {}",
                    meeting.meeting_id
                ),
            ));
        }
        transcript = Some(text);
        strategy = "recording";
        artifact_id = recording.id;
    }
    let transcript = transcript.unwrap_or_default();
    let summary = summary::build(&meeting, &transcript, strategy, &artifact_id);
    Ok(MeetingProcessOutcome {
        meeting_id: meeting.meeting_id,
        organizer_user_id: meeting.organizer_user_id,
        join_web_url: meeting.join_web_url,
        strategy: strategy.into(),
        artifact_id,
        transcript,
        summary,
        title: meeting.subject,
    })
}

pub(super) async fn deliver(
    input: MeetingDeliveryInput,
) -> Result<MeetingDeliveryOutcome, MeetingFailure> {
    let settings: Settings = serde_json::from_value(input.settings.clone())
        .map_err(|error| failure(MeetingFailureKind::Invalid, error.to_string()))?;
    let settings = settings.normalize();
    settings
        .validate()
        .map_err(|message| failure(MeetingFailureKind::Invalid, message))?;
    let current = settings
        .target()
        .map_err(|message| failure(MeetingFailureKind::Invalid, message))?;
    if current != input.target {
        return Ok(MeetingDeliveryOutcome::DefiniteFailure {
            message: "Meeting delivery target changed before dispatch".into(),
        });
    }
    match input.target.mode.as_str() {
        "graph_chat" => {
            let client = GraphClient::new(&settings).map_err(map_graph)?;
            let chat_id = input.target.chat_id.as_deref().ok_or_else(|| {
                failure(
                    MeetingFailureKind::Invalid,
                    "Graph chat delivery requires chat_id",
                )
            })?;
            Ok(classify_graph_result(
                client.send_chat_message(chat_id, &input.summary).await,
            ))
        }
        "graph_channel" => {
            let client = GraphClient::new(&settings).map_err(map_graph)?;
            let team_id = input.target.team_id.as_deref().ok_or_else(|| {
                failure(
                    MeetingFailureKind::Invalid,
                    "Graph channel delivery requires team_id",
                )
            })?;
            let channel_id = input.target.channel_id.as_deref().ok_or_else(|| {
                failure(
                    MeetingFailureKind::Invalid,
                    "Graph channel delivery requires channel_id",
                )
            })?;
            Ok(classify_graph_result(
                client
                    .send_channel_message(team_id, channel_id, &input.summary)
                    .await,
            ))
        }
        "incoming_webhook" => {
            let url = settings
                .delivery
                .incoming_webhook_url
                .as_deref()
                .ok_or_else(|| {
                    failure(
                        MeetingFailureKind::Invalid,
                        "Incoming webhook delivery requires incoming_webhook_url",
                    )
                })?;
            let client = Client::builder()
                .timeout(Duration::from_secs(30))
                .redirect(Policy::none())
                .user_agent("Mercury-Teams-Meetings/0.5")
                .build()
                .map_err(|error| failure(MeetingFailureKind::Retryable, error.to_string()))?;
            let response = match client
                .post(url)
                .json(&serde_json::json!({"text": input.summary}))
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    return Ok(MeetingDeliveryOutcome::Unknown {
                        message: format!("Teams incoming webhook request failed: {error}"),
                    });
                }
            };
            let status = response.status();
            let bytes = response.bytes().await.unwrap_or_default();
            if status.is_success() {
                let id = serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .and_then(|value| value.get("id").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_else(|| "webhook-accepted".into());
                Ok(MeetingDeliveryOutcome::Confirmed { message_id: id })
            } else if status.is_server_error() || status.as_u16() == 429 {
                Ok(MeetingDeliveryOutcome::Unknown {
                    message: format!(
                        "Teams incoming webhook failed with HTTP {}",
                        status.as_u16()
                    ),
                })
            } else {
                Ok(MeetingDeliveryOutcome::DefiniteFailure {
                    message: format!(
                        "Teams incoming webhook rejected the message with HTTP {}",
                        status.as_u16()
                    ),
                })
            }
        }
        _ => Err(failure(
            MeetingFailureKind::Invalid,
            "Unsupported Teams delivery mode",
        )),
    }
}

fn classify_graph_result(result: Result<Value, GraphError>) -> MeetingDeliveryOutcome {
    match result {
        Ok(payload) => match payload
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            Some(id) => MeetingDeliveryOutcome::Confirmed {
                message_id: id.to_owned(),
            },
            None => MeetingDeliveryOutcome::Unknown {
                message: "Microsoft Graph accepted the message without returning an id".into(),
            },
        },
        Err(GraphError::Permission(message))
        | Err(GraphError::Rejected(message))
        | Err(GraphError::NotFound(message))
        | Err(GraphError::Invalid(message)) => MeetingDeliveryOutcome::DefiniteFailure { message },
        Err(GraphError::RateLimited(message))
        | Err(GraphError::Server(message))
        | Err(GraphError::Transport(message)) => MeetingDeliveryOutcome::Unknown { message },
    }
}

async fn prepare_samples(
    profile_root: &Path,
    job_id: &str,
    recording: &graph::RecordingArtifact,
) -> Result<Vec<i16>, MeetingFailure> {
    let directory = profile_root.join("tmp").join("teams-meetings").join(job_id);
    std::fs::create_dir_all(&directory).map_err(|error| {
        failure(
            MeetingFailureKind::Retryable,
            format!("Could not create meeting recording workspace: {error}"),
        )
    })?;
    let extension = recording
        .display_name
        .as_deref()
        .and_then(|name| Path::new(name).extension())
        .and_then(|extension| extension.to_str())
        .filter(|extension| {
            !extension.is_empty()
                && extension.len() <= 8
                && extension
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric())
        })
        .map(|extension| format!(".{}", extension.to_ascii_lowercase()))
        .unwrap_or_else(|| ".bin".into());
    let recording_path = directory.join(format!("recording{extension}"));
    std::fs::write(&recording_path, &recording.bytes).map_err(|error| {
        failure(
            MeetingFailureKind::Retryable,
            format!("Could not stage meeting recording: {error}"),
        )
    })?;
    if let Some(samples) = wav_samples(&recording.bytes) {
        let _ = std::fs::remove_dir_all(&directory);
        return Ok(samples);
    }
    let output = directory.join("audio.wav");
    let status = tokio::process::Command::new("ffmpeg")
        .args(["-y", "-i"])
        .arg(&recording_path)
        .args(["-ar", "16000", "-ac", "1"])
        .arg(&output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map_err(|error| {
            failure(
                MeetingFailureKind::ArtifactsUnavailable,
                format!("Recording fallback requires ffmpeg for audio extraction: {error}"),
            )
        })?;
    if !status.success() {
        let _ = std::fs::remove_dir_all(&directory);
        return Err(failure(
            MeetingFailureKind::ArtifactsUnavailable,
            "ffmpeg could not extract audio from the meeting recording",
        ));
    }
    let bytes = std::fs::read(&output).map_err(|error| {
        failure(
            MeetingFailureKind::Retryable,
            format!("Could not read extracted meeting audio: {error}"),
        )
    })?;
    let _ = std::fs::remove_dir_all(&directory);
    wav_samples(&bytes).ok_or_else(|| {
        failure(
            MeetingFailureKind::ArtifactsUnavailable,
            "Recording audio could not be decoded as 16 kHz mono PCM WAV",
        )
    })
}

fn wav_samples(bytes: &[u8]) -> Option<Vec<i16>> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut format = None;
    let mut data = None;
    let mut position = 12;
    while position + 8 <= bytes.len() {
        let id = &bytes[position..position + 4];
        let size = u32::from_le_bytes(bytes[position + 4..position + 8].try_into().ok()?) as usize;
        let start = position + 8;
        let end = start.checked_add(size)?.min(bytes.len());
        if id == b"fmt " && end - start >= 16 {
            let audio_format = u16::from_le_bytes([bytes[start], bytes[start + 1]]);
            let channels = u16::from_le_bytes([bytes[start + 2], bytes[start + 3]]);
            let sample_rate = u32::from_le_bytes(bytes[start + 4..start + 8].try_into().ok()?);
            let bits = u16::from_le_bytes([bytes[start + 14], bytes[start + 15]]);
            format = Some((audio_format, channels, sample_rate, bits));
        } else if id == b"data" {
            data = Some(bytes[start..end].to_vec());
        }
        position = start.checked_add(size + (size % 2))?;
    }
    let (audio_format, channels, sample_rate, bits) = format?;
    if audio_format != 1 || channels != 1 || sample_rate != 16_000 || bits != 16 {
        return None;
    }
    let data = data?;
    if data.len() < 2 || data.len() % 2 != 0 {
        return None;
    }
    let samples: Vec<i16> = data
        .chunks_exact(2)
        .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();
    (!samples.is_empty()).then_some(samples)
}

#[cfg(test)]
type TranscribeHook = fn(&[i16]) -> Result<String, String>;

#[cfg(test)]
static TRANSCRIBE: std::sync::Mutex<Option<TranscribeHook>> = std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_test_transcriber(hook: Option<TranscribeHook>) {
    *TRANSCRIBE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = hook;
}

async fn transcribe(
    profile_root: &Path,
    _job_id: &str,
    samples: &[i16],
) -> Result<String, MeetingFailure> {
    #[cfg(test)]
    if let Some(hook) = *TRANSCRIBE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
    {
        return hook(samples).map_err(|message| failure(MeetingFailureKind::Retryable, message));
    }
    let speech = mercury_engine::transcribe::Speech::default();
    let cancel = CancellationToken::new();
    speech
        .transcribe(
            profile_root.to_path_buf(),
            samples.to_vec(),
            String::new(),
            cancel,
        )
        .await
        .map_err(|error| {
            failure(
                MeetingFailureKind::Retryable,
                format!("Recording transcription failed: {error}"),
            )
        })
}
