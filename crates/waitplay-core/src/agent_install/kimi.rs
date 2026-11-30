// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Kimi CLI: `[[hooks]]` tables in `config.toml`.

use super::*;

pub(super) const KIMI_MARK: &str = "# vibe-play: managed hook, do not edit";

pub(super) fn toml_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

pub(super) fn toml_unstring(raw: &str) -> String {
    let raw = raw.trim();
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        raw[1..raw.len() - 1].replace("\\\"", "\"").replace("\\\\", "\\")
    } else if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        raw[1..raw.len() - 1].to_string()
    } else {
        raw.to_string()
    }
}

pub(super) fn kimi_block(spec: &Ev, command: &str) -> Vec<String> {
    let mut lines = vec![KIMI_MARK.to_string(), "[[hooks]]".to_string(), format!("event = {}", toml_string(spec.name))];
    if let Some(m) = spec.matcher {
        lines.push(format!("matcher = {}", toml_string(m)));
    }
    lines.push(format!("command = {}", toml_string(command)));
    lines.push(format!("timeout = {}", spec.timeout.unwrap_or(45)));
    lines.push(String::new());
    lines
}

pub(super) fn is_table_header(line: &str) -> bool {
    line.trim().starts_with('[')
}

/// The file's lines without the blocks Vibe Play wrote (a marker comment, then a `[[hooks]]` table up to the next table). The blank
/// lines that separated a block from its neighbours go with it.
pub(super) fn kimi_strip(lines: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim() == KIMI_MARK {
            let mut j = i + 1;
            while j < lines.len() && lines[j].trim().is_empty() {
                j += 1;
            }
            if j < lines.len() && lines[j].trim() == "[[hooks]]" {
                j += 1;
                while j < lines.len() && !is_table_header(&lines[j]) && lines[j].trim() != KIMI_MARK {
                    j += 1;
                }
                let mut separated = false;
                while out.last().map_or(false, |l| l.trim().is_empty()) {
                    out.pop();
                    separated = true;
                }
                // keep one blank line between what stays before and after the removed block
                if separated && !out.is_empty() && j < lines.len() && lines[j].trim() != KIMI_MARK {
                    out.push(String::new());
                }
                i = j;
                continue;
            }
        }
        out.push(lines[i].clone());
        i += 1;
    }
    out
}

/// Removes a top-level `hooks = []` placeholder (it would clash with `[[hooks]]`) and refuses a `hooks` key that carries entries.
pub(super) fn kimi_clear_placeholder(lines: Vec<String>) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(lines.len());
    let mut in_table = false;
    let mut multiline: Option<&str> = None;
    for line in lines {
        if let Some(q) = multiline {
            if line.matches(q).count() % 2 == 1 {
                multiline = None;
            }
            out.push(line);
            continue;
        }
        let t = line.trim();
        if !in_table {
            if is_table_header(t) {
                in_table = true;
            } else if let Some(rest) = t.strip_prefix("hooks") {
                if let Some(value) = rest.trim_start().strip_prefix('=') {
                    let value = value.split('#').next().unwrap_or("").trim();
                    if value.replace(char::is_whitespace, "") == "[]" {
                        continue;
                    }
                    return Err("config.toml already sets `hooks` as a value; Vibe Play cannot add [[hooks]] next to it".to_string());
                }
            }
        }
        for q in ["\"\"\"", "'''"] {
            if line.matches(q).count() % 2 == 1 {
                multiline = Some(q);
            }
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
    let (mut found, mut current) = (0, 0);
    let mut seen_events: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim() == KIMI_MARK {
            let (mut event, mut cmd) = (String::new(), String::new());
            let mut j = i + 1;
            while j < lines.len() && lines[j].trim() != KIMI_MARK && (j == i + 1 || !is_table_header(&lines[j])) {
                let t = lines[j].trim();
                if let Some(v) = t.strip_prefix("event").and_then(|r| r.trim_start().strip_prefix('=')) {
                    event = toml_unstring(v);
                } else if let Some(v) = t.strip_prefix("command").and_then(|r| r.trim_start().strip_prefix('=')) {
                    cmd = toml_unstring(v);
                }
                j += 1;
            }
            if KIMI.iter().any(|s| s.name == event) && !seen_events.contains(&event) && is_ours(&cmd, "kimi") {
                seen_events.push(event);
                found += 1;
                if cmd == command {
                    current += 1;
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    verdict(found, current, KIMI.len())
}

pub(super) fn kimi_install(path: &Path, command: &str) -> Result<(), String> {
    let existing = read_text(path)?.unwrap_or_default();
    let text = kimi_install_text(&existing, command)?;
    write_bytes(path, text.as_bytes())
}

pub(super) fn kimi_remove(path: &Path) -> Result<(), String> {
    let Some(existing) = read_text(path)? else { return Ok(()) };
    match kimi_remove_text(&existing) {
        Some(text) => write_bytes(path, text.as_bytes()),
        None => Ok(()),
    }
}

pub(super) fn kimi_state(path: &Path, command: &str) -> State {
    match read_text(path) {
        Ok(Some(text)) => kimi_state_text(&text, command),
        Ok(None) => State::NotConfigured,
        Err(e) => State::Error(e),
    }
}
