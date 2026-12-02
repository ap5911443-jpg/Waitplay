//! What an approval card shows of the tool call it asks about: a diff for an edit (the file, the removed lines, the added lines, their
//! line numbers), the command for a shell call, a short list of fields for anything else. Built by the agent's hook from the call's own
//! input (it can read the file the edit is about), carried through the bridge as plain JSON and drawn by the island page.
//!
//! The shapes (`kind` says which):
//!   `{"kind":"diff","files":[{"path","adds","dels","isNew","note"?,"more","lines":[{"t":"-"|"+"|" "|"@","n"?,"s"|"k"}]}],"moreFiles"}`
//!   `{"kind":"command","command","description"?}`   `{"kind":"plan","text"}`   `{"kind":"fields","items":[{"k","v"}]}`
//! A line is removed (`-`), added (`+`), unchanged context (` `) or a gap (`@`, `k` unchanged lines left out). `n` is the line's number
//! in the file when the hook could place the change in it.

use serde_json::{json, Map, Value};

/// Lines of diff kept over all files of one call; the rest is counted (`more`), never sent.
pub const MAX_LINES: usize = 160;
pub const MAX_FILES: usize = 6;
/// A line longer than this is cut (the page does not wrap code).
pub const MAX_LINE_CHARS: usize = 200;
/// Unchanged lines kept on each side of a change.
const CONTEXT: usize = 2;
/// The middle of a diff is compared line by line up to this many cells; a bigger one is shown as removed then added.
const MAX_CELLS: usize = 160_000;
const MAX_COMMAND: usize = 2_000;
const MAX_TEXT: usize = 1_500;
const MAX_FIELDS: usize = 8;
const MAX_FIELD: usize = 160;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Eq(usize, usize),
    Del(usize),
    Add(usize),
}

/// The lines of `s` (a final newline does not make an empty last line).
fn lines_of(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    s.strip_suffix('\n').unwrap_or(s).split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect()
}

fn clip(s: &str, max: usize) -> String {
    let mut it = s.chars();
    let head: String = it.by_ref().take(max).collect();
    if it.next().is_some() {
        head + "\u{2026}"
    } else {
        head
    }
}

/// A line-by-line difference: what the two have in common at both ends is trimmed, the middle is compared by longest common subsequence.
fn diff_ops(old: &[&str], new: &[&str]) -> Vec<Op> {
    let pre = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let room = old.len().min(new.len()) - pre;
    let suf = (0..room).take_while(|k| old[old.len() - 1 - k] == new[new.len() - 1 - k]).count();
    let (a, b) = (&old[pre..old.len() - suf], &new[pre..new.len() - suf]);
    let mut ops: Vec<Op> = (0..pre).map(|i| Op::Eq(i, i)).collect();
    let (n, m) = (a.len(), b.len());
    if n == 0 || m == 0 || n * m > MAX_CELLS {
        ops.extend((0..n).map(|i| Op::Del(pre + i)));
        ops.extend((0..m).map(|j| Op::Add(pre + j)));
    } else {
        // dp[i][j]: the length of the longest common subsequence of a[i..] and b[j..]
        let w = m + 1;
        let mut dp = vec![0u32; (n + 1) * w];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[i * w + j] = if a[i] == b[j] { dp[(i + 1) * w + j + 1] + 1 } else { dp[(i + 1) * w + j].max(dp[i * w + j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            if a[i] == b[j] {
                ops.push(Op::Eq(pre + i, pre + j));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * w + j] >= dp[i * w + j + 1] {
                ops.push(Op::Del(pre + i));
                i += 1;
            } else {
                ops.push(Op::Add(pre + j));
                j += 1;
            }
        }
        ops.extend((i..n).map(|i| Op::Del(pre + i)));
        ops.extend((j..m).map(|j| Op::Add(pre + j)));
    }
    ops.extend((0..suf).map(|k| Op::Eq(old.len() - suf + k, new.len() - suf + k)));
    ops
}

#[derive(Clone, PartialEq, Debug)]
struct Line {
    t: char,
    n: Option<usize>,
    text: String,
    /// For a gap: how many unchanged lines it stands for.
    skipped: usize,
}

impl Line {
    fn json(&self) -> Value {
        match self.t {
            '@' => json!({ "t": "@", "k": self.skipped }),
            t => {
                let mut o = Map::new();
                o.insert("t".into(), json!(t.to_string()));
                if let Some(n) = self.n {
                    o.insert("n".into(), json!(n));
                }
                o.insert("s".into(), json!(self.text));
                Value::Object(o)
            }
        }
    }
}

/// The lines of the change from `old` to `new` that starts at line `first` of the file (`None`: not known): the changes with
/// [`CONTEXT`] unchanged lines around them, a gap where more than that is left out. `(lines, adds, dels)`.
fn hunk(old: &str, new: &str, first: Option<usize>) -> (Vec<Line>, usize, usize) {
    let (a, b) = (lines_of(old), lines_of(new));
    let ops = diff_ops(&a, &b);
    let mut keep = vec![false; ops.len()];
    for k in ops.iter().enumerate().filter(|(_, o)| !matches!(o, Op::Eq(..))).map(|(k, _)| k) {
        keep[k.saturating_sub(CONTEXT)..(k + CONTEXT + 1).min(ops.len())].fill(true);
    }
    let num = |i: usize| first.map(|f| f + i);
    let (mut out, mut adds, mut dels) = (Vec::new(), 0, 0);
    let mut last_kept: Option<usize> = None;
    for (k, op) in ops.iter().enumerate() {
        if !keep[k] {
            continue;
        }
        if let Some(prev) = last_kept.filter(|&p| p + 1 < k) {
            out.push(Line { t: '@', n: None, text: String::new(), skipped: k - prev - 1 });
        }
        last_kept = Some(k);
        out.push(match *op {
            Op::Eq(_, j) => Line { t: ' ', n: num(j), text: clip(b[j], MAX_LINE_CHARS), skipped: 0 },
            Op::Del(i) => {
                dels += 1;
                Line { t: '-', n: num(i), text: clip(a[i], MAX_LINE_CHARS), skipped: 0 }
            }
            Op::Add(j) => {
                adds += 1;
                Line { t: '+', n: num(j), text: clip(b[j], MAX_LINE_CHARS), skipped: 0 }
            }
        });
    }
    (out, adds, dels)
}

/// The 1-based line of `content` where `needle` first appears.
fn line_of(content: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    content.find(needle).map(|p| content[..p].matches('\n').count() + 1)
}

struct FileDiff {
    path: String,
    lines: Vec<Line>,
    adds: usize,
    dels: usize,
    is_new: bool,
    note: Option<String>,
}

fn file_json(f: &FileDiff, budget: &mut usize) -> Value {
    let keep = f.lines.len().min(*budget);
    *budget -= keep;
    let name = f.path.rsplit(['/', '\\']).next().unwrap_or(&f.path);
    let mut o = json!({
        "path": f.path, "name": name, "adds": f.adds, "dels": f.dels, "isNew": f.is_new,
        "lines": f.lines[..keep].iter().map(Line::json).collect::<Vec<_>>(),
        "more": f.lines.len() - keep,
    });
    if let Some(n) = &f.note {
        o["note"] = json!(n);
    }
    o
}

fn str_of<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

/// The edits of an `Edit` / `MultiEdit` call as `(old, new, replace_all)`.
fn edits_of(input: &Value) -> Vec<(String, String, bool)> {
    let one = |e: &Value| Some((str_of(e, "old_string")?.to_string(), str_of(e, "new_string").unwrap_or("").to_string(), e.get("replace_all").and_then(Value::as_bool).unwrap_or(false)));
    match input.get("edits").and_then(Value::as_array) {
        Some(list) => list.iter().filter_map(one).collect(),
        None => one(input).into_iter().collect(),
    }
}

fn edit_diff(input: &Value, path: &str, read: &dyn Fn(&str) -> Option<String>) -> FileDiff {
    // sequentially, like the tool does: each edit is placed in the file as the ones before it left it
    let mut current = read(path).map(|c| c.replace("\r\n", "\n"));
    let (mut lines, mut adds, mut dels) = (Vec::new(), 0, 0);
    let mut all = false;
    for (old, new, replace_all) in edits_of(input) {
        all |= replace_all;
        let first = current.as_deref().and_then(|c| line_of(c, &old));
        let (l, a, d) = hunk(&old, &new, first);
        if !lines.is_empty() && !l.is_empty() {
            lines.push(Line { t: '@', n: None, text: String::new(), skipped: 0 });
        }
        lines.extend(l);
        (adds, dels) = (adds + a, dels + d);
        if let Some(c) = current.as_mut() {
            if !old.is_empty() {
                *c = if replace_all { c.replace(&old, &new) } else { c.replacen(&old, &new, 1) };
            }
        }
    }
    FileDiff { path: path.to_string(), lines, adds, dels, is_new: false, note: all.then(|| "replace all".to_string()) }
}

fn write_diff(input: &Value, path: &str, read: &dyn Fn(&str) -> Option<String>) -> FileDiff {
    let new = str_of(input, "content").unwrap_or("");
    let old = read(path).map(|c| c.replace("\r\n", "\n"));
    let (lines, adds, dels) = hunk(old.as_deref().unwrap_or(""), new, Some(1));
    FileDiff { path: path.to_string(), lines, adds, dels, is_new: old.is_none(), note: None }
}

fn notebook_diff(input: &Value, path: &str) -> FileDiff {
    let mode = str_of(input, "edit_mode").unwrap_or("replace");
    let cell = str_of(input, "cell_id").map(|c| format!("cell {}", c)).or_else(|| input.get("cell_number").and_then(Value::as_u64).map(|n| format!("cell {}", n))).unwrap_or_default();
    let source = if mode == "delete" { "" } else { str_of(input, "new_source").unwrap_or("") };
    let (lines, adds, dels) = hunk("", source, None);
    FileDiff { path: path.to_string(), lines, adds, dels, is_new: false, note: Some(format!("{} {}", mode, cell).trim().to_string()) }
}

/// The card's picture of a tool call; `None` for a call there is nothing to show of. `read` returns a file's text (the hook reads local
/// files; a test supplies its own).
pub fn tool_preview(tool: &str, input: &Value, read: &dyn Fn(&str) -> Option<String>) -> Option<Value> {
    if !input.is_object() {
        return None;
    }
    let path = str_of(input, "file_path").or_else(|| str_of(input, "notebook_path")).unwrap_or("");
    match tool {
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" if !path.is_empty() => {
            let file = match tool {
                "Write" => write_diff(input, path, read),
                "NotebookEdit" => notebook_diff(input, path),
                _ => edit_diff(input, path, read),
            };
            let mut budget = MAX_LINES;
            Some(json!({ "kind": "diff", "files": [file_json(&file, &mut budget)], "moreFiles": 0 }))
        }
        "Bash" => {
            let command = str_of(input, "command")?;
            let mut o = json!({ "kind": "command", "command": clip(command, MAX_COMMAND) });
            if let Some(d) = str_of(input, "description").filter(|d| !d.trim().is_empty()) {
                o["description"] = json!(clip(d, 240));
            }
            Some(o)
        }
        "ExitPlanMode" => str_of(input, "plan").filter(|p| !p.trim().is_empty()).map(|p| json!({ "kind": "plan", "text": clip(p, MAX_TEXT) })),
        "AskUserQuestion" => None,
        _ => fields(input),
    }
}

/// A call with no picture of its own: its arguments, the ones that say most first.
fn fields(input: &Value) -> Option<Value> {
    const FIRST: [&str; 8] = ["file_path", "path", "url", "pattern", "query", "command", "prompt", "description"];
    let obj = input.as_object()?;
    let mut keys: Vec<&String> = obj.keys().collect();
    keys.sort_by_key(|k| FIRST.iter().position(|f| f == k).unwrap_or(FIRST.len()));
    let items: Vec<Value> = keys
        .into_iter()
        .filter_map(|k| {
            let v = match &obj[k] {
                Value::Null => return None,
                Value::String(s) if s.trim().is_empty() => return None,
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            Some(json!({ "k": k, "v": clip(&v, MAX_FIELD) }))
        })
        .take(MAX_FIELDS)
        .collect();
    (!items.is_empty()).then(|| json!({ "kind": "fields", "items": items }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none(_: &str) -> Option<String> {
        None
    }
    fn lines(v: &Value) -> Vec<(String, Option<u64>, String)> {
        v["files"][0]["lines"].as_array().unwrap().iter().map(|l| (l["t"].as_str().unwrap().to_string(), l["n"].as_u64(), l["s"].as_str().unwrap_or("").to_string())).collect()
    }

    #[test]
    fn an_edit_shows_removed_and_added_lines_numbered_from_the_file() {
        let file = "a\nb\nconst theme = 'light';\nconst fontSize = 14;\nz\n".to_string();
        let read = |_: &str| Some(file.clone());
        let input = json!({ "file_path": "/w/App.tsx", "old_string": "const theme = 'light';\nconst fontSize = 14;", "new_string": "const theme = isDark ? 'dark' : 'light';\nconst fontSize = 14;" });
        let v = tool_preview("Edit", &input, &read).unwrap();
        assert_eq!(v["kind"], "diff");
        let f = &v["files"][0];
        assert_eq!((f["path"].as_str(), f["name"].as_str(), f["adds"].as_u64(), f["dels"].as_u64(), f["isNew"].as_bool()), (Some("/w/App.tsx"), Some("App.tsx"), Some(1), Some(1), Some(false)));
        let got = lines(&v);
        assert_eq!(got[0], ("-".into(), Some(3), "const theme = 'light';".into()));
        assert_eq!(got[1], ("+".into(), Some(3), "const theme = isDark ? 'dark' : 'light';".into()));
        assert_eq!(got[2], (" ".into(), Some(4), "const fontSize = 14;".into()));
    }

    #[test]
    fn an_edit_of_a_file_that_cannot_be_read_has_no_line_numbers() {
        let v = tool_preview("Edit", &json!({ "file_path": "/x.rs", "old_string": "a", "new_string": "b" }), &none).unwrap();
        assert_eq!(lines(&v), vec![("-".into(), None, "a".into()), ("+".into(), None, "b".into())]);
    }

    #[test]
    fn unchanged_lines_inside_an_edit_are_context_and_a_long_run_of_them_is_a_gap() {
        let old = (1..=12).map(|i| format!("line {}", i)).collect::<Vec<_>>().join("\n");
        let new = old.replace("line 1\n", "LINE 1\n").replace("line 12", "LINE 12");
        let v = tool_preview("Edit", &json!({ "file_path": "/x", "old_string": old, "new_string": new }), &none).unwrap();
        let kinds: String = lines(&v).iter().map(|l| l.0.clone()).collect();
        assert_eq!(kinds, "-+  @  -+");
        assert_eq!(v["files"][0]["lines"][4], json!({ "t": "@", "k": 6 }));
    }

    #[test]
    fn a_multi_edit_places_each_edit_where_the_ones_before_left_the_file() {
        let file = "one\ntwo\nthree\nfour\nfive\nsix\nseven\nEIGHT\nnine\nten\n".to_string();
        let read = |_: &str| Some(file.clone());
        let input = json!({ "file_path": "/f", "edits": [
            { "old_string": "one\n", "new_string": "" },
            { "old_string": "EIGHT", "new_string": "eight" },
        ]});
        let v = tool_preview("MultiEdit", &input, &read).unwrap();
        let got = lines(&v);
        // the second edit is on line 7 of the file as the first one left it (the first removed a line)
        let eight = got.iter().find(|l| l.0 == "-" && l.2 == "EIGHT").unwrap();
        assert_eq!(eight.1, Some(7));
        assert!(got.iter().any(|l| l.0 == "@"), "the two edits are told apart: {:?}", got);
        assert_eq!((v["files"][0]["adds"].as_u64(), v["files"][0]["dels"].as_u64()), (Some(1), Some(2)));
    }

    #[test]
    fn a_new_file_is_all_added_and_an_existing_one_is_compared() {
        let v = tool_preview("Write", &json!({ "file_path": "/n.txt", "content": "x\ny\n" }), &none).unwrap();
        assert_eq!((v["files"][0]["isNew"].as_bool(), v["files"][0]["adds"].as_u64(), v["files"][0]["dels"].as_u64()), (Some(true), Some(2), Some(0)));
        assert_eq!(lines(&v)[1], ("+".into(), Some(2), "y".into()));
        let read = |_: &str| Some("x\r\nold\r\nz\r\n".to_string());
        let v = tool_preview("Write", &json!({ "file_path": "/n.txt", "content": "x\nnew\nz\n" }), &read).unwrap();
        assert_eq!(v["files"][0]["isNew"], false);
        assert_eq!(lines(&v), vec![(" ".into(), Some(1), "x".into()), ("-".into(), Some(2), "old".into()), ("+".into(), Some(2), "new".into()), (" ".into(), Some(3), "z".into())]);
    }

    #[test]
    fn a_big_diff_is_capped_and_counts_what_it_left_out() {
        let new = (0..500).map(|i| format!("l{}", i)).collect::<Vec<_>>().join("\n");
        let v = tool_preview("Write", &json!({ "file_path": "/big", "content": new }), &none).unwrap();
        assert_eq!(v["files"][0]["lines"].as_array().unwrap().len(), MAX_LINES);
        assert_eq!(v["files"][0]["more"], 500 - MAX_LINES);
        assert_eq!(v["files"][0]["adds"], 500);
        let long = "y".repeat(900);
        let v = tool_preview("Write", &json!({ "file_path": "/l", "content": long }), &none).unwrap();
        assert_eq!(lines(&v)[0].2.chars().count(), MAX_LINE_CHARS + 1, "a line is cut with an ellipsis");
    }

    #[test]
    fn two_big_files_are_compared_without_blowing_up() {
        let a = (0..2_000).map(|i| format!("a{}", i)).collect::<Vec<_>>().join("\n");
        let b = (0..2_000).map(|i| format!("b{}", i)).collect::<Vec<_>>().join("\n");
        let read = |_: &str| Some(a.clone());
        let v = tool_preview("Write", &json!({ "file_path": "/f", "content": b }), &read).unwrap();
        assert_eq!((v["files"][0]["adds"].as_u64(), v["files"][0]["dels"].as_u64()), (Some(2_000), Some(2_000)));
    }

    #[test]
    fn a_notebook_cell_is_shown_as_added_source() {
        let v = tool_preview("NotebookEdit", &json!({ "notebook_path": "/n.ipynb", "cell_id": "c1", "new_source": "print(1)", "edit_mode": "insert" }), &none).unwrap();
        assert_eq!((v["files"][0]["note"].as_str(), v["files"][0]["adds"].as_u64()), (Some("insert cell c1"), Some(1)));
        let v = tool_preview("NotebookEdit", &json!({ "notebook_path": "/n.ipynb", "cell_id": "c1", "edit_mode": "delete" }), &none).unwrap();
        assert_eq!(v["files"][0]["adds"], 0);
    }

    #[test]
    fn a_shell_call_shows_its_command_and_what_it_is_for() {
        let v = tool_preview("Bash", &json!({ "command": "rm -rf node_modules", "description": "Remove node_modules directory" }), &none).unwrap();
        assert_eq!(v, json!({ "kind": "command", "command": "rm -rf node_modules", "description": "Remove node_modules directory" }));
        assert_eq!(tool_preview("Bash", &json!({ "command": "ls", "description": " " }), &none).unwrap().get("description"), None);
        assert_eq!(tool_preview("Bash", &json!({}), &none), None);
    }

    #[test]
    fn other_calls_list_their_arguments_the_telling_ones_first() {
        let v = tool_preview("WebFetch", &json!({ "prompt": "summarize", "url": "https://example.com", "empty": "", "n": 3 }), &none).unwrap();
        let keys: Vec<&str> = v["items"].as_array().unwrap().iter().map(|i| i["k"].as_str().unwrap()).collect();
        assert_eq!(keys, ["url", "prompt", "n"]);
        assert_eq!(tool_preview("Read", &json!("not an object"), &none), None);
        assert_eq!(tool_preview("Read", &json!({}), &none), None);
        assert_eq!(tool_preview("AskUserQuestion", &json!({ "questions": [] }), &none), None);
        assert_eq!(tool_preview("ExitPlanMode", &json!({ "plan": "1. do it" }), &none).unwrap(), json!({ "kind": "plan", "text": "1. do it" }));
    }
}
