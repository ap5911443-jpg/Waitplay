// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Hermes Agent: entries under the top-level `hooks:` mapping of `config.yaml`.

use super::*;

// The rest of the file is never parsed or rewritten: only lines inside the `hooks:` block change, and only our own entries.

pub(super) fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

pub(super) fn is_blank_or_comment(line: &str) -> bool {
    let t = line.trim();
    t.is_empty() || t.starts_with('#')
}

pub(super) fn yaml_single(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

pub(super) fn yaml_ours(line: &str) -> bool {
    let t = line.trim_end().trim_end_matches(['\'', '"']);
    line.contains("waitplay-hook") && t.ends_with(" hermes")
}

pub(super) struct Section {
    key: String,
    header: String,
    body: Vec<String>,
}

pub(super) enum Seg {
    Raw(String),
    Event(Section),
}

pub(super) struct HooksBlock {
    start: usize,
    end: usize,
    indent: usize,
    segs: Vec<Seg>,
}

pub(super) fn event_key(line: &str, indent: usize) -> Option<(String, bool)> {
    if indent_of(line) != indent {
        return None;
    }
    let t = line.trim();
    let colon = t.find(':')?;
    let key = &t[..colon];
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let value = t[colon + 1..].split('#').next().unwrap_or("").trim();
    Some((key.to_string(), value.is_empty()))
}

/// Finds the top-level `hooks:` mapping. `Ok(None)`: there is none. An empty inline value (`hooks: {}`) counts as an empty block.
pub(super) fn find_hooks(lines: &[String]) -> Result<Option<HooksBlock>, String> {
    let Some(start) = lines.iter().position(|l| l.starts_with("hooks:")) else { return Ok(None) };
    let rest = lines[start]["hooks:".len()..].split('#').next().unwrap_or("").trim();
    if !matches!(rest, "" | "{}" | "[]" | "null" | "~") {
        return Err("config.yaml writes `hooks` in a form Vibe Play cannot edit safely; add the hooks by hand".to_string());
    }
    let mut end = start + 1;
    let mut last = start + 1;
    while end < lines.len() {
        let l = &lines[end];
        if !l.trim().is_empty() && !l.trim_start().starts_with('#') && indent_of(l) == 0 {
            break;
        }
        end += 1;
        if !is_blank_or_comment(&lines[end - 1]) {
            last = end;
        }
    }
    let body = &lines[start + 1..last];
    let indent = body.iter().find(|l| !is_blank_or_comment(l)).map_or(2, |l| indent_of(l));
    let mut segs: Vec<Seg> = Vec::new();
    let mut i = 0;
    while i < body.len() {
        match event_key(&body[i], indent) {
            Some((key, bare)) => {
                let mut sec = Section { key: key.clone(), header: body[i].clone(), body: Vec::new() };
                i += 1;
                while i < body.len() {
                    let l = &body[i];
                    let ind = indent_of(l);
                    let belongs = l.trim().is_empty() || ind > indent || (ind == indent && l.trim_start().starts_with("- "));
                    if !belongs {
                        break;
                    }
                    sec.body.push(l.clone());
                    i += 1;
                }
                if !bare && HERMES.contains(&key.as_str()) {
                    return Err(format!("config.yaml gives `hooks.{}` a value other than a list; Vibe Play cannot add to it", key));
                }
                segs.push(Seg::Event(sec));
            }
            None => {
                segs.push(Seg::Raw(body[i].clone()));
                i += 1;
            }
        }
    }
    Ok(Some(HooksBlock { start, end: last, indent, segs }))
}

/// Indent of the list items in a section body; `Ok(None)` when the body has none. A body that is not a list is refused.
pub(super) fn item_indent(sec: &Section) -> Result<Option<usize>, String> {
    match sec.body.iter().find(|l| !is_blank_or_comment(l)) {
        None => Ok(None),
        Some(l) if l.trim_start().starts_with("- ") || l.trim() == "-" => Ok(Some(indent_of(l))),
        Some(_) => Err(format!("`hooks.{}` in config.yaml is not a list; Vibe Play cannot add to it", sec.key)),
    }
}

/// Removes our items from a section body. Returns whether any went.
pub(super) fn drop_ours(sec: &mut Section) -> Result<bool, String> {
    let Some(ind) = item_indent(sec)? else { return Ok(false) };
    let starts: Vec<usize> = (0..sec.body.len()).filter(|&i| indent_of(&sec.body[i]) == ind && (sec.body[i].trim_start().starts_with("- ") || sec.body[i].trim() == "-")).collect();
    let mut remove: Vec<usize> = Vec::new();
    for (n, &s) in starts.iter().enumerate() {
        let e = starts.get(n + 1).copied().unwrap_or(sec.body.len());
        if sec.body[s..e].iter().any(|l| yaml_ours(l)) {
            // up to the last line that has content: blank lines after the item stay
            let last = (s..e).rev().find(|&i| !sec.body[i].trim().is_empty()).unwrap_or(s);
            remove.extend(s..=last);
        }
    }
    let removed = !remove.is_empty();
    let mut n = 0;
    sec.body.retain(|_| {
        let keep = !remove.contains(&n);
        n += 1;
        keep
    });
    Ok(removed)
}

/// The file's lines with the hooks block put back together.
pub(super) fn render(lines: &[String], block: HooksBlock) -> Vec<String> {
    let mut out: Vec<String> = lines[..block.start].to_vec();
    out.push("hooks:".to_string());
    for seg in block.segs {
        match seg {
            Seg::Raw(l) => out.push(l),
            Seg::Event(s) => {
                out.push(s.header);
                out.extend(s.body);
            }
        }
    }
    out.extend_from_slice(&lines[block.end..]);
    out
}

pub(super) fn hermes_install_text(existing: &str, command: &str) -> Result<String, String> {
    let mut t = split_text(existing);
    let scalar = yaml_single(command);
    let Some(mut block) = find_hooks(&t.lines)? else {
        while t.lines.last().map_or(false, |l| l.trim().is_empty()) {
            t.lines.pop();
        }
        t.lines.push("hooks:".into());
        for ev in HERMES {
            t.lines.push(format!("  {}:", ev));
            t.lines.push(format!("    - command: {}", scalar));
        }
        return Ok(join_text(&t.lines, t.crlf, true));
    };
    let indent = block.indent;
    let mut done: Vec<&str> = Vec::new();
    for seg in block.segs.iter_mut() {
        let Seg::Event(sec) = seg else { continue };
        drop_ours(sec)?;
        let Some(name) = HERMES.iter().find(|e| **e == sec.key) else { continue };
        let ind = item_indent(sec)?.unwrap_or(indent + 2);
        let at = sec.body.iter().rposition(|l| !l.trim().is_empty()).map_or(0, |i| i + 1);
        sec.body.insert(at, format!("{}- command: {}", " ".repeat(ind), scalar));
        done.push(name);
    }
    for ev in HERMES {
        if !done.contains(&ev) {
            block.segs.push(Seg::Event(Section { key: ev.to_string(), header: format!("{}{}:", " ".repeat(indent), ev), body: vec![format!("{}- command: {}", " ".repeat(indent + 2), scalar)] }));
        }
    }
    Ok(join_text(&render(&t.lines, block), t.crlf, t.trailing_nl || existing.is_empty()))
}

/// The config without our entries; `None` when there were none.
pub(super) fn hermes_remove_text(existing: &str) -> Result<Option<String>, String> {
    let t = split_text(existing);
    let Some(mut block) = find_hooks(&t.lines)? else { return Ok(None) };
    let mut removed_any = false;
    for seg in block.segs.iter_mut() {
        let Seg::Event(sec) = seg else { continue };
        if drop_ours(sec)? {
            removed_any = true;
            // an event that only held our entry goes with it
            if sec.body.iter().all(|l| l.trim().is_empty()) {
                sec.header.clear();
                sec.body.clear();
            }
        }
    }
    if !removed_any {
        return Ok(None);
    }
    block.segs.retain(|s| !matches!(s, Seg::Event(e) if e.header.is_empty()));
    let nothing_left = block.segs.iter().all(|s| matches!(s, Seg::Raw(l) if l.trim().is_empty()));
    let out = if nothing_left {
        // the whole `hooks:` block was ours
        let mut out: Vec<String> = t.lines[..block.start].to_vec();
        out.extend_from_slice(&t.lines[block.end..]);
        out
    } else {
        render(&t.lines, block)
    };
    Ok(Some(join_text(&out, t.crlf, t.trailing_nl)))
}

pub(super) fn hermes_state_text(existing: &str, command_line: &str) -> Result<State, String> {
    let t = split_text(existing);
    let Some(block) = find_hooks(&t.lines)? else { return Ok(State::NotConfigured) };
    let wanted = format!("command: {}", yaml_single(command_line));
    let (mut found, mut current) = (0, 0);
    for seg in &block.segs {
        let Seg::Event(sec) = seg else { continue };
        if !HERMES.contains(&sec.key.as_str()) {
            continue;
        }
        if sec.body.iter().any(|l| yaml_ours(l)) {
            found += 1;
        }
        if sec.body.iter().any(|l| l.trim_start().trim_start_matches("- ").trim() == wanted) {
            current += 1;
        }
    }
    Ok(verdict(found, current, HERMES.len()))
}

pub(super) fn hermes_install(path: &Path, command: &str) -> Result<(), String> {
    let existing = read_text(path)?.unwrap_or_default();
    let text = hermes_install_text(&existing, command).map_err(|e| format!("{}: {}", path.display(), e))?;
    write_bytes(path, text.as_bytes())
}

pub(super) fn hermes_remove(path: &Path) -> Result<(), String> {
    let Some(existing) = read_text(path)? else { return Ok(()) };
    match hermes_remove_text(&existing).map_err(|e| format!("{}: {}", path.display(), e))? {
        Some(text) => write_bytes(path, text.as_bytes()),
        None => Ok(()),
    }
}

pub(super) fn hermes_state(path: &Path, command: &str) -> State {
    match read_text(path) {
        Ok(Some(text)) => hermes_state_text(&text, command).unwrap_or_else(|e| State::Error(format!("{}: {}", path.display(), e))),
        Ok(None) => State::NotConfigured,
        Err(e) => State::Error(e),
    }
}
