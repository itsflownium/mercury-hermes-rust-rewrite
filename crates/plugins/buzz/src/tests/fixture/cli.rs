use crate::nostr::hex_encode;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
    time::Duration,
};

const CLI_SOURCE: &str = r####"
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 15) as usize] as char);
    }
    out
}

fn hex_decode(value: &str) -> Vec<u8> {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    for pair in bytes.chunks(2) {
        if pair.len() < 2 { break; }
        let digit = |b: u8| match b { b'0'..=b'9' => b - b'0', b'a'..=b'f' => b - b'a' + 10, b'A'..=b'F' => b - b'A' + 10, _ => 0 };
        out.push((digit(pair[0]) << 4) | digit(pair[1]));
    }
    out
}

fn json_escape(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 32 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn json_number(json: &str, key: &str) -> Option<i64> {
    let needle = format!("\"{}\":", key);
    let index = json.find(&needle)? + needle.len();
    let rest = &json[index..];
    let end = rest.find(|c: char| !c.is_ascii_digit() && c != '-').unwrap_or(rest.len());
    rest[..end].parse().ok()
}

fn json_string(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\":\"", key);
    let index = json.find(&needle)? + needle.len();
    let rest = &json[index..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

#[derive(Default)]
struct Channel { id: String, name: String, description: String, archived: bool }
#[derive(Default)]
struct Member { channel: String, pubkey: String, role: String }
#[derive(Default)]
struct EventRow { channel: String, json: String }
#[derive(Default)]
struct SendRow { channel: String, reply_to: String, content_hex: String, file_name: String, file_hex: String, event_id: String }
#[derive(Default)]
struct CallRow { command: String, key_in_args: bool, args_hex: String, stdin_hex: String }
#[derive(Default)]
struct RequestRow { command: String, channel: String, since: String, limit: String }

#[derive(Default)]
struct State {
    pubkey: String,
    display_name: String,
    channels: Vec<Channel>,
    dms: Vec<String>,
    members: Vec<Member>,
    events: Vec<EventRow>,
    sends: Vec<SendRow>,
    calls: Vec<CallRow>,
    requests: Vec<RequestRow>,
    send_mode: String,
    send_timeout_ms: u64,
    send_serial: u64,
    channels_denied: bool,
    dms_denied: bool,
    users_denied: bool,
}

fn parse_bool(value: &str) -> bool { value == "1" || value == "true" }

fn read_state(path: &PathBuf) -> State {
    let mut state = State { send_mode: "ok".into(), ..Default::default() };
    let Ok(text) = fs::read_to_string(path) else { return state; };
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else { continue; };
        match key {
            "pubkey" => state.pubkey = value.to_owned(),
            "display_name" => state.display_name = value.to_owned(),
            "channel" => {
                let parts: Vec<_> = value.splitn(4, '|').collect();
                if parts.len() == 4 {
                    state.channels.push(Channel { id: parts[0].into(), name: parts[1].into(), description: parts[2].into(), archived: parse_bool(parts[3]) });
                }
            }
            "dm" => state.dms.push(value.to_owned()),
            "member" => {
                let parts: Vec<_> = value.splitn(3, '|').collect();
                if parts.len() == 3 {
                    state.members.push(Member { channel: parts[0].into(), pubkey: parts[1].into(), role: parts[2].into() });
                }
            }
            "event" => {
                if let Some((channel, json)) = value.split_once('|') {
                    state.events.push(EventRow { channel: channel.into(), json: json.into() });
                }
            }
            "send" => {
                let parts: Vec<_> = value.splitn(6, '|').collect();
                if parts.len() == 6 {
                    state.sends.push(SendRow { channel: parts[0].into(), reply_to: parts[1].into(), content_hex: parts[2].into(), file_name: parts[3].into(), file_hex: parts[4].into(), event_id: parts[5].into() });
                }
            }
            "call" => {
                let parts: Vec<_> = value.splitn(4, '|').collect();
                if parts.len() == 4 {
                    state.calls.push(CallRow { command: parts[0].into(), key_in_args: parse_bool(parts[1]), args_hex: parts[2].into(), stdin_hex: parts[3].into() });
                }
            }
            "request" => {
                let parts: Vec<_> = value.splitn(4, '|').collect();
                if parts.len() == 4 {
                    state.requests.push(RequestRow { command: parts[0].into(), channel: parts[1].into(), since: parts[2].into(), limit: parts[3].into() });
                }
            }
            "send_mode" => state.send_mode = value.to_owned(),
            "send_timeout_ms" => state.send_timeout_ms = value.parse().unwrap_or(0),
            "send_serial" => state.send_serial = value.parse().unwrap_or(0),
            "channels_denied" => state.channels_denied = parse_bool(value),
            "dms_denied" => state.dms_denied = parse_bool(value),
            "users_denied" => state.users_denied = parse_bool(value),
            _ => {}
        }
    }
    state
}

fn write_state(path: &PathBuf, state: &State) {
    let mut out = String::new();
    out.push_str(&format!("pubkey={}\n", state.pubkey));
    out.push_str(&format!("display_name={}\n", state.display_name));
    for channel in &state.channels {
        out.push_str(&format!("channel={}|{}|{}|{}\n", channel.id, channel.name, channel.description, if channel.archived { "1" } else { "0" }));
    }
    for dm in &state.dms { out.push_str(&format!("dm={}\n", dm)); }
    for member in &state.members {
        out.push_str(&format!("member={}|{}|{}\n", member.channel, member.pubkey, member.role));
    }
    for event in &state.events { out.push_str(&format!("event={}|{}\n", event.channel, event.json)); }
    for send in &state.sends {
        out.push_str(&format!("send={}|{}|{}|{}|{}|{}\n", send.channel, send.reply_to, send.content_hex, send.file_name, send.file_hex, send.event_id));
    }
    for call in &state.calls {
        out.push_str(&format!("call={}|{}|{}|{}\n", call.command, if call.key_in_args { "1" } else { "0" }, call.args_hex, call.stdin_hex));
    }
    for request in &state.requests {
        out.push_str(&format!("request={}|{}|{}|{}\n", request.command, request.channel, request.since, request.limit));
    }
    out.push_str(&format!("send_mode={}\n", state.send_mode));
    out.push_str(&format!("send_timeout_ms={}\n", state.send_timeout_ms));
    out.push_str(&format!("send_serial={}\n", state.send_serial));
    out.push_str(&format!("channels_denied={}\n", if state.channels_denied { "1" } else { "0" }));
    out.push_str(&format!("dms_denied={}\n", if state.dms_denied { "1" } else { "0" }));
    out.push_str(&format!("users_denied={}\n", if state.users_denied { "1" } else { "0" }));
    let temp = path.with_extension("tmp");
    if fs::write(&temp, out).is_ok() {
        if fs::rename(&temp, path).is_err() {
            let _ = fs::remove_file(path);
            let _ = fs::rename(&temp, path);
        }
    }
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter().position(|arg| arg == flag).and_then(|index| args.get(index + 1)).cloned()
}

fn channel_exists(state: &State, channel: &str) -> bool {
    state.channels.iter().any(|row| row.id == channel) || state.dms.iter().any(|row| row == channel)
}

fn is_member(state: &State, channel: &str) -> bool {
    state.members.iter().any(|member| member.channel == channel && member.pubkey == state.pubkey)
}

fn error_json(category: &str, message: &str) -> String {
    format!("{{\"error\":\"{}\",\"message\":\"{}\"}}", json_escape(category), json_escape(message))
}

struct Lock(PathBuf);
impl Drop for Lock {
    fn drop(&mut self) { let _ = fs::remove_file(&self.0); }
}

fn acquire_lock(path: &PathBuf) -> Lock {
    for _ in 0..600 {
        if OpenOptions::new().write(true).create_new(true).open(path).is_ok() {
            return Lock(path.clone());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Lock(path.clone())
}

fn now_seconds() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn dispatch(args: &[String], state: &mut State, stdin: &str, state_path: &PathBuf) -> (i32, String, String) {
    let command = args.iter().take(2).cloned().collect::<Vec<_>>().join(" ");
    if !["users get", "channels list", "channels members", "dms list", "messages get", "messages send"].contains(&command.as_str()) {
        return (1, String::new(), error_json("unsupported", "unsupported command"));
    }
    if command == "users get" {
        if state.users_denied {
            return (1, String::new(), error_json("unauthorized", "not a community member"));
        }
        let target = arg_value(args, "--pubkey").unwrap_or_else(|| state.pubkey.clone());
        if target == state.pubkey {
            return (0, format!("[{{\"pubkey\":\"{}\",\"display_name\":\"{}\"}}]", state.pubkey, json_escape(&state.display_name)), String::new());
        }
        return (0, "[]".into(), String::new());
    }
    if command == "channels list" {
        if state.channels_denied {
            return (1, String::new(), error_json("unauthorized", "not a community member"));
        }
        let rows: Vec<String> = state.channels.iter().map(|channel| format!(
            "{{\"channel_id\":\"{}\",\"name\":\"{}\",\"description\":\"{}\",\"archived\":{}}}",
            json_escape(&channel.id), json_escape(&channel.name), json_escape(&channel.description), if channel.archived { "true" } else { "false" }
        )).collect();
        return (0, format!("[{}]", rows.join(",")), String::new());
    }
    if command == "dms list" {
        if state.dms_denied {
            return (1, String::new(), error_json("unauthorized", "not a community member"));
        }
        let rows: Vec<String> = state.dms.iter().map(|dm| format!("{{\"dm_id\":\"{}\"}}", json_escape(dm))).collect();
        return (0, format!("[{}]", rows.join(",")), String::new());
    }
    if command == "channels members" {
        let Some(channel) = arg_value(args, "--channel") else {
            return (1, String::new(), error_json("invalid", "missing channel"));
        };
        if !channel_exists(state, &channel) {
            return (1, String::new(), error_json("restricted", "not a channel member"));
        }
        let rows: Vec<String> = state.members.iter().filter(|member| member.channel == channel).map(|member| format!(
            "{{\"pubkey\":\"{}\",\"role\":\"{}\"}}", json_escape(&member.pubkey), json_escape(&member.role)
        )).collect();
        return (0, format!("[{}]", rows.join(",")), String::new());
    }
    if command == "messages get" {
        let Some(channel) = arg_value(args, "--channel") else {
            return (1, String::new(), error_json("invalid", "missing channel"));
        };
        let limit = arg_value(args, "--limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(50);
        let since = arg_value(args, "--since").and_then(|v| v.parse::<i64>().ok());
        state.requests.push(RequestRow { command: "messages_get".into(), channel: channel.clone(), since: since.map(|v| v.to_string()).unwrap_or_else(|| "-".into()), limit: limit.to_string() });
        if !channel_exists(state, &channel) {
            return (1, String::new(), error_json("restricted", "not a channel member"));
        }
        let mut rows: Vec<(i64, String, String)> = state.events.iter().filter(|event| event.channel == channel).filter_map(|event| {
            let created_at = json_number(&event.json, "created_at")?;
            let id = json_string(&event.json, "id")?;
            Some((created_at, id, event.json.clone()))
        }).filter(|(created_at, _, _)| since.is_none_or(|since| *created_at >= since)).collect();
        rows.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        rows.truncate(limit);
        let json: Vec<String> = rows.into_iter().map(|(_, _, json)| json).collect();
        return (0, format!("[{}]", json.join(",")), String::new());
    }
    // messages send
    let Some(channel) = arg_value(args, "--channel") else {
        return (1, String::new(), error_json("invalid", "missing channel"));
    };
    let reply_to = arg_value(args, "--reply-to").unwrap_or_else(|| "-".into());
    let file_path = arg_value(args, "--file");
    let mut file_name = "-".to_owned();
    let mut file_hex = "-".to_owned();
    if let Some(path) = &file_path {
        let path_buf = PathBuf::from(path);
        let Ok(bytes) = fs::read(&path_buf) else {
            return (1, String::new(), error_json("invalid", "media file not found"));
        };
        file_name = path_buf.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        file_hex = hex_encode(&bytes);
    }
    if !channel_exists(state, &channel) || !is_member(state, &channel) {
        return (1, String::new(), error_json("restricted", "not a channel member"));
    }
    match state.send_mode.as_str() {
        "restricted" => return (1, String::new(), error_json("restricted", "not a channel member")),
        "accepted_false" => return (0, "{\"accepted\":false,\"message\":\"message was not accepted\"}".into(), String::new()),
        "empty_receipt" => return (0, "{}".into(), String::new()),
        "invalid_json" => return (0, "not json".into(), String::new()),
        "bad_event_id" => return (0, "{\"accepted\":true,\"event_id\":\"abc\"}".into(), String::new()),
        "exit2" => return (2, String::new(), error_json("rate_limited", "slow down")),
        _ => {}
    }
    state.send_serial += 1;
    let serial = state.send_serial;
    let event_id = if state.send_mode == "partial_exit" { "partial".into() } else { format!("{:064x}", 1000 + serial) };
    state.sends.push(SendRow {
        channel: channel.clone(),
        reply_to,
        content_hex: hex_encode(stdin.as_bytes()),
        file_name,
        file_hex,
        event_id: event_id.clone(),
    });
    match state.send_mode.as_str() {
        "partial_exit" => {
            write_state(state_path, state);
            (1, String::new(), String::new())
        }
        "timeout" => {
            write_state(state_path, state);
            let wait = state.send_timeout_ms.max(200);
            std::thread::sleep(Duration::from_millis(wait));
            (0, format!("{{\"accepted\":true,\"event_id\":\"{}\"}}", event_id), String::new())
        }
        _ => (0, format!("{{\"accepted\":true,\"event_id\":\"{}\"}}", event_id), String::new()),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().to_path_buf();
    let state_path = dir.join("buzz-fixture-state");
    let lock = acquire_lock(&dir.join("buzz-fixture-lock"));
    let mut state = read_state(&state_path);
    let key = std::env::var("BUZZ_PRIVATE_KEY").unwrap_or_default();
    let relay = std::env::var("BUZZ_RELAY_URL").unwrap_or_default();
    let mut stdin = String::new();
    if args.first().map(String::as_str) == Some("messages") && args.get(1).map(String::as_str) == Some("send") {
        let _ = std::io::stdin().read_to_string(&mut stdin);
    }
    let command = args.iter().take(2).cloned().collect::<Vec<_>>().join(" ");
    let key_in_args = !key.is_empty() && args.iter().any(|arg| arg == &key || arg.contains(&key));
    state.calls.push(CallRow {
        command,
        key_in_args,
        args_hex: hex_encode(args.join("\u{1f}").as_bytes()),
        stdin_hex: hex_encode(stdin.as_bytes()),
    });
    let (code, out, err) = if relay.trim().is_empty() || key.trim().is_empty() {
        (1, String::new(), error_json("config", "missing Buzz environment"))
    } else {
        dispatch(&args, &mut state, &stdin, &state_path)
    };
    write_state(&state_path, &state);
    drop(lock);
    if !out.is_empty() {
        print!("{}", out);
        let _ = std::io::stdout().flush();
    }
    if !err.is_empty() {
        eprint!("{}", err);
        let _ = std::io::stderr().flush();
    }
    std::process::exit(code);
}
"####;

static COMPILED: OnceLock<PathBuf> = OnceLock::new();

fn compiled_cli() -> &'static PathBuf {
    COMPILED.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("mercury-buzz-cli-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("buzz_fixture.rs");
        fs::write(&source, CLI_SOURCE).unwrap();
        let binary = dir.join(if cfg!(windows) {
            "buzz-cli.exe"
        } else {
            "buzz-cli"
        });
        let output = Command::new("rustc")
            .arg("--edition=2021")
            .arg("-O")
            .arg("-o")
            .arg(&binary)
            .arg(&source)
            .output()
            .expect("run rustc for Buzz CLI fixture");
        assert!(
            output.status.success(),
            "Buzz CLI fixture did not compile: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        binary
    })
}

struct FixtureLock {
    path: PathBuf,
}

impl Drop for FixtureLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Clone, Debug)]
pub struct CliFixture {
    pub dir: PathBuf,
    pub cli_path: PathBuf,
    state_path: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct ChannelRow {
    pub id: String,
    pub name: String,
    pub description: String,
    pub archived: bool,
}

#[derive(Clone, Debug, Default)]
pub struct MemberRow {
    pub channel: String,
    pub pubkey: String,
    pub role: String,
}

#[derive(Clone, Debug, Default)]
pub struct SendRow {
    pub channel: String,
    pub reply_to: String,
    pub content: String,
    pub file_name: String,
    pub file: Vec<u8>,
    pub event_id: String,
}

#[derive(Clone, Debug, Default)]
pub struct CallRow {
    pub command: String,
    pub key_in_args: bool,
    pub args: Vec<String>,
    pub stdin: String,
}

#[derive(Clone, Debug, Default)]
pub struct RequestRow {
    pub command: String,
    pub channel: String,
    pub since: Option<i64>,
    pub limit: usize,
}

#[derive(Clone, Debug, Default)]
pub struct CliState {
    pub pubkey: String,
    pub display_name: String,
    pub channels: Vec<ChannelRow>,
    pub dms: Vec<String>,
    pub members: Vec<MemberRow>,
    pub events: Vec<(String, String)>,
    pub sends: Vec<SendRow>,
    pub calls: Vec<CallRow>,
    pub requests: Vec<RequestRow>,
    pub send_mode: String,
    pub send_timeout_ms: u64,
    pub send_serial: u64,
    pub channels_denied: bool,
    pub dms_denied: bool,
    pub users_denied: bool,
}

fn decode_hex(value: &str) -> Vec<u8> {
    crate::nostr::hex_decode(value, value.len() / 2).unwrap_or_default()
}

impl CliFixture {
    pub fn new(dir: &Path, pubkey: &str) -> Self {
        let fixture_dir = dir.join("buzz-cli");
        fs::create_dir_all(&fixture_dir).unwrap();
        let cli_path = fixture_dir.join(if cfg!(windows) {
            "buzz-cli.exe"
        } else {
            "buzz-cli"
        });
        fs::copy(compiled_cli(), &cli_path).unwrap();
        let fixture = Self {
            dir: fixture_dir,
            cli_path,
            state_path: dir.join("buzz-cli").join("buzz-fixture-state"),
        };
        let state = CliState {
            pubkey: pubkey.to_owned(),
            display_name: "Fixture Bot".into(),
            send_mode: "ok".into(),
            ..Default::default()
        };
        fixture.write(&state);
        fixture
    }

    fn lock(&self) -> FixtureLock {
        let path = self.dir.join("buzz-fixture-lock");
        for _ in 0..2000 {
            if fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .is_ok()
            {
                return FixtureLock { path };
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        FixtureLock { path }
    }

    pub fn write(&self, state: &CliState) {
        let _lock = self.lock();
        self.write_unlocked(state);
    }

    fn write_unlocked(&self, state: &CliState) {
        let mut out = String::new();
        out.push_str(&format!("pubkey={}\n", state.pubkey));
        out.push_str(&format!("display_name={}\n", state.display_name));
        for channel in &state.channels {
            out.push_str(&format!(
                "channel={}|{}|{}|{}\n",
                channel.id,
                channel.name,
                channel.description,
                if channel.archived { "1" } else { "0" }
            ));
        }
        for dm in &state.dms {
            out.push_str(&format!("dm={dm}\n"));
        }
        for member in &state.members {
            out.push_str(&format!(
                "member={}|{}|{}\n",
                member.channel, member.pubkey, member.role
            ));
        }
        for (channel, event) in &state.events {
            out.push_str(&format!("event={channel}|{event}\n"));
        }
        for send in &state.sends {
            out.push_str(&format!(
                "send={}|{}|{}|{}|{}|{}\n",
                send.channel,
                send.reply_to,
                hex_encode(send.content.as_bytes()),
                send.file_name,
                hex_encode(&send.file),
                send.event_id
            ));
        }
        for call in &state.calls {
            out.push_str(&format!(
                "call={}|{}|{}|{}\n",
                call.command,
                if call.key_in_args { "1" } else { "0" },
                hex_encode(call.args.join("\u{1f}").as_bytes()),
                hex_encode(call.stdin.as_bytes())
            ));
        }
        for request in &state.requests {
            out.push_str(&format!(
                "request={}|{}|{}|{}\n",
                request.command,
                request.channel,
                request
                    .since
                    .map(|since| since.to_string())
                    .unwrap_or_else(|| "-".into()),
                request.limit
            ));
        }
        out.push_str(&format!("send_mode={}\n", state.send_mode));
        out.push_str(&format!("send_timeout_ms={}\n", state.send_timeout_ms));
        out.push_str(&format!("send_serial={}\n", state.send_serial));
        out.push_str(&format!(
            "channels_denied={}\n",
            if state.channels_denied { "1" } else { "0" }
        ));
        out.push_str(&format!(
            "dms_denied={}\n",
            if state.dms_denied { "1" } else { "0" }
        ));
        out.push_str(&format!(
            "users_denied={}\n",
            if state.users_denied { "1" } else { "0" }
        ));
        let temp = self.state_path.with_extension("tmp");
        fs::write(&temp, out).unwrap();
        if fs::rename(&temp, &self.state_path).is_err() {
            let _ = fs::remove_file(&self.state_path);
            fs::rename(&temp, &self.state_path).unwrap();
        }
    }

    pub fn read(&self) -> CliState {
        let _lock = self.lock();
        self.read_unlocked()
    }

    fn read_unlocked(&self) -> CliState {
        let text = fs::read_to_string(&self.state_path).unwrap_or_default();
        let mut state = CliState {
            send_mode: "ok".into(),
            ..Default::default()
        };
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key {
                "pubkey" => state.pubkey = value.into(),
                "display_name" => state.display_name = value.into(),
                "channel" => {
                    let parts: Vec<_> = value.splitn(4, '|').collect();
                    if parts.len() == 4 {
                        state.channels.push(ChannelRow {
                            id: parts[0].into(),
                            name: parts[1].into(),
                            description: parts[2].into(),
                            archived: parts[3] == "1",
                        });
                    }
                }
                "dm" => state.dms.push(value.into()),
                "member" => {
                    let parts: Vec<_> = value.splitn(3, '|').collect();
                    if parts.len() == 3 {
                        state.members.push(MemberRow {
                            channel: parts[0].into(),
                            pubkey: parts[1].into(),
                            role: parts[2].into(),
                        });
                    }
                }
                "event" => {
                    if let Some((channel, json)) = value.split_once('|') {
                        state.events.push((channel.into(), json.into()));
                    }
                }
                "send" => {
                    let parts: Vec<_> = value.splitn(6, '|').collect();
                    if parts.len() == 6 {
                        state.sends.push(SendRow {
                            channel: parts[0].into(),
                            reply_to: parts[1].into(),
                            content: String::from_utf8_lossy(&decode_hex(parts[2])).into_owned(),
                            file_name: parts[3].into(),
                            file: decode_hex(parts[4]),
                            event_id: parts[5].into(),
                        });
                    }
                }
                "call" => {
                    let parts: Vec<_> = value.splitn(4, '|').collect();
                    if parts.len() == 4 {
                        let args_raw = String::from_utf8_lossy(&decode_hex(parts[2])).into_owned();
                        let args = if args_raw.is_empty() {
                            Vec::new()
                        } else {
                            args_raw.split('\u{1f}').map(str::to_owned).collect()
                        };
                        state.calls.push(CallRow {
                            command: parts[0].into(),
                            key_in_args: parts[1] == "1",
                            args,
                            stdin: String::from_utf8_lossy(&decode_hex(parts[3])).into_owned(),
                        });
                    }
                }
                "request" => {
                    let parts: Vec<_> = value.splitn(4, '|').collect();
                    if parts.len() == 4 {
                        state.requests.push(RequestRow {
                            command: parts[0].into(),
                            channel: parts[1].into(),
                            since: (parts[2] != "-").then(|| parts[2].parse().unwrap_or(0)),
                            limit: parts[3].parse().unwrap_or(0),
                        });
                    }
                }
                "send_mode" => state.send_mode = value.into(),
                "send_timeout_ms" => state.send_timeout_ms = value.parse().unwrap_or(0),
                "send_serial" => state.send_serial = value.parse().unwrap_or(0),
                "channels_denied" => state.channels_denied = value == "1",
                "dms_denied" => state.dms_denied = value == "1",
                "users_denied" => state.users_denied = value == "1",
                _ => {}
            }
        }
        state
    }

    pub fn update(&self, change: impl FnOnce(&mut CliState)) {
        let _lock = self.lock();
        let mut state = self.read_unlocked();
        change(&mut state);
        self.write_unlocked(&state);
    }

    pub fn add_channel(&self, id: &str, name: &str, description: &str, pubkeys: &[&str]) {
        self.update(|state| {
            state.channels.push(ChannelRow {
                id: id.into(),
                name: name.into(),
                description: description.into(),
                archived: false,
            });
            for pubkey in pubkeys {
                state.members.push(MemberRow {
                    channel: id.into(),
                    pubkey: (*pubkey).into(),
                    role: "member".into(),
                });
            }
        });
    }

    pub fn add_dm(&self, id: &str, pubkeys: &[&str]) {
        self.update(|state| {
            state.dms.push(id.into());
            for pubkey in pubkeys {
                state.members.push(MemberRow {
                    channel: id.into(),
                    pubkey: (*pubkey).into(),
                    role: "member".into(),
                });
            }
        });
    }

    pub fn add_event(&self, channel: &str, event: &Value) {
        let json = serde_json::to_string(event).unwrap();
        self.update(|state| state.events.push((channel.into(), json)));
    }

    pub fn remove_member(&self, channel: &str, pubkey: &str) {
        self.update(|state| {
            state
                .members
                .retain(|member| !(member.channel == channel && member.pubkey == pubkey));
        });
    }

    pub fn remove_channel(&self, channel: &str) {
        self.update(|state| {
            state.channels.retain(|row| row.id != channel);
            state.members.retain(|member| member.channel != channel);
        });
    }

    pub fn set_send_mode(&self, mode: &str, timeout_ms: u64) {
        self.update(|state| {
            state.send_mode = mode.into();
            state.send_timeout_ms = timeout_ms;
        });
    }

    pub fn sends(&self) -> Vec<SendRow> {
        self.read().sends
    }

    pub fn calls(&self) -> Vec<CallRow> {
        self.read().calls
    }

    pub fn requests(&self) -> Vec<RequestRow> {
        self.read().requests
    }
}

pub fn install_buzz_package(root: &Path, enabled: bool) {
    use flate2::{Compression, write::GzEncoder};
    use mercury_engine::plugins::{Installed, PluginProvenance, PluginSource, updates};
    use std::io::Write;
    let plugins = root.join("plugins");
    fs::create_dir_all(&plugins).unwrap();
    let sha = "a".repeat(40);
    let row = serde_json::json!([
        "buzz",
        "Buzz fixture catalog package",
        "platform",
        "https://example.test/buzz",
        "Buzz",
        "https://example.test/fixtures/plugins",
        sha,
        "",
        [],
        false
    ]);
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&serde_json::to_vec(&vec![row]).unwrap())
        .unwrap();
    let gz = encoder.finish().unwrap();
    fs::write(plugins.join("catalog.json.gz"), &gz).unwrap();
    let rows = updates::parse(&gz).unwrap();
    let source = PluginSource::from_catalog(&rows[0].entry).unwrap();
    let checkout = plugins.join("buzz");
    fs::create_dir_all(&checkout).unwrap();
    fs::write(
        checkout.join("plugin.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "name": "buzz",
            "version": "0.1.0-fixture",
            "description": "Fixture"
        }))
        .unwrap(),
    )
    .unwrap();
    let provenance = PluginProvenance::capture(source, &checkout, &[], None).unwrap();
    let installed = Installed {
        name: "buzz".into(),
        title: "Buzz".into(),
        version: "0.1.0-fixture".into(),
        description: "Fixture".into(),
        sha: rows[0].entry.sha.clone(),
        enabled,
        servers: vec![],
        skills: vec![],
        revision: 0,
        python_package_generation: None,
        provenance: Some(provenance),
    };
    fs::write(
        plugins.join("installed.json"),
        serde_json::to_vec_pretty(&vec![installed]).unwrap(),
    )
    .unwrap();
}

pub fn write_buzz_catalog_only(root: &Path) {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    let plugins = root.join("plugins");
    fs::create_dir_all(&plugins).unwrap();
    let sha = "a".repeat(40);
    let row = serde_json::json!([
        "buzz",
        "Buzz fixture catalog package",
        "platform",
        "https://example.test/buzz",
        "Buzz",
        "https://example.test/fixtures/plugins",
        sha,
        "",
        [],
        false
    ]);
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&serde_json::to_vec(&vec![row]).unwrap())
        .unwrap();
    fs::write(plugins.join("catalog.json.gz"), encoder.finish().unwrap()).unwrap();
}

pub fn disable_buzz_package(root: &Path) {
    use mercury_engine::plugins::Installed;
    let path = root.join("plugins/installed.json");
    let mut installed: Vec<Installed> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for package in &mut installed {
        if package.name == "buzz" {
            package.enabled = false;
        }
    }
    fs::write(path, serde_json::to_vec(&installed).unwrap()).unwrap();
}
