"""One-time Rust identifier translation for PR #396's mutation diff."""
import re
import sys


OLD = b"Hermes"
RENAMES = {OLD: b"Mercury"}
for model in (b"History", b"Session", b"Message", b"Archive"):
    RENAMES[OLD + model] = b"Upstream" + model
for crate in (b"engine", b"library", b"desktop", b"gateway", b"gateway_core", b"telegram",
              b"warlock_tools", b"cliproxyapi_plugin", b"reliquary_plugin", b"whatsapp_plugin",
              b"teams_plugin", b"telegram_plugin", b"discord_plugin", b"slack_plugin"):
    RENAMES[OLD.lower() + b"_" + crate] = b"mercury_" + crate


def mechanical(before, after):
    # Leave string literals and comments byte-identical, even next to a renamed path.
    if before.count(b'"') % 2 or b"stringify!" in before or b'r#"' in before:
        return False
    tokens = rb'"(?:[^"\\]|\\.)*"|//.*|\b\w+\b'
    return before != after and re.sub(tokens, lambda m: RENAMES.get(m[0], m[0]), before) == after


def filtered(diff):
    # Keep the original hunk coordinates. Ambiguous or mixed hunks stay intact.
    for file in re.split(rb"(?m)(?=^diff --git )", diff):
        header, *hunks = re.split(rb"(?m)(?=^@@ )", file)
        keep = []
        for hunk in hunks:
            lines = hunk.splitlines()[1:]
            old = [line[1:] for line in lines if line.startswith(b"-")]
            new = [line[1:] for line in lines if line.startswith(b"+")]
            if not old or len(old) != len(new) or not all(map(mechanical, old, new)):
                keep.append(hunk)
        if keep or not hunks:
            yield header
            yield from keep


if __name__ == "__main__":
    sys.stdout.buffer.writelines(filtered(sys.stdin.buffer.read()))
