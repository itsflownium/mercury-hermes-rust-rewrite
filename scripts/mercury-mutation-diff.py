"""One-time Rust identifier translation for PR #396's mutation diff."""
import re
import sys


OLD = b"Hermes"
RENAMES = {OLD: b"Mercury"}
RENAMES[b"SessionSource::" + OLD] = b"SessionSource::Upstream"
for name in (b"import_{}", b"import_{}_with_attachments", b"import_{}_profile",
             b"import_{}_profile_with_workspaces", b"preview_{}_profile"):
    RENAMES[name.replace(b"{}", OLD.lower())] = name.replace(b"{}", b"upstream")
for alias in (b"CopiedAuthor", b"CopiedEcho", b"CopiedEchoKind", b"CopiedMessage", b"CopiedRole",
              b"CopiedSnapshot", b"CopiedSourceTurn", b"CopiedToolOutcome", b"CopyScope"):
    RENAMES[OLD + alias] = alias
for model in (b"History", b"Session", b"Message", b"Archive"):
    RENAMES[OLD + model] = b"Upstream" + model
for crate in (b"engine", b"library", b"desktop", b"gateway", b"gateway_core", b"telegram",
              b"warlock_tools", b"cliproxyapi_plugin", b"reliquary_plugin", b"whatsapp_plugin",
              b"teams_plugin", b"telegram_plugin", b"discord_plugin", b"slack_plugin"):
    RENAMES[OLD.lower() + b"_" + crate] = b"mercury_" + crate


def mechanical(before, after):
    if before.lstrip().startswith(b"// "):
        return before != after and before.replace(OLD, RENAMES[OLD]) == after
    # Leave string literals and trailing comments byte-identical, even next to a renamed path.
    if before.lstrip().startswith(b"<") or before.count(b'"') % 2 or b"stringify!" in before or b'r#"' in before:
        return False
    tokens = rb'"(?:[^"\\]|\\.)*"|//.*|\bSessionSource::\w+\b|\b\w+\b'
    return before != after and re.sub(tokens, lambda m: RENAMES.get(m[0], m[0]), before) == after


def changed_lines(hunk):
    # cargo-mutants also mutates the preceding line for each deletion. For
    # replacements, give it just the new lines at their real checkout positions.
    # Keep unpaired deletions, context and incomplete lines unchanged.
    header, *lines = hunk.splitlines(keepends=True)
    old = [line[1:] for line in lines if line.startswith(b"-")]
    new = [line[1:] for line in lines if line.startswith(b"+")]
    if not old or len(old) > len(new) or len(lines) != len(old) + len(new):
        return hunk
    # A mixed block can delete a branch while adding unrelated code. Preserve
    # its deletion boundary unless the preceding line is itself a pure rename.
    if len(new) > 1 and not mechanical(old[0], new[0]):
        return hunk
    match = re.match(rb"@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@", header)
    if not match:
        return hunk
    start, target = map(int, match.groups())
    # Only pair aligned rows, or a common leading rename in a growing hunk.
    while old and mechanical(old[0], new[0]):
        old.pop(0)
        new.pop(0)
        start += 1
        target += 1
    if not new:
        return b""
    return b"@@ -%d,0 +%d,%d @@\n" % (start - 1, target, len(new)) + b"".join(b"+" + line for line in new)


def filtered(diff):
    for file in re.split(rb"(?m)(?=^diff --git )", diff):
        header, *hunks = re.split(rb"(?m)(?=^@@ )", file)
        keep = list(filter(None, map(changed_lines, hunks)))
        if keep or not hunks:
            yield header
            yield from keep


if __name__ == "__main__":
    sys.stdout.buffer.writelines(filtered(sys.stdin.buffer.read()))
