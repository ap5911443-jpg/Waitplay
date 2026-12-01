// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Kimi CLI: `[[hooks]]` tables in `config.toml` (`KimiHookInstaller.swift`).
//!
//! Kimi reads hooks from a TOML array of tables, not from a JSON settings file, so the file is edited as text, line by line: every
//! block Vibe Play writes is preceded by a marker comment, which is how a later install or remove finds it again without touching
//! entries the user wrote. A block without the marker (an older install, a copied config) is still recognised by its command.

use super::*;

pub(super) const KIMI_MARK: &str = "# vibe-play: managed hook, do not edit";

pub(super) fn toml_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The value of a TOML basic or literal string at the start of `raw` (what follows its closing quote, such as a comment, is ignored);
/// any other value comes back as written. Vibe Play only ever writes paths, so full TOML escape handling is not needed.
pub(super) fn toml_value(raw: &str) -> String {
    let raw = raw.trim();
    let mut chars = raw.chars();
    match chars.next() {
        Some('"') => {
            let mut out = String::new();
            let mut escaped = false;
            for c in chars {
                if escaped {
                    out.push(match c {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        other => other,
                    });
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    break;
                } else {
                    out.push(c);
                }
            }
            out
        }
        Some('\'') => chars.take_while(|c| *c != '\'').collect(),
        _ => raw.split('#').next().unwrap_or("").trim().to_string(),
    }
}

// ── TOML syntax without a TOML parser ──────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
enum Multiline {
    Basic,
    Literal,
}

impl Multiline {
    fn quote(self) -> u8 {
        match self {
            Multiline::Basic => b'"',
            Multiline::Literal => b'\'',
        }
    }

    /// Basic strings honour backslash escapes, literal strings do not.
    fn escapes(self) -> bool {
        matches!(self, Multiline::Basic)
    }
}

fn triple(quote: u8, bytes: &[u8], at: usize) -> bool {
    at + 2 < bytes.len() && bytes[at] == quote && bytes[at + 1] == quote && bytes[at + 2] == quote
}

fn escaped(bytes: &[u8], at: usize) -> bool {
    bytes[..at].iter().rev().take_while(|b| **b == b'\\').count() % 2 == 1
}

/// What of a line is TOML syntax: the text outside strings and comments (every string collapses to one placeholder byte). Following
/// the multi-line string delimiters across lines keeps a string's contents from looking like a key or a table header.
fn toml_syntax(line: &str, open: &mut Option<Multiline>) -> String {
    let bytes = line.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some(kind) = *open {
            let mut closed = false;
            while i < bytes.len() {
                if triple(kind.quote(), bytes, i) && (!kind.escapes() || !escaped(bytes, i)) {
                    *open = None;
                    i += 3;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                break;
            }
            continue;
        }
        match bytes[i] {
            b'#' => break,
            quote @ (b'"' | b'\'') => {
                let escapes = quote == b'"';
                out.push(0x01);
                if triple(quote, bytes, i) {
                    *open = Some(if escapes { Multiline::Basic } else { Multiline::Literal });
                    i += 3;
                } else {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == quote && (!escapes || !escaped(bytes, i)) {
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The syntax of every line, trimmed.
fn syntax_of(lines: &[String]) -> Vec<String> {
    let mut open = None;
    lines.iter().map(|l| toml_syntax(l, &mut open).trim().to_string()).collect()
}

fn is_table_header(syntax: &str) -> bool {
    syntax.starts_with('[') && syntax.ends_with(']')
}

/// The value of `key = value` when the syntax of the line is such an assignment.
fn assigned<'a>(syntax: &'a str, key: &str) -> Option<&'a str> {
    syntax.strip_prefix(key)?.trim_start().strip_prefix('=').map(str::trim)
}

/// The text after `key =` of a raw line whose syntax is that assignment.
fn raw_value<'a>(line: &'a str, syntax: &str, key: &str) -> Option<&'a str> {
    assigned(syntax, key)?;
    line.trim_start().strip_prefix(key)?.trim_start().strip_prefix('=')
}

// ── the `[[hooks]]` tables of a file ───────────────────────────────────────────────────────────────────────────────────────

pub(super) fn kimi_block(spec: &Ev, command: &str) -> Vec<String> {
    let mut lines = vec![KIMI_MARK.to_string(), "[[hooks]]".to_string(), format!("event = {}", toml_string(spec.name))];
    if let Some(m) = spec.matcher {
        lines.push(format!("matcher = {}", toml_string(m)));
    }
    lines.push(format!("command = {}", toml_string(command)));
    lines.push(format!("timeout = {}", spec.timeout.unwrap_or(MANAGED_TIMEOUT)));
    lines
}

/// Seconds Kimi lets a hook run (`KimiHookInstaller.managedTimeout`).
pub(super) const MANAGED_TIMEOUT: u32 = 45;

/// One `[[hooks]]` table: the lines `start..end` (its marker comment, when it has one, up to its last line with content).
struct Block {
    start: usize,
    end: usize,
    marked: bool,
    event: String,
    command: String,
}

impl Block {
    /// Vibe Play's own: written with the marker, or carrying our hook command (an install from before the marker existed).
    fn is_ours(&self) -> bool {
        self.marked || is_ours(&self.command, "kimi")
    }
}

fn blocks_of(lines: &[String], syntax: &[String]) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if syntax[i] != "[[hooks]]" {
            i += 1;
            continue;
        }
        // the table runs to the next table or the next marker comment
        let mut next = i + 1;
        while next < lines.len() && !is_table_header(&syntax[next]) && lines[next].trim() != KIMI_MARK {
            next += 1;
        }
        let mut end = next;
        while end > i + 1 && lines[end - 1].trim().is_empty() {
            end -= 1;
        }
        // blank lines may separate the marker from its table
        let mut above = i;
        while above > 0 && lines[above - 1].trim().is_empty() {
            above -= 1;
        }
        let marked = above > 0 && lines[above - 1].trim() == KIMI_MARK;
        let (mut event, mut command) = (String::new(), String::new());
        for n in i + 1..end {
            if let Some(v) = raw_value(&lines[n], &syntax[n], "event") {
                event = toml_value(v);
            } else if let Some(v) = raw_value(&lines[n], &syntax[n], "command") {
                command = toml_value(v);
            }
        }
        blocks.push(Block { start: if marked { above - 1 } else { i }, end, marked, event, command });
        i = next;
    }
    blocks
}

/// The file's lines without Vibe Play's blocks. The blank lines that separated a block from its neighbours go with it, leaving one
/// between what stays before and after.
pub(super) fn kimi_strip(lines: &[String]) -> Vec<String> {
    let syntax = syntax_of(lines);
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut from = 0;
    for block in blocks_of(lines, &syntax).iter().filter(|b| b.is_ours()) {
        out.extend_from_slice(&lines[from..block.start]);
        let mut after = block.end;
        while after < lines.len() && lines[after].trim().is_empty() {
            after += 1;
        }
        let mut separated = after > block.end;
        while out.last().map_or(false, |l| l.trim().is_empty()) {
            out.pop();
            separated = true;
        }
        if separated && !out.is_empty() && after < lines.len() {
            out.push(String::new());
        }
        from = after;
    }
    out.extend_from_slice(&lines[from..]);
    out
}

/// Removes a top-level `hooks = []` placeholder (Kimi may seed it; it clashes with `[[hooks]]`). A `hooks` key that carries something
/// is refused: appending `[[hooks]]` next to it would make the file invalid TOML, and Kimi would stop starting.
pub(super) fn kimi_clear_placeholder(lines: Vec<String>) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(lines.len());
    let mut in_table = false;
    let mut open = None;
    for line in lines {
        let syntax = toml_syntax(&line, &mut open);
        let syntax = syntax.trim();
        if !in_table {
            if let Some(value) = assigned(syntax, "hooks") {
                let empty_array = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')).map_or(false, |inner| inner.trim().is_empty());
                if empty_array {
                    continue;
                }
                return Err("config.toml already sets `hooks` as a value; Vibe Play cannot add [[hooks]] next to it".to_string());
            }
        }
        if is_table_header(syntax) {
            in_table = true;
        }
        out.push(line);
    }
    Ok(out)
}

pub(super) fn kimi_install_text(existing: &str, command: &str) -> Result<String, String> {
    let t = split_text(existing);
    let mut lines = kimi_clear_placeholder(kimi_strip(&t.lines))?;
    while lines.last().map_or(false, |l| l.trim().is_empty()) {
        lines.pop();
    }
    for spec in KIMI {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.extend(kimi_block(&spec, command));
    }
    Ok(join_text(&lines, t.crlf, true))
}

/// The config without our blocks; `None` when there were none.
pub(super) fn kimi_remove_text(existing: &str) -> Option<String> {
    let t = split_text(existing);
    let stripped = kimi_strip(&t.lines);
    if stripped == t.lines {
        return None;
    }
    Some(join_text(&stripped, t.crlf, t.trailing_nl))
}

pub(super) fn kimi_state_text(existing: &str, command: &str) -> State {
    let lines = split_text(existing).lines;
    let syntax = syntax_of(&lines);
    let (mut found, mut current) = (0, 0);
    let mut seen: Vec<String> = Vec::new();
    for block in blocks_of(&lines, &syntax) {
        if KIMI.iter().any(|s| s.name == block.event) && !seen.contains(&block.event) && is_ours(&block.command, "kimi") {
            found += 1;
            if block.command == command {
                current += 1;
            }
            seen.push(block.event);
        }
    }
    verdict(found, current, KIMI.len())
}

pub(super) fn kimi_install(path: &Path, command: &str) -> Result<(), String> {
    let existing = read_text(path)?;
    let text = kimi_install_text(existing.as_deref().unwrap_or(""), command)?;
    if existing.as_deref() == Some(text.as_str()) {
        return Ok(());
    }
    write_bytes(path, text.as_bytes())
}

pub(super) fn kimi_remove(path: &Path) -> Result<(), String> {
    let Some(existing) = read_text(path)? else { return Ok(()) };
    let Some(text) = kimi_remove_text(&existing) else { return Ok(()) };
    if text.trim().is_empty() {
        // nothing but our blocks was in it: like Open Island, remove the file instead of leaving an empty one behind
        backup_once(path)?;
        return std::fs::remove_file(path).map_err(|e| format!("cannot remove {}: {}", path.display(), e));
    }
    write_bytes(path, text.as_bytes())
}

pub(super) fn kimi_state(path: &Path, command: &str) -> State {
    match read_text(path) {
        Ok(Some(text)) => kimi_state_text(&text, command),
        Ok(None) => State::NotConfigured,
        Err(e) => State::Error(e),
    }
}

// ── tests (KimiHooksTests.swift) ───────────────────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const CMD: &str = "'/opt/waitplay/waitplay-hook' kimi";
    const EVENTS: [&str; 6] = ["SessionStart", "UserPromptSubmit", "Stop", "Notification", "PreToolUse", "PostToolUse"];

    fn installed(existing: &str) -> String {
        kimi_install_text(existing, CMD).unwrap()
    }

    fn scratch(tag: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // next to the test binary, not in TMPDIR: another test in this process rewrites TMPDIR and deletes that folder
        let base = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let p = base.join(format!("wp-kimi-{}-{}-{}", tag, std::process::id(), n));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    // installIntoEmptyConfigEmitsAllManagedBlocks
    #[test]
    fn install_into_an_empty_config_emits_all_managed_blocks() {
        let text = installed("");
        for event in EVENTS {
            assert!(text.contains(&format!("event = \"{}\"", event)), "{}", event);
        }
        assert_eq!(text.matches(KIMI_MARK).count(), 6);
        assert!(text.contains("kimi\"") && text.contains("waitplay-hook"));
        assert_eq!(text.matches(&format!("timeout = {}", MANAGED_TIMEOUT)).count(), 6);
        // only a session start has a matcher: startup and resume, not the compaction restart
        assert_eq!(text.matches("matcher = ").count(), 1);
        assert!(text.contains("event = \"SessionStart\"\nmatcher = \"startup|resume\"\n"));
        assert!(text.starts_with(KIMI_MARK) && text.ends_with("timeout = 45\n"));
    }

    // installPreservesUnrelatedUserHooks
    #[test]
    fn install_preserves_unrelated_user_hooks() {
        let user = "default_model = \"kimi-for-coding\"\n\n[[hooks]]\nevent = \"PostToolUse\"\nmatcher = \"WriteFile\"\ncommand = \"prettier --write\"\n";
        let text = installed(user);
        assert!(text.starts_with(user), "the user's text stays byte for byte in front of ours");
        assert!(text.contains(KIMI_MARK));
        assert_eq!(text.matches("[[hooks]]").count(), 7);
    }

    // installRemovesEmptyTopLevelHooksArrayPlaceholder
    #[test]
    fn install_removes_the_empty_top_level_hooks_placeholder() {
        let user = "default_model = \"kimi-code/kimi-for-coding\"\ndefault_thinking = true\nhooks = [] # Kimi may seed this placeholder\n\n[models.\"kimi-code/kimi-for-coding\"]\nprovider = \"managed:kimi-code\"\n\n[[hooks]]\nevent = \"PostToolUse\"\ncommand = \"user-hook\"\n";
        let text = installed(user);
        assert!(!text.contains("hooks = []"));
        assert!(text.contains("[models.\"kimi-code/kimi-for-coding\"]"));
        assert!(text.contains("command = \"user-hook\""));
        assert!(text.contains("event = \"SessionStart\""));
    }

    // installKeepsNonTopLevelHooksArrayAssignments
    #[test]
    fn install_keeps_a_hooks_array_inside_another_table() {
        let text = installed("[harness]\nhooks = []\nembedded = true\n");
        assert!(text.contains("[harness]\nhooks = []\nembedded = true"));
        assert!(text.contains("event = \"SessionStart\""));
    }

    // installRemovesSpacedEmptyTopLevelHooksArrayPlaceholder
    #[test]
    fn install_removes_a_spaced_empty_placeholder() {
        let text = installed("default_model = \"kimi-code/kimi-for-coding\"\nhooks = [ ] # Kimi may seed this placeholder\n");
        assert!(!text.contains("hooks = [ ] # Kimi may seed this placeholder"));
        assert!(text.contains("default_model"));
        assert!(text.contains("event = \"SessionStart\""));
        // `hooks=[]` without spaces is the same placeholder
        assert!(!installed("hooks=[]\nx = 1\n").contains("hooks="));
    }

    // installKeepsHooksArrayAfterCommentedTableHeader
    #[test]
    fn install_keeps_a_hooks_array_after_a_commented_table_header() {
        let text = installed("[harness] # user-owned table\nhooks = [ ]\nembedded = true\n");
        assert!(text.contains("[harness] # user-owned table\nhooks = [ ]\nembedded = true"));
        assert!(text.contains("event = \"SessionStart\""));
    }

    // installKeepsHooksTextInsideMultilineStrings
    #[test]
    fn install_keeps_hooks_text_inside_multiline_strings() {
        let user = "basic_message = \"\"\"\nhooks = []\n\"\"\"\nliteral_message = '''\nhooks = [ ]\n'''\nhooks = [ ] # actual placeholder\n";
        let text = installed(user);
        assert!(!text.contains("hooks = [ ] # actual placeholder"));
        assert!(text.contains("basic_message = \"\"\"\nhooks = []\n\"\"\"\n"));
        assert!(text.contains("literal_message = '''\nhooks = [ ]\n'''"));
        // a string that closes on the same line, and an escaped quote inside a basic string, do not open anything
        let tricky = "a = \"\"\"x\"\"\"\nb = \"say \\\"hi\\\"\"\nhooks = []\n";
        let text = installed(tricky);
        assert!(text.contains("a = \"\"\"x\"\"\"\nb = \"say \\\"hi\\\"\"\n"));
        assert!(!text.contains("hooks = []"));
    }

    // installKeepsNonEmptyTopLevelHooksArrayWithStrings
    // Open Island appends `[[hooks]]` next to `hooks = ["user-hook"]`, which is invalid TOML (the key is defined twice) and stops Kimi
    // from starting. Vibe Play refuses and leaves the file alone.
    #[test]
    fn install_refuses_a_top_level_hooks_value_and_leaves_the_file_alone() {
        let user = "default_model = \"kimi-code/kimi-for-coding\"\nhooks = [\"user-hook\"]\n";
        assert!(kimi_install_text(user, CMD).unwrap_err().contains("`hooks`"));
        let home = scratch("refuse");
        let file = home.join("config.toml");
        std::fs::write(&file, user).unwrap();
        assert!(kimi_install(&file, CMD).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), user);
        assert!(!home.join("config.toml.waitplay-backup").exists(), "a refused file is not even backed up");
        let _ = std::fs::remove_dir_all(&home);
    }

    // installRemovesEmptyTopLevelHooksArrayFromCRLFConfig
    #[test]
    fn install_removes_the_placeholder_from_a_crlf_config() {
        let text = installed("default_model = \"kimi-code/kimi-for-coding\"\r\nhooks = []\r\n");
        assert!(!text.contains("hooks = []"));
        assert!(text.contains("event = \"SessionStart\""));
        assert!(!text.replace("\r\n", "").contains('\n'), "every line ending stays CRLF");
        assert_eq!(kimi_remove_text(&text).unwrap(), "default_model = \"kimi-code/kimi-for-coding\"\r\n");
    }

    // reinstallIsIdempotent
    #[test]
    fn reinstall_is_idempotent_and_replaces_a_stale_command() {
        let first = installed("");
        assert_eq!(installed(&first), first);
        let user = "default_model = \"k\"\nhooks = []\n";
        let with_user = installed(user);
        assert_eq!(installed(&with_user), with_user);
        // the app moved: the blocks of the old location are replaced, not added to
        let moved = kimi_install_text(&with_user, "'/new/waitplay-hook' kimi").unwrap();
        assert_eq!(moved.matches("[[hooks]]").count(), 6);
        assert!(!moved.contains("/opt/waitplay"));
        assert_eq!(kimi_state_text(&with_user, "'/new/waitplay-hook' kimi"), State::Outdated);
        assert_eq!(kimi_state_text(&moved, "'/new/waitplay-hook' kimi"), State::Configured);
    }

    // uninstallRemovesManagedBlocksAndKeepsUserHooks
    #[test]
    fn uninstall_removes_the_managed_blocks_and_keeps_the_user_hooks() {
        let user = "default_model = \"kimi-for-coding\"\n\n[[hooks]]\nevent = \"PostToolUse\"\nmatcher = \"WriteFile\"\ncommand = \"prettier --write\"\n";
        let remaining = kimi_remove_text(&installed(user)).unwrap();
        assert!(remaining.contains("prettier --write") && remaining.contains("default_model"));
        assert!(!remaining.contains(KIMI_MARK) && !remaining.contains("waitplay-hook"));
        // and nothing else changed: the file is what it was before the install
        assert_eq!(remaining, user);
    }

    #[test]
    fn uninstall_keeps_what_follows_a_managed_block() {
        // the user's tables behind our blocks (hand-edited file): they stay, one blank line apart
        let ours = installed("");
        let text = format!("a = 1\n\n{}\n[other]\nb = 2\n", ours.trim_end());
        assert_eq!(kimi_remove_text(&text).unwrap(), "a = 1\n\n[other]\nb = 2\n");
        // a marker comment with nothing of ours behind it is just a comment
        let stray = format!("{}\nx = 1\n", KIMI_MARK);
        assert_eq!(kimi_remove_text(&stray), None);
    }

    // uninstallHandlesEmptyInputGracefully
    #[test]
    fn uninstall_handles_empty_input_gracefully() {
        assert_eq!(kimi_remove_text(""), None);
        assert_eq!(kimi_remove_text("\n  \n"), None);
        let home = scratch("empty");
        let file = home.join("config.toml");
        kimi_remove(&file).unwrap();
        assert!(!file.exists());
        std::fs::write(&file, "").unwrap();
        kimi_remove(&file).unwrap();
        assert!(file.exists(), "an empty file the user made is not ours to delete");
        assert_eq!(kimi_state(&file, CMD), State::NotConfigured);
        let _ = std::fs::remove_dir_all(&home);
    }

    // uninstallFallsBackToCommandMatchForMarkerlessEntries
    #[test]
    fn uninstall_falls_back_to_the_command_for_markerless_entries() {
        let legacy = format!("[[hooks]]\nevent = \"UserPromptSubmit\"\ncommand = {}\ntimeout = 45\n\n[[hooks]]\nevent = \"PostToolUse\"\ncommand = \"other-tool\"\n", toml_string(CMD));
        let remaining = kimi_remove_text(&legacy).unwrap();
        assert_eq!(remaining, "[[hooks]]\nevent = \"PostToolUse\"\ncommand = \"other-tool\"\n");
        // the same program under the Open Island spelling of the argument, in a literal string, behind a comment
        let spelled = "[[hooks]]\nevent = \"Stop\"\ncommand = 'C:/x/waitplay-hook.exe --source kimi' # ours\n";
        assert_eq!(kimi_remove_text(spelled).as_deref(), Some(""));
        // a command of someone else's that merely mentions kimi stays
        assert_eq!(kimi_remove_text("[[hooks]]\nevent = \"Stop\"\ncommand = \"notify-send kimi\"\n"), None);
        // an old install is seen by the status as installed, but not as complete
        assert_eq!(kimi_state_text(&legacy, CMD), State::Outdated);
    }

    // uninstallReducesToNilWhenFileOnlyHadManagedContent
    #[test]
    fn uninstall_reduces_to_nothing_when_the_file_only_had_managed_content() {
        assert_eq!(kimi_remove_text(&installed("")).as_deref(), Some(""));
        let home = scratch("nothing");
        let file = home.join("config.toml");
        kimi_install(&file, CMD).unwrap();
        assert_eq!(kimi_state(&file, CMD), State::Configured);
        kimi_remove(&file).unwrap();
        assert!(!file.exists());
        assert_eq!(kimi_state(&file, CMD), State::NotConfigured);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_state_reads_the_tables_not_the_formatting() {
        let text = installed("hooks = []\n");
        assert_eq!(kimi_state_text(&text, CMD), State::Configured);
        // one block missing: not complete
        let missing = text.replace("event = \"Stop\"", "event = \"Other\"");
        assert_eq!(kimi_state_text(&missing, CMD), State::Outdated);
        // the same entries in a file that has been reformatted (spacing, comments, CRLF)
        let reformatted = text.replace("event = ", "event=").replace("command = ", "command =\t").replace('\n', "\r\n");
        assert_eq!(kimi_state_text(&reformatted, CMD), State::Configured);
        assert_eq!(kimi_state_text("[[hooks]]\nevent = \"Stop\"\ncommand = \"x\"\n", CMD), State::NotConfigured);
        // a command inside a multi-line string is not a hook
        assert_eq!(kimi_state_text("note = \"\"\"\n[[hooks]]\nevent = \"Stop\"\ncommand = \"waitplay-hook kimi\"\n\"\"\"\n", CMD), State::NotConfigured);
    }

    #[test]
    fn toml_values_decode_strings_and_ignore_trailing_comments() {
        assert_eq!(toml_value(" \"a \\\"b\\\" \\\\c\" # note"), "a \"b\" \\c");
        assert_eq!(toml_value("'C:\\x\\y' # note"), "C:\\x\\y");
        assert_eq!(toml_value("45 # seconds"), "45");
        assert_eq!(toml_string("a\\b\"c"), "\"a\\\\b\\\"c\"");
        assert_eq!(toml_value(&toml_string("C:\\Program Files\\x \"q\"")), "C:\\Program Files\\x \"q\"");
    }

    // The folder-level flow Open Island's `KimiHookInstallationManager` has: install, status (with the manifest), uninstall.
    #[test]
    fn manager_round_trip_on_disk() {
        let home = scratch("manager");
        let exe = Path::new("C:/Program Files/WaitPlay/waitplay-hook.exe");
        let dir = home.join(".kimi");
        std::fs::create_dir_all(&dir).unwrap();
        let user = "default_model = \"kimi-for-coding\"\nhooks = []\n";
        std::fs::write(dir.join("config.toml"), user).unwrap();
        assert_eq!(report("kimi", &home, exe).unwrap().state, State::NotConfigured);
        install("kimi", &home, exe).unwrap();
        let status = report("kimi", &home, exe).unwrap();
        assert_eq!(status.state, State::Configured);
        assert_eq!(status.manifest.unwrap().hook_command, hook_command_text("kimi", exe).unwrap());
        assert!(dir.join("waitplay-kimi-hooks-install.json").is_file());
        assert_eq!(std::fs::read_to_string(dir.join("config.toml.waitplay-backup")).unwrap(), user, "the first rewrite leaves a copy of the original");
        // a second install changes nothing and does not touch the backup
        let before = std::fs::read(dir.join("config.toml")).unwrap();
        install("kimi", &home, exe).unwrap();
        assert_eq!(std::fs::read(dir.join("config.toml")).unwrap(), before);
        remove("kimi", &home).unwrap();
        let status = report("kimi", &home, exe).unwrap();
        assert_eq!(status.state, State::NotConfigured);
        assert!(status.manifest.is_none());
        assert_eq!(std::fs::read_to_string(dir.join("config.toml")).unwrap(), "default_model = \"kimi-for-coding\"\n");
        let _ = std::fs::remove_dir_all(&home);
    }
}
