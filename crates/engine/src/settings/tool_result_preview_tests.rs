use super::*;
use serde_json::{Value, json};

const HANDLE: &str = "proc_0123456789abcdef01234567";

fn terminal(output: &str, exit_code: i64) -> String {
    json!({"output":output,"stdout":output,"stderr":"","truncated":false,
        "session_id":HANDLE,"pid":4242,"status":"exited","exit_code":exit_code,"cwd":"C:\\work"})
    .to_string()
}

/// The ends a preview kept and the counts its marker claims they left out.
fn elision(text: &str) -> (String, usize, String, String) {
    let open = text.find("[… ").expect("elision marker");
    let close = open + text[open..].find(" …]\n").expect("closed marker");
    let marker = &text[open + "[… ".len()..close];
    let omitted = marker
        .split(' ')
        .next()
        .unwrap()
        .replace(',', "")
        .parse::<usize>()
        .expect("omitted bytes");
    let end = close + " …]\n".len();
    (
        text[..open].to_owned(),
        omitted,
        marker.to_owned(),
        text[end..].to_owned(),
    )
}

#[test]
fn a_long_failing_command_keeps_both_ends_the_exit_status_and_the_log_handle() {
    let settings = ProfileSettings::default();
    let mut output = String::new();
    for i in 1..=2600 {
        output.push_str(&format!("compiling crate number {i}\n"));
    }
    output.push_str("error: could not compile `mercury` (bin \"mercury-desktop\")\n");
    let bounded = settings.bound_tool_result(terminal(&output, 1));
    assert!(
        bounded.len() <= settings.tool_output_bytes,
        "{} bytes exceeds {}",
        bounded.len(),
        settings.tool_output_bytes
    );
    let shown: Value = serde_json::from_str(&bounded).expect("the preview is one JSON result");
    assert_eq!(
        shown["exit_code"], 1,
        "the exit status is not part of the preview"
    );
    assert_eq!(
        shown["session_id"], HANDLE,
        "the process handle survives the preview"
    );
    let text = shown["output"].as_str().expect("visible output");
    assert!(
        text.starts_with("compiling crate number 1\n"),
        "the beginning is kept"
    );
    assert!(
        text.ends_with("error: could not compile `mercury` (bin \"mercury-desktop\")\n"),
        "the diagnostic at the end is kept"
    );
    let (head, omitted, marker, tail) = elision(text);
    assert!(
        output.starts_with(&head) && output.ends_with(&tail),
        "the ends are the command's own bytes"
    );
    assert_eq!(
        head.len() + tail.len() + omitted,
        output.len(),
        "the marker counts every byte it dropped"
    );
    assert!(
        marker.contains("process_manage") && marker.contains(HANDLE),
        "the retained log is named: {marker}"
    );
    assert!(
        shown["stdout"]
            .as_str()
            .is_some_and(|stdout| stdout.len() < output.len()),
        "the alias field is bounded with the same rules"
    );
}

#[test]
fn a_short_result_is_returned_byte_for_byte() {
    let settings = ProfileSettings::default();
    let text = terminal("ok\n", 0);
    assert_eq!(
        settings.bound_tool_result(text.clone()),
        text,
        "an ordinary result is untouched"
    );
    let plain = settings.bound_tool_result("plain tool text".into());
    assert_eq!(
        plain, "plain tool text",
        "a non-JSON result below the budget is untouched"
    );
}

#[test]
fn multibyte_and_escaped_output_keeps_both_ends_inside_the_byte_budget() {
    let settings = ProfileSettings {
        tool_output_bytes: 2048,
        ..Default::default()
    };
    let mut output = String::from("開始: ビルド\n");
    for i in 0..400 {
        output.push_str(&format!("行 {i} \"quoted\" \\ backslash \t tab\n"));
    }
    output.push_str("失敗: 診断はここ\n");
    let bounded = settings.bound_tool_result(terminal(&output, 101));
    assert!(
        bounded.len() <= 2048,
        "{} bytes exceeds the serialized budget",
        bounded.len()
    );
    let shown: Value =
        serde_json::from_str(&bounded).expect("escaped output stays one JSON result");
    assert_eq!(shown["exit_code"], 101, "the exit status survives escaping");
    assert_eq!(shown["session_id"], HANDLE, "the handle survives escaping");
    let text = shown["output"].as_str().expect("visible output");
    assert!(
        text.starts_with("開始: ビルド\n"),
        "the multibyte beginning is kept"
    );
    assert!(
        text.ends_with("失敗: 診断はここ\n"),
        "the multibyte diagnostic is kept"
    );
}

#[test]
fn a_result_without_a_process_handle_names_no_log() {
    let settings = ProfileSettings::default();
    let mut output = String::new();
    for i in 1..=2600 {
        output.push_str(&format!("line {i}\n"));
    }
    let bounded = settings
        .bound_tool_result(json!({"output":output,"exit_code":1,"timed_out":false}).to_string());
    assert!(bounded.len() <= settings.tool_output_bytes);
    assert!(bounded.contains("omitted"), "the elision is still marked");
    assert!(
        !bounded.contains("process_manage"),
        "no retained result means no log to name"
    );
}

#[test]
fn an_unconfirmed_owner_names_no_log() {
    let settings = ProfileSettings::default();
    let mut output = String::new();
    for i in 1..=2600 {
        output.push_str(&format!("line {i}\n"));
    }
    let bounded = settings.bound_tool_result(
        json!({"output":output,"session_id":HANDLE,"status":"unknown"}).to_string(),
    );
    assert!(bounded.contains("omitted"));
    assert!(
        !bounded.contains("process_manage"),
        "an unknown outcome has no log to page"
    );
}

/// A result of `lines` uniform ten-byte lines, so a window's geometry is readable.
fn uniform(lines: usize) -> String {
    (1..=lines).map(|i| format!("{i:02}abcdefg\n")).collect()
}

#[test]
fn the_window_keeps_five_head_lines_and_the_last_line() {
    let settings = ProfileSettings {
        tool_output_lines: 7,
        ..Default::default()
    };
    let output = uniform(40);
    assert_eq!(
        settings.preview_text(&output, 190, None).as_deref(),
        Some(
            "01abcdefg\n02abcdefg\n03abcdefg\n04abcdefg\n05abcdefg\n[… 340 bytes (34 of 40 lines) omitted …]\n40abcdefg\n"
        ),
        "the line caps of a seven-line window: five head lines, one tail line, no spare byte"
    );
}

#[test]
fn a_hint_is_paid_for_out_of_the_window() {
    let settings = ProfileSettings {
        tool_output_lines: 7,
        ..Default::default()
    };
    let output = uniform(40);
    assert_eq!(
        settings
            .preview_text(&output, 190, Some("read the log"))
            .as_deref(),
        Some(
            "01abcdefg\n02abcdefg\n03abcdefg\n[… 361 bytes (37 of 40 lines) omitted; read the log …]\n0abcdefg\n"
        ),
        "the marker's own hint shrinks the window instead of overrunning the budget"
    );
}

#[test]
fn a_last_line_that_outgrew_the_window_keeps_its_last_bytes() {
    let settings = ProfileSettings {
        tool_output_lines: 7,
        ..Default::default()
    };
    let output = uniform(40);
    assert_eq!(
        settings
            .preview_text(&output, 170, Some("read the log"))
            .as_deref(),
        Some(
            "01abcdefg\n02abcdefg\n[… 375 bytes (38 of 40 lines) omitted; read the log …]\ndefg\n"
        ),
        "when no whole tail line fits, the window keeps the bytes at the end of the field"
    );
}

#[test]
fn a_clipped_window_keeps_the_same_number_of_lines_from_both_ends() {
    let settings = ProfileSettings {
        tool_output_line_length: 10,
        ..Default::default()
    };
    let output: String = (1..=30).map(|_| format!("{}\n", "y".repeat(11))).collect();
    let preview = settings
        .preview_text(&output, 388, None)
        .expect("a clipped window");
    assert_eq!(preview.len(), 305, "{preview}");
    assert_eq!(
        preview.matches("yyyyyy…yyy\n").count(),
        20,
        "sixteen head lines and four tail lines"
    );
    assert!(
        preview.contains("[… 100 bytes (10 of 30 lines) omitted …]"),
        "{preview}"
    );
    assert!(
        !preview.contains("yyyyyyyyyy\n"),
        "no retained line exceeds the character limit"
    );
}

#[test]
fn an_overlong_single_line_puts_the_marker_on_its_own_line() {
    let settings = ProfileSettings {
        tool_output_line_length: 10,
        ..Default::default()
    };
    assert_eq!(
        settings.preview_text(&"x".repeat(45), 333, None).as_deref(),
        Some("xxxxxx…xxx\n[… 33 bytes omitted …]\n"),
        "the marker never runs into the line it follows, and no tail window repeats the head"
    );
    assert_eq!(
        settings.preview_text(&"x".repeat(45), 293, None).as_deref(),
        Some("xxxxxx…xxx\n[… 33 bytes omitted …]\n"),
        "a tail window that would only repeat the head's bytes is not added"
    );
}

#[test]
fn a_line_at_the_character_limit_is_not_over_it() {
    let settings = ProfileSettings {
        tool_output_line_length: 10,
        ..Default::default()
    };
    let text = "{\"output\": \"0123456789\", \"exit_code\": 0}";
    assert_eq!(
        settings.bound_tool_result(text.into()),
        text,
        "a field exactly at the limit is within it, and the caller's bytes are kept"
    );
}

#[test]
fn a_field_over_a_limit_is_windowed_even_inside_an_array() {
    let settings = ProfileSettings {
        tool_output_line_length: 20,
        tool_output_bytes: 1000,
        ..Default::default()
    };
    let output: String = (1..=3).map(|_| format!("{}\n", "b".repeat(200))).collect();
    let shown: Value =
        serde_json::from_str(&settings.bound_tool_result(json!({"items":[output]}).to_string()))
            .unwrap();
    let text = shown["items"][0]
        .as_str()
        .expect("the array member stays a string");
    assert!(
        text.starts_with("bbbbbbbbbbbbbb…bbbbb\n"),
        "each over-long line keeps both of its ends: {text}"
    );
    assert!(
        text.contains(" bytes omitted …]"),
        "the elision is marked: {text}"
    );
    assert!(text.ends_with("b\n"), "the last line keeps its end");
}

#[test]
fn a_field_at_the_line_limit_with_no_excess_is_left_alone() {
    let settings = ProfileSettings {
        tool_output_lines: 7,
        ..Default::default()
    };
    assert_eq!(
        settings.preview_text(&uniform(7), 230, None),
        None,
        "a field within every limit is whole"
    );
    let windowed = settings
        .preview_text(&uniform(30), 500, None)
        .expect("a window over thirty lines");
    assert!(
        windowed.len() < 300 && windowed.contains("omitted"),
        "a field over the line limit is windowed even when its bytes fit the window"
    );
    let settings = ProfileSettings {
        tool_output_lines: 100,
        ..Default::default()
    };
    let wide: String = (1..=100).map(|_| format!("{}\n", "a".repeat(40))).collect();
    assert_eq!(
        settings.preview_text(&wide, 5000, None),
        None,
        "a hundred lines against a hundred-line limit is not an overflow"
    );
}

#[test]
fn an_array_of_text_is_windowed_like_a_string() {
    let settings = ProfileSettings::default();
    let mut output = String::new();
    for i in 1..=2600 {
        output.push_str(&format!("line {i}\n"));
    }
    let bounded = settings.bound_tool_result(json!({"items":[output]}).to_string());
    assert!(bounded.contains("omitted"), "the nested text is windowed");
    assert!(
        !bounded.contains("\"truncated\""),
        "the result kept its shape: {}",
        &bounded[..bounded.len().min(120)]
    );
    assert!(bounded.len() < 50_000 && serde_json::from_str::<Value>(&bounded).is_ok());
}

#[test]
fn only_a_handle_process_manage_accepts_is_kept_whole() {
    let settings = ProfileSettings {
        tool_output_line_length: 10,
        ..Default::default()
    };
    let bounded = settings.bound_tool_result(
        json!({"output":"ok","session_id":"proc_000000000000000000000000"}).to_string(),
    );
    assert!(
        bounded.contains("proc_000000000000000000000000"),
        "the continuation handle survives: {bounded}"
    );
    let long = format!("proc_{}", "z".repeat(200));
    let bounded = settings.bound_tool_result(json!({"output":"ok","session_id":long}).to_string());
    assert!(
        !bounded.contains(&"z".repeat(30)),
        "an id no tool accepts is windowed with the rest: {bounded}"
    );
    assert!(bounded.contains("193 bytes omitted"), "{bounded}");
}

#[test]
fn a_budget_too_small_for_a_marker_keeps_the_scalars_and_says_it_cut_the_rest() {
    let settings = ProfileSettings {
        tool_output_bytes: 256,
        ..Default::default()
    };
    let mut output = String::new();
    for i in 1..=2600 {
        output.push_str(&format!("compiling crate number {i}\n"));
    }
    let mut value = serde_json::Map::new();
    value.insert("output".into(), json!(output));
    value.insert("stdout".into(), json!(output));
    for k in 0..4 {
        value.insert(format!("field{k}"), json!("scalar-text-value"));
    }
    value.insert("exit_code".into(), json!(1));
    value.insert("pid".into(), json!(4242));
    value.insert("status".into(), json!("exited"));
    let bounded = settings.bound_tool_result(Value::Object(value).to_string());
    assert!(
        bounded.len() <= 256,
        "{} bytes exceeds the budget",
        bounded.len()
    );
    let shown: Value = serde_json::from_str(&bounded).expect("the floor is still one JSON result");
    assert_eq!(shown["truncated"], true, "the floor says what it cut");
    assert_eq!(shown["exit_code"], 1, "the exit status survives the floor");
    assert_eq!(shown["pid"], 4242, "the process id survives the floor");
    assert!(
        shown["output"]
            .as_str()
            .is_some_and(|text| text.contains("omitted")),
        "{bounded}"
    );
}

#[test]
fn the_preview_uses_the_serialized_budget_to_its_last_byte() {
    let settings = ProfileSettings::default();
    let mut output = String::new();
    for i in 1..=2600 {
        output.push_str(&format!("compiling crate number {i}\n"));
    }
    let bounded = settings.bound_tool_result(terminal(&output, 1));
    let shown: Value = serde_json::from_str(&bounded).unwrap();
    let text = shown["output"].as_str().unwrap();
    assert_eq!(
        bounded.len(),
        48_152,
        "the shrink loop lands on this exact serialized size"
    );
    assert!(
        text.contains("[… 48714 bytes (1751 of 2600 lines) omitted;"),
        "{}",
        &text[..text.len().min(120)]
    );
    assert!(bounded.len() <= settings.tool_output_bytes);
}

#[test]
fn the_helper_units_are_exact() {
    assert_eq!(
        share_of(100, 4000, 1000, None),
        400,
        "a field gets its share of the room left for text"
    );
    assert_eq!(
        share_of(1000, 4000, 1000, None),
        4000,
        "a field that holds all the text gets all the room"
    );
    assert_eq!(
        share_of(10, 4000, 1000, Some(&"h".repeat(10))),
        138,
        "a field never gets less than its own marker"
    );
    assert_eq!(
        string_bytes(&json!({"a":"xyz","b":["12","345"],"c":7})),
        8,
        "only strings hold text bytes"
    );
    assert_eq!(
        overhead(&json!({"a":"xyz"})),
        8,
        "the envelope with its strings emptied"
    );
    assert_eq!(
        overhead(&json!({"a":["xyz"]})),
        10,
        "nested strings are emptied too"
    );
    assert_eq!(
        clip_line("abcdefghij\n", 5),
        "abc…j\n",
        "one long line keeps both of its ends"
    );
    assert_eq!(
        clip_line("abc\n", 5),
        "abc\n",
        "a line within the limit is untouched"
    );
    assert_eq!(
        head_of("héllo", 2),
        "h",
        "a cut inside a character moves back to its start"
    );
    assert_eq!(head_of("héllo", 3), "hé");
    assert_eq!(head_of("abc", 2), "ab");
    assert_eq!(
        tail_of("héllo", 4),
        "llo",
        "a cut inside a character moves forward to its start"
    );
    assert_eq!(tail_of("héllo", 2), "lo");
    assert_eq!(tail_of("abc", 2), "bc");
    assert_eq!(
        tail_of("abc", 0),
        "",
        "a zero-byte tail is empty, not the whole text"
    );
    assert_eq!(
        tail_of("h\u{e9}llo", 5),
        "\u{e9}llo",
        "a tail starting on a character keeps it"
    );
    assert_eq!(
        largest_text(&json!({"a":"xx","b":["longest!"]})),
        "longest!",
        "an array is searched"
    );
    assert_eq!(
        largest_text(&json!({"a":"xx","b":{"c":"longest!"}})),
        "longest!",
        "an object is searched"
    );
    assert_eq!(
        largest_text(&json!({"a":"longest!"})),
        "longest!",
        "a plain string is its own text"
    );
    assert_eq!(
        largest_text(&json!(7)),
        "",
        "a result without text has none to keep"
    );
}

#[test]
fn the_log_hint_names_a_handle_process_manage_can_page() {
    assert_eq!(
        log_hint(&json!({"session_id":HANDLE,"status":"exited"})).as_deref(),
        Some(
            "read the retained output with process_manage {\"action\":\"log\",\"session_id\":\"proc_0123456789abcdef01234567\"}"
        ),
        "a proc handle names its retained log"
    );
    assert_eq!(
        log_hint(&json!({"session_id":"proc_abc","status":"exited"})),
        None,
        "a token shorter than a handle names nothing"
    );
    assert_eq!(
        log_hint(&json!({"session_id":"proc_zzzzzzzzzzzzzzzzzzzzzzzz","status":"exited"})),
        None,
        "a token that is not hex names nothing"
    );
    assert_eq!(
        log_hint(&json!({"session_id":HANDLE,"status":"unknown"})),
        None,
        "an unknown outcome has no log to page"
    );
    assert_eq!(
        log_hint(&json!({"status":"exited"})),
        None,
        "a result without a handle names nothing"
    );
}

#[test]
fn a_single_long_line_at_the_floor_keeps_its_last_diagnostic() {
    let settings = ProfileSettings {
        tool_output_bytes: 512,
        ..Default::default()
    };
    let result = json!({
        "exit_code": 17,
        "session_id": "proc_0123456789abcdef01234567",
        "output": format!("{}error: disk full", "x".repeat(1700)),
    });
    let bounded = settings.bound_tool_result(result.to_string());
    assert_eq!(
        bounded.len(),
        458,
        "the tail takes the window the head left: {bounded}"
    );
    let shown: Value = serde_json::from_str(&bounded).unwrap();
    assert_eq!(
        shown["exit_code"], 17,
        "the exit status survives the floor: {bounded}"
    );
    let text = shown["output"].as_str().expect("the output stays a string");
    assert!(
        text.ends_with("error: disk full"),
        "the last line is the diagnostic: {text}"
    );
    assert!(
        text.contains("omitted"),
        "the elision is still marked: {text}"
    );
}

#[test]
fn the_floor_pays_for_escaped_text_out_of_its_window() {
    let settings = ProfileSettings {
        tool_output_bytes: 512,
        ..Default::default()
    };
    let result = json!({
        "exit_code": 17,
        "session_id": "proc_0123456789abcdef01234567",
        "output": "\"".repeat(400),
    });
    let bounded = settings.bound_tool_result(result.to_string());
    assert_eq!(
        bounded.len(),
        274,
        "every kept quote costs two bytes: {bounded}"
    );
    let shown: Value = serde_json::from_str(&bounded).unwrap();
    let text = shown["output"].as_str().expect("the output stays a string");
    assert!(text.contains("omitted"), "the elision is marked: {text}");
    assert!(
        text.ends_with("\"\""),
        "the end of the field is the part that is kept: {text}"
    );
}

#[test]
fn the_floor_bounds_nested_text_and_keeps_the_continuation_fields() {
    let settings = ProfileSettings {
        tool_output_bytes: 512,
        ..Default::default()
    };
    let results: Vec<Value> = (0..16)
        .map(|i| json!(format!("{i:02}{}", "y".repeat(108))))
        .collect();
    let result = json!({
        "exit_code": 17,
        "session_id": "proc_0123456789abcdef01234567",
        "next_byte_offset": 4096,
        "more_output": true,
        "results": results,
    });
    let bounded = settings.bound_tool_result(result.to_string());
    assert_eq!(
        bounded.len(),
        243,
        "the floor fits a 512-byte budget: {bounded}"
    );
    let shown: Value = serde_json::from_str(&bounded).unwrap();
    assert_eq!(
        shown["exit_code"], 17,
        "the exit status survives: {bounded}"
    );
    assert_eq!(
        shown["session_id"], "proc_0123456789abcdef01234567",
        "the handle survives: {bounded}"
    );
    assert_eq!(
        shown["next_byte_offset"], 4096,
        "the cursor survives: {bounded}"
    );
    assert_eq!(
        shown["more_output"], true,
        "the continuation flag survives: {bounded}"
    );
    assert_eq!(
        shown["truncated"], true,
        "the elision is declared: {bounded}"
    );
}

#[test]
fn a_field_at_the_line_limit_is_windowed_by_its_columns_alone() {
    let settings = ProfileSettings {
        tool_output_lines: 7,
        tool_output_line_length: 10,
        ..Default::default()
    };
    let output: String = (1..=7)
        .map(|i| format!("{i}{}\n", "z".repeat(199)))
        .collect();
    let preview = settings
        .preview_text(&output, 1000, None)
        .expect("a field over the character limit");
    assert_eq!(
        preview.matches("\u{2026}zzz\n").count(),
        7,
        "seven lines against a seven-line limit are all kept, clipped: {preview}"
    );
    assert!(
        !preview.contains(" of 7 lines"),
        "no line is dropped, so the marker names none: {preview}"
    );
}

#[test]
fn a_line_at_the_character_limit_leaves_the_byte_window_alone() {
    let settings = ProfileSettings {
        tool_output_lines: 7,
        tool_output_line_length: 10,
        ..Default::default()
    };
    let output: String = (1..=7).map(|i| format!("{i:02}abcdefgh\n")).collect();
    assert_eq!(
        settings.preview_text(&output, 140, None),
        None,
        "every line is exactly at the character limit and seven lines are the limit, so nothing opens the field"
    );
    assert_eq!(
        settings
            .preview_text(&output, 60, None)
            .map(|text| text.contains("omitted")),
        Some(true),
        "a window below the field's bytes still opens one"
    );
}

#[test]
fn the_line_and_character_limits_keep_both_ends_of_each_field() {
    let settings = ProfileSettings {
        tool_output_lines: 8,
        tool_output_line_length: 40,
        ..Default::default()
    };
    let mut output = String::new();
    for i in 1..=40 {
        output.push_str(&format!("line {i}\n"));
    }
    output.push_str(&format!("{}TAILTOKEN", "x".repeat(150)));
    let bounded = settings.bound_tool_result(json!({"output":output}).to_string());
    let shown: Value = serde_json::from_str(&bounded).unwrap();
    let text = shown["output"].as_str().expect("visible output");
    assert!(text.starts_with("line 1\n"), "the beginning is kept");
    assert!(
        text.ends_with("TAILTOKEN"),
        "the end of the last line is kept"
    );
    assert!(
        text.lines().all(|line| line.chars().count() <= 40),
        "every retained line obeys the character limit"
    );
    assert!(
        text.lines().count() <= settings.tool_output_lines,
        "the line limit holds"
    );
    assert!(text.contains("omitted"), "the elision is marked");
}
