//! Stock's pinned regex rules are a second refusal layer over the native grammar.
//! The grammar establishes admissibility because the stock classifier also has
//! structural scanner branches that the regex tables cannot represent.
use super::{
    Shell,
    options::{InterpreterSource, Options, ReadTool},
};
use fancy_regex::Regex;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    sync::{LazyLock, OnceLock},
};
use unicode_normalization::UnicodeNormalization;

#[derive(Deserialize)]
struct Generated {
    interpreter_options: Vec<InterpreterSource>,
    read_tool_options: BTreeMap<String, ReadTool>,
    hardline: Vec<GeneratedRule>,
    dangerous: Vec<GeneratedRule>,
}

#[derive(Deserialize)]
struct GeneratedRule(String, u32, bool, Vec<String>);

struct Rules {
    options: Options,
    hardline: Vec<Rule>,
    dangerous: Vec<Rule>,
}

struct Rule {
    source: GeneratedRule,
    regex: OnceLock<Option<Regex>>,
}

static RULES: LazyLock<Option<Rules>> = LazyLock::new(|| {
    let sources: Generated = serde_json::from_str(include_str!("stock_rules.json")).ok()?;
    Some(Rules {
        options: Options::new(sources.interpreter_options, sources.read_tool_options)?,
        hardline: load(sources.hardline),
        dangerous: load(sources.dangerous),
    })
});

static IFS: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\$\{IFS\b[^}]*\}|\$IFS\b").unwrap());

fn load(sources: Vec<GeneratedRule>) -> Vec<Rule> {
    sources
        .into_iter()
        .map(|source| Rule {
            source,
            regex: OnceLock::new(),
        })
        .collect()
}

fn compile(source: &str, flags: u32) -> Option<Regex> {
    let mut pattern = String::from("(?");
    for (bit, flag) in [(2, 'i'), (8, 'm'), (16, 's')] {
        if flags & bit != 0 {
            pattern.push(flag);
        }
    }
    if pattern.len() == 2 {
        pattern.clear();
    } else {
        pattern.push(')');
    }
    // Python's strict end-of-string anchor is spelled differently by Rust regex.
    pattern.push_str(&source.replace(r"\Z", r"\z"));
    Regex::new(&pattern).ok()
}

pub(super) fn program_options() -> Option<&'static Options> {
    RULES.as_ref().map(|rules| &rules.options)
}

pub(super) fn allows(command: &str, stages: &[&str], shell: Shell) -> bool {
    let Some(rules) = &*RULES else {
        return false;
    };
    std::iter::once(command)
        .chain(stages.iter().copied().filter(|stage| *stage != command))
        .all(|part| {
            let normalized = normalize(part);
            allows_variant(part, rules, shell)
                && (normalized == part || allows_variant(&normalized, rules, shell))
        })
}

fn allows_variant(command: &str, rules: &Rules, shell: Shell) -> bool {
    if powershell_encoded_command(command) {
        return false;
    }
    let masked = mask_quotes(command, shell);
    command_passes(
        &rules.hardline,
        &command.to_lowercase(),
        &masked.to_lowercase(),
    ) && command_passes(
        &rules.dangerous,
        &lower_preserving_flags(command),
        &lower_preserving_flags(&masked),
    )
}

fn command_passes(rules: &[Rule], raw: &str, masked: &str) -> bool {
    let raw_ascii = raw.is_ascii().then(|| raw.to_ascii_lowercase());
    let masked_ascii = masked.is_ascii().then(|| masked.to_ascii_lowercase());
    rules.iter().all(|rule| {
        let GeneratedRule(source, flags, mask_quotes, literals) = &rule.source;
        let (text, ascii) = if *mask_quotes {
            (masked, &masked_ascii)
        } else {
            (raw, &raw_ascii)
        };
        if !literals.is_empty()
            && ascii
                .as_ref()
                .is_some_and(|text| literals.iter().all(|literal| !text.contains(literal)))
        {
            return true;
        }
        let regex = rule.regex.get_or_init(|| compile(source, *flags));
        regex
            .as_ref()
            .is_some_and(|regex| matches!(regex.is_match(text), Ok(false)))
    })
}

fn mask_quotes(text: &str, shell: Shell) -> String {
    let mut quote = None;
    text.chars()
        .map(|ch| match quote {
            Some(delimiter) if delimiter == ch => {
                quote = None;
                ch
            }
            Some(_) => ' ',
            None if ch == '"' || (ch == '\'' && shell == Shell::Posix) => {
                quote = Some(ch);
                ch
            }
            None => ch,
        })
        .collect()
}

fn normalize(command: &str) -> String {
    // The positive grammar has already refused executable expansions, ANSI-C quotes,
    // control escapes and absolute file redirects.
    let unicode: String = command.nfkc().collect();
    let joined = unicode.replace("\\\r\n", "").replace("\\\n", "");
    let mut chars = joined.chars();
    let mut unescaped = String::with_capacity(joined.len());
    while let Some(ch) = chars.next() {
        let ch = if ch == '\\' {
            chars.next().unwrap_or(ch)
        } else {
            ch
        };
        unescaped.push(ch);
    }
    let unescaped = unescaped.replace("''", "").replace("\"\"", "");
    IFS.replace_all(&unescaped, " ").into_owned()
}

fn lower_preserving_flags(command: &str) -> String {
    let mut lower = String::with_capacity(command.len());
    for word in command.split_inclusive(char::is_whitespace) {
        if word.starts_with('-') {
            lower.push_str(word);
        } else {
            lower.push_str(&word.to_lowercase());
        }
    }
    lower
}

/// True when `token` is any PowerShell spelling of `-EncodedCommand`: `-ec` or any
/// prefix of `-encodedcommand` (`-e`, `-en`, `-enc`, `-enco`, …, `-encodedcommand`),
/// accepting `-`, `--`, or `/` prefixes, outer quotes, and attached `:`/`=` values.
/// `-EncodedArguments` (`-encodeda…`, `-ea`) is not an encoded-command switch.
pub(super) fn is_powershell_encoded_switch(token: &str) -> bool {
    // Every shell joins quoted parts, so `-"ec"` is `-ec`.
    let unquoted = token.replace(['"', '\''], "");
    let (option, _) = split_ps_option(&unquoted);
    let Some(name) = option
        .strip_prefix("--")
        .or_else(|| option.strip_prefix('-'))
        .or_else(|| option.strip_prefix('/'))
    else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower == "ec" || (!lower.is_empty() && "encodedcommand".starts_with(&lower))
}

fn strip_outer_quotes(token: &str) -> &str {
    token
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| token.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(token)
}

fn split_ps_option(token: &str) -> (&str, Option<&str>) {
    match token.find([':', '=']) {
        Some(pos) => (&token[..pos], Some(&token[pos + 1..])),
        None => (token, None),
    }
}

fn is_ps_prefix(lower: &str, full: &str, min_len: usize) -> bool {
    lower.len() >= min_len && full.starts_with(lower)
}

fn is_powershell_program(token: &str) -> bool {
    let unquoted = strip_outer_quotes(token);
    let base = unquoted
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(unquoted)
        .to_ascii_lowercase();
    let stem = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .or_else(|| base.strip_suffix(".bat"))
        .unwrap_or(&base);
    matches!(stem, "powershell" | "pwsh" | "pwsh-preview" | "pwsh-lts")
}

fn is_ps_script_follows(lower: &str) -> bool {
    lower == "cwa"
        || is_ps_prefix(lower, "file", 1)
        || is_ps_prefix(lower, "command", 1)
        || is_ps_prefix(lower, "commandwithargs", 1)
}

fn is_ps_value_option(lower: &str) -> bool {
    matches!(lower, "ep" | "wd" | "if" | "of" | "ea")
        || is_ps_prefix(lower, "executionpolicy", 2)
        || is_ps_prefix(lower, "workingdirectory", 2)
        || is_ps_prefix(lower, "windowstyle", 1)
        || is_ps_prefix(lower, "inputformat", 3)
        || is_ps_prefix(lower, "outputformat", 1)
        || is_ps_prefix(lower, "configurationname", 6)
        || is_ps_prefix(lower, "configurationfile", 17)
        || is_ps_prefix(lower, "custompipename", 3)
        || is_ps_prefix(lower, "settingsfile", 8)
        || is_ps_prefix(lower, "encodedarguments", 8)
        || is_ps_prefix(lower, "version", 1)
}

fn is_ps_redirection(token: &str) -> bool {
    let rest = token.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&');
    rest.starts_with('>') || rest.starts_with('<')
}

/// Split `command` into linear-time shell segments (on unquoted `;`, `|`, `&`, `\n`, `\r`)
/// and tokens (keeping quotes intact) so PowerShell's own options can be walked safely.
fn shell_segments(command: &str) -> Vec<Vec<String>> {
    let mut segments = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                token.push(ch);
                if ch == q {
                    quote = None;
                }
            }
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                token.push(ch);
            }
            None if matches!(ch, ';' | '|' | '&' | '\n' | '\r') => {
                if !token.is_empty() {
                    current.push(std::mem::take(&mut token));
                }
                if !current.is_empty() {
                    segments.push(std::mem::take(&mut current));
                }
            }
            None if ch.is_whitespace() => {
                if !token.is_empty() {
                    current.push(std::mem::take(&mut token));
                }
            }
            None => {
                // Separate an attached redirection (`-nop>out.txt`) into two tokens.
                if (ch == '>' || ch == '<') && !token.is_empty() && !token.chars().all(|c| c.is_ascii_digit() || c == '&') {
                    current.push(std::mem::take(&mut token));
                }
                token.push(ch);
                if ch == '>' && chars.peek() == Some(&'>') {
                    token.push(chars.next().unwrap());
                }
            }
        }
    }
    if !token.is_empty() {
        current.push(token);
    }
    if !current.is_empty() {
        segments.push(current);
    }
    segments
}

/// True when any segment invokes `powershell`/`pwsh` with any PowerShell spelling of
/// `-EncodedCommand` among PowerShell's own options (before a script, `-File`, `-Command`,
/// or a shell separator). Caps option walks at 64 steps.
fn powershell_encoded_command(command: &str) -> bool {
    const MAX_OPTIONS: usize = 64;
    if unclear_quotes(command) && encoded_switch_anywhere(command) {
        return true;
    }
    for segment in shell_segments(command) {
        let Some(pos) = segment.iter().position(|tok| is_powershell_program(tok)) else {
            continue;
        };
        let mut idx = pos + 1;
        let mut steps = 0usize;
        while idx < segment.len() {
            let tok = &segment[idx];
            if is_ps_redirection(tok) {
                idx += if tok.trim_end_matches(['>', '<', '&']).is_empty()
                    || tok.ends_with(['>', '<'])
                {
                    2
                } else {
                    1
                };
                continue;
            }
            if is_powershell_encoded_switch(tok) {
                return true;
            }
            let unquoted = strip_outer_quotes(tok);
            if unquoted == "--" {
                break;
            }
            let (option, payload) = split_ps_option(unquoted);
            let Some(name) = option
                .strip_prefix("--")
                .or_else(|| option.strip_prefix('-'))
                .or_else(|| option.strip_prefix('/'))
            else {
                // First positional argument is the script; options after it belong to the script.
                break;
            };
            let lower = name.to_ascii_lowercase();
            if is_ps_script_follows(&lower) {
                break;
            }
            steps += 1;
            if steps >= MAX_OPTIONS {
                return true;
            }
            idx += 1;
            if payload.is_none()
                && is_ps_value_option(&lower)
                && let Some(next) = segment.get(idx)
                && !is_powershell_encoded_switch(next)
            {
                idx += 1;
            }
        }
    }
    false
}

/// Escapes differ between shells, so the end of a quoted part cannot be known for all of them.
fn unclear_quotes(command: &str) -> bool {
    command.contains(['^', '`'])
        || ["\\\"", "\\'"].iter().any(|escape| command.contains(escape))
        || ['"', '\''].iter().any(|quote| command.matches(*quote).count() % 2 == 1)
}

/// Ignore quoting and escapes, and look for the switch anywhere after PowerShell. This can ask
/// about a harmless command, but it cannot be hidden behind a quote.
fn encoded_switch_anywhere(command: &str) -> bool {
    let plain = command.replace(['"', '\'', '^', '`'], "");
    plain
        .split_whitespace()
        .skip_while(|token| !is_powershell_program(token))
        .any(|token| is_powershell_encoded_switch(token.trim_end_matches('\\')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_encoded_command_cannot_hide_behind_quotes_or_escapes() {
        for blocked in [
            r#"pwsh -wd \" -ec JABhAD0AMQA="#,
            r#"pwsh -wd "a\"b" -ec JABhAD0AMQA="#,
            r"pwsh -wd \' -ec JABhAD0AMQA=",
            r#"pwsh -wd it's -ec JABhAD0AMQA="#,
            r#"pwsh -"ec" JABhAD0AMQA="#,
            r#"pwsh -e"nc" JABhAD0AMQA="#,
            "pwsh -e^c JABhAD0AMQA=",
            "pwsh -e`c JABhAD0AMQA=",
        ] {
            assert!(powershell_encoded_command(blocked), "must ask: {blocked}");
        }
        for allowed in [
            r#"echo \" -ec value"#,
            r#"pwsh -Command "Write-Output \"done\"""#,
            "git log --grep=it's -e pattern",
        ] {
            assert!(!powershell_encoded_command(allowed), "asked without need: {allowed}");
        }
    }

    #[test]
    fn powershell_encoded_command_catches_every_prefix_and_alias_without_false_positives() {
        for blocked in [
            "pwsh -e JABhAD0AMQA=",
            "pwsh -en JABhAD0AMQA=",
            "pwsh -enc JABhAD0AMQA=",
            "pwsh -enco JABhAD0AMQA=",
            "pwsh -encodedc JABhAD0AMQA=",
            "pwsh -EncodedCommand JABhAD0AMQA=",
            "pwsh -ec JABhAD0AMQA=",
            "powershell.exe -NoProfile -encodedc JABhAD0AMQA=",
            "pwsh -CustomPipeName -c -ec JABhAD0AMQA=",
            "pwsh -WorkingDirectory \"/tmp/build -c\" -ec JABhAD0AMQA=",
            "pwsh -nop>out.txt -ec JABhAD0AMQA=",
            "pwsh -nop > out.txt -ec JABhAD0AMQA=",
            "pwsh -NoLogo -ec:JABhAD0AMQA=",
            "pwsh /ec JABhAD0AMQA=",
            "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe -ec JABhAD0AMQA=",
            "pwsh -ConfigurationName \"\" -ec JABhAD0AMQA=",
            "pwsh -ConfigurationName -ec JABhAD0AMQA=",
        ] {
            assert!(powershell_encoded_command(blocked), "must block: {blocked}");
            assert!(!allows(blocked, &[blocked], Shell::Posix), "stock::allows must block: {blocked}");
        }

        // 64 PowerShell options in a row hit the walk cap and fail closed.
        let many = format!("pwsh {}", "-NoLogo ".repeat(64));
        assert!(powershell_encoded_command(&many));

        // Options after a script name, -File, -Command, or a shell separator, plus -EncodedArguments/-ea, stay allowed.
        for allowed in [
            "pwsh build.ps1 -en utf8",
            "pwsh -File report.ps1 -en value",
            "pwsh \"-File\" report.ps1 -en utf8",
            "pwsh -Command \"Get-Content notes.txt -En utf8\"",
            "which pwsh || echo -en missing",
            "pwsh -EncodedArguments JABhAD0AMQA=",
            "pwsh -ea JABhAD0AMQA=",
            "pwsh -ex bypass -File build.ps1",
            "pwsh -- -ec not-a-switch",
        ] {
            assert!(!powershell_encoded_command(allowed), "false positive: {allowed}");
        }

        // Interpreter exec_option also recognizes -ec and all -EncodedCommand prefixes.
        let options = program_options().expect("stock options");
        assert!(options.executes_program("pwsh", &["-ec", "JABhAD0AMQA="]));
        assert!(options.executes_program("powershell.exe", &["-NoProfile", "-encodedc", "JABhAD0AMQA="]));
        assert!(!options.executes_program("pwsh", &["-EncodedArguments", "JABhAD0AMQA="]));
    }
}
