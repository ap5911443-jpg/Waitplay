// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Read-only access to Warp's live SQLite state for precision jump targeting, and the process-chain walk that names the Warp pane a
//! process runs in. Port of `WarpSQLiteReader.swift` and `WarpProcessResolver.swift`.
//!
//! This depends on Warp's internal schema and is not a supported Warp API. All query failures degrade silently: callers receive
//! `None` / 0 and fall back to whatever non-Warp behavior they had.
//!
//! macOS reads the Group Container database and enumerates `terminal-server`'s children with `pgrep -P`; Windows reads
//! `%LOCALAPPDATA%\warp\Warp\data\warp.sqlite` and takes the children from the toolhelp process table.

#![allow(dead_code)] // each platform uses its own half of this module; the tests use all of it

use rusqlite::{params, params_from_iter, Connection, OpenFlags, OptionalExtension};
use std::time::Duration;

/// Warp's pane for a shell process: `terminal-server`'s direct child is the shell, and its position among the children is the
/// pane's position (see `lookup_pane_uuid_by_shell_pid`).
pub struct WarpSqliteReader {
    pub database_path: String,
}

impl WarpSqliteReader {
    /// `init(databasePath:)`.
    pub fn new(database_path: &str) -> WarpSqliteReader {
        WarpSqliteReader { database_path: database_path.to_string() }
    }

    /// `WarpSQLiteReader()`: the reader of the standard database.
    pub fn standard() -> WarpSqliteReader {
        WarpSqliteReader { database_path: Self::default_database_path() }
    }

    /// The standard on-disk location of Warp's SQLite database for the stable release channel. On macOS Warp stores state inside
    /// its Group Container, not the per-app Application Support, because Warp is sandboxed.
    pub fn default_database_path() -> String {
        let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
        Self::default_database_path_in(&home, std::env::var("LOCALAPPDATA").ok().as_deref(), cfg!(windows))
    }

    /// `default_database_path` for a given home folder / `%LOCALAPPDATA%` and system.
    pub fn default_database_path_in(home: &str, local_app_data: Option<&str>, windows: bool) -> String {
        if windows {
            let base = match local_app_data.filter(|p| !p.is_empty()) {
                Some(local) => local.trim_end_matches(['\\', '/']).to_string(),
                None => format!("{}\\AppData\\Local", home.trim_end_matches(['\\', '/'])),
            };
            return format!("{base}\\warp\\Warp\\data\\warp.sqlite");
        }
        format!("{home}/Library/Group Containers/2BBY89MBSN.dev.warp/Library/Application Support/dev.warp.Warp-Stable/warp.sqlite")
    }

    /// Resolves the Warp pane UUID hosting a Claude/Codex agent running in `cwd`. Returns an uppercase hex string (32 chars, no
    /// separators), or `None` on any error / when no pane can be located.
    ///
    /// Tries two lookup strategies in order:
    ///
    /// **Primary: `terminal_panes.cwd` direct match.** Queries Warp's per-pane cwd column. Fast and precise when Warp's shell
    /// integration had a chance to update the column, which happens whenever the shell renders a prompt with a cwd different from
    /// the pane's initial launch cwd. Both firmlink forms of the input cwd are tried because Claude Code captures cwd via
    /// `getcwd()` (resolved: `/private/tmp/foo`) while Warp usually stores the unresolved form the shell sent over OSC (`/tmp/foo`).
    ///
    /// **Fallback: `commands -> blocks` cross-reference.** If the primary misses, inspect the command history for a row whose text
    /// contains `cd <target>` (both firmlink forms, bounded so `/tmp/foo` doesn't false-positive-match `/tmp/foo-extended`), take
    /// that row's `session_id`, and join to a `precmd-<session_id>-*` block to get the pane uuid. Covers the common "compound
    /// command" flow where a user pastes `mkdir -p /tmp/foo && cd /tmp/foo && claude` as a single line: Warp renders the first
    /// prompt (writing `precmd-<session>-1` and linking the shell session to the pane uuid), then claude's TUI takes over before a
    /// second prompt can fire, so terminal_panes.cwd never updates past the initial `/Users/u`. The commands table still has the
    /// full pasted text, so matching on `cd /tmp/foo` recovers the mapping.
    ///
    /// Known limitations:
    /// - Substring collision within the fallback is mitigated by bounding the match on a shell separator (space / `;` / `&` / `|`)
    ///   or end-of-command. Exotic separators (newline-only, trailing-slash path normalization) are not handled.
    /// - If two Warp tabs share the same cwd in either table, the most recently created row (`id DESC`) wins. Disambiguating
    ///   same-cwd panes from SQLite alone is not possible because Warp does not expose a per-pane PID or TTY.
    /// - Paths containing SQLite GLOB meta-characters (`*`, `?`, `[`, `]`) will fall through the fallback silently. These are
    ///   vanishingly rare in practice; the primary lookup still handles them correctly.
    pub fn lookup_pane_uuid_for_cwd(&self, cwd: &str) -> Option<String> {
        let db = self.open_read_only()?;
        if let Some(uuid) = lookup_via_terminal_panes_cwd(&db, cwd) {
            return Some(uuid);
        }
        lookup_via_commands_history(&db, cwd)
    }

    /// Resolves the Warp pane UUID for a shell process by its position in Warp's `terminal-server` child list.
    ///
    /// Warp spawns one shell process per pane as a direct child of its `terminal-server` helper. Because both the shell children and
    /// the `terminal_panes` rows are created in the same order (one pair per "open new tab" action), the shell's index among
    /// terminal-server's children equals the pane's index in `terminal_panes` joined to tabs ordered by `tab_id ASC`. That
    /// correlation is enough to pick the right pane even when two panes share the same `cwd`, which is exactly where the cwd-based
    /// lookups fail.
    ///
    /// This method is deliberately *pure*: it accepts the siblings list rather than enumerating it itself so tests can pin the index
    /// logic without spawning subprocesses. The production wrapper `lookup_pane_uuid_by_shell_pid_of_server` enumerates them.
    ///
    /// Returns `None` when `shell_pid` is not in `siblings`, when the index is out of range relative to the tab list, when the
    /// resolved pane lives in a background Warp window (unreachable by the cycle loop in the jump), or on any SQLite error.
    pub fn lookup_pane_uuid_by_shell_pid(&self, shell_pid: u32, siblings: &[u32]) -> Option<String> {
        let mut sorted = siblings.to_vec();
        sorted.sort_unstable();
        let index = sorted.iter().position(|p| *p == shell_pid)?;

        let db = self.open_read_only()?;

        // Enumerate every live leaf pane ACROSS ALL WINDOWS in tab_id order. Filtering by window in SQL would break the index
        // arithmetic: pid correlation is built on the global creation sequence of shell children, and the shell ordering matches
        // the global tab_id ordering, not a per-window ordering. Instead the row's `window_id` is pulled alongside the uuid and
        // rejected here when the pane lives in a background window, because the jump only cycles tabs in the frontmost window: a
        // pane uuid from any other window can never match `current_focused_pane_uuid()` and the cycle loop would spin its entire
        // cap before timing out.
        let sql = "SELECT hex(tp.uuid), t.window_id \
                   FROM tabs t \
                   JOIN pane_nodes pn ON pn.tab_id = t.id AND pn.is_leaf = 1 \
                   JOIN terminal_panes tp ON tp.id = pn.id \
                   ORDER BY t.id ASC \
                   LIMIT 1 OFFSET ?;";
        let (uuid, pane_window_id): (String, i64) = db
            .query_row(sql, params![index as i64], |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<i64>>(1)?)))
            .optional()
            .ok()
            .flatten()
            .and_then(|(uuid, window)| Some((uuid?, window.unwrap_or(0))))?;

        // Reject panes in non-active windows. When the active window cannot be determined at all (Warp leaves
        // `app.active_window_id` NULL transiently and the tabs table is empty for some reason), any window is accepted as a
        // best-effort: declining would break the single-window case where the row is obviously reachable.
        if let Some(active_window_id) = fetch_active_window_id(&db) {
            if active_window_id != pane_window_id {
                return None;
            }
        }
        Some(uuid)
    }

    /// Production-facing overload that enumerates terminal-server's children and then delegates to the pure
    /// `lookup_pane_uuid_by_shell_pid`.
    pub fn lookup_pane_uuid_by_shell_pid_of_server(&self, shell_pid: u32, terminal_server_pid: u32) -> Option<String> {
        let siblings = Self::enumerate_child_pids(terminal_server_pid)?;
        self.lookup_pane_uuid_by_shell_pid(shell_pid, &siblings)
    }

    /// The direct children of the given pid. `None` on any error. An empty list when there are none (`pgrep` exits with 1): a
    /// valid result, not an error.
    #[cfg(not(windows))]
    pub fn enumerate_child_pids(pid: u32) -> Option<Vec<u32>> {
        let outcome = waitplay_core::subprocess::run("/usr/bin/pgrep", &["-P", &pid.to_string()], waitplay_core::subprocess::DEFAULT_TIMEOUT)?;
        // pgrep: 0 = matches found, 1 = no matches (not an error), 2+ = genuine error.
        if outcome.timed_out || !matches!(outcome.status, Some(0) | Some(1)) {
            return None;
        }
        Some(outcome.stdout.split('\n').filter_map(|l| l.trim().parse().ok()).collect())
    }

    /// The direct children of the given pid, from the toolhelp process table.
    #[cfg(windows)]
    pub fn enumerate_child_pids(pid: u32) -> Option<Vec<u32>> {
        Some(crate::tmux_pane::children_of(&crate::tmux_pane::winproc::table(), pid))
    }

    /// Resolves the pane UUID of the currently focused pane in the currently active Warp window. This is what drives the polling
    /// loop during a precision jump.
    ///
    /// Returns an uppercase hex string suitable for direct comparison to the output of `lookup_pane_uuid_for_cwd`. Returns `None`
    /// on any error or if there is no active window.
    pub fn current_focused_pane_uuid(&self) -> Option<String> {
        let db = self.open_read_only()?;

        // Resolution happens in three explicit SQL steps rather than a single nested query. On real hardware
        // `app.active_window_id` is frequently NULL during transient Warp states, and the old nested form `LIMIT 1 OFFSET (SELECT
        // ... WHERE id = (SELECT active_window_id ...))` propagates that NULL into the OFFSET expression, which raises "datatype
        // mismatch" and aborts the whole query. Doing the lookups in separate statements lets us fall back (via
        // `fetch_active_window_id`) to `MIN(window_id)` when the primary pointer is missing, which keeps the common single-window
        // case working.
        let active_window_id = fetch_active_window_id(&db)?;
        let active_tab_index = fetch_active_tab_index(&db, active_window_id).unwrap_or(0);
        let active_tab_id = fetch_tab_id_at_offset(&db, active_window_id, active_tab_index)?;

        // Fetch the active tab's focused leaf. `pane_leaves.is_focused` is a best-effort preference: empirical observation on real
        // Warp databases shows it is often `1` for every leaf (unconditionally set on creation, never cleared), so the ordering
        // effectively decays into the `pn.id ASC` tiebreaker for split tabs. That is an acceptable graceful degradation:
        // single-leaf tabs still return the correct uuid, and split tabs return a deterministic-but-possibly-not-focused leaf that
        // users can adjust manually. The important correctness property is that we no longer offset into the `tabs JOIN
        // pane_nodes` row set by `active_tab_index`, so prior-split tabs can no longer shift subsequent tabs' results.
        let sql = "SELECT hex(tp.uuid) \
                   FROM pane_nodes pn \
                   LEFT JOIN pane_leaves pl ON pl.pane_node_id = pn.id \
                   JOIN terminal_panes tp ON tp.id = pn.id \
                   WHERE pn.tab_id = ? \
                     AND pn.is_leaf = 1 \
                   ORDER BY COALESCE(pl.is_focused, 0) DESC, pn.id ASC \
                   LIMIT 1;";
        db.query_row(sql, params![active_tab_id], |row| row.get::<_, Option<String>>(0)).optional().ok().flatten().flatten()
    }

    /// The number of tabs in the currently active Warp window. Used as the upper bound for the keystroke cycle retry loop during
    /// precision jump. 0 on any error.
    pub fn tab_count_in_active_window(&self) -> usize {
        let Some(db) = self.open_read_only() else { return 0 };
        let sql = "SELECT COUNT(*) FROM tabs \
                   WHERE window_id = (SELECT active_window_id FROM app LIMIT 1);";
        db.query_row(sql, [], |row| row.get::<_, i64>(0)).map(|n| n.max(0) as usize).unwrap_or(0)
    }

    // MARK: - Internal

    fn open_read_only(&self) -> Option<Connection> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(&self.database_path, flags).ok()?;
        // Set a short busy timeout so we don't hang if Warp is mid-transaction.
        db.busy_timeout(Duration::from_millis(60)).ok()?;
        Some(db)
    }

    /// Generates the set of equivalent cwd strings to query Warp's SQLite against. macOS firmlinks `/tmp` -> `/private/tmp` (and
    /// `/var` -> `/private/var`), so a single conceptual directory has two valid string forms. Always returns the input as-is plus,
    /// when applicable, the firmlink-flipped sibling.
    pub(crate) fn cwd_lookup_candidates(cwd: &str) -> Vec<String> {
        let mut result = vec![cwd.to_string()];
        if cwd.starts_with("/private/tmp/") || cwd == "/private/tmp" {
            result.push(cwd["/private".len()..].to_string());
        } else if cwd.starts_with("/tmp/") || cwd == "/tmp" {
            result.push(format!("/private{cwd}"));
        } else if cwd.starts_with("/private/var/") || cwd == "/private/var" {
            result.push(cwd["/private".len()..].to_string());
        } else if cwd.starts_with("/var/") || cwd == "/var" {
            result.push(format!("/private{cwd}"));
        }
        result
    }
}

fn first_text(db: &Connection, sql: &str, binds: Vec<String>) -> Option<String> {
    db.query_row(sql, params_from_iter(binds), |row| row.get::<_, Option<String>>(0)).optional().ok().flatten().flatten()
}

fn lookup_via_terminal_panes_cwd(db: &Connection, cwd: &str) -> Option<String> {
    let candidates = WarpSqliteReader::cwd_lookup_candidates(cwd);
    let sql = format!(
        "SELECT hex(uuid) \
         FROM terminal_panes \
         WHERE cwd IN ({}) \
         ORDER BY id DESC \
         LIMIT 1;",
        vec!["?"; candidates.len()].join(", ")
    );
    first_text(db, &sql, candidates)
}

fn lookup_via_commands_history(db: &Connection, cwd: &str) -> Option<String> {
    let candidates = WarpSqliteReader::cwd_lookup_candidates(cwd);

    // Skip the fallback if any candidate contains SQLite GLOB meta characters: escaping them safely is more effort than this
    // fallback is worth for paths that are effectively never used.
    if candidates.iter().any(|path| path.contains(['*', '?', '['])) {
        return None;
    }

    // Two GLOB patterns per candidate:
    //   1. `*cd <path>[ ;&|]*`: `cd <path>` followed by a shell separator (standard case, e.g. `cd /tmp/foo && claude`).
    //   2. `*cd <path>`: `cd <path>` at the very end of the command string.
    // The `[ ;&|]` character class is what prevents substring collision: a lookup for `/tmp/foo` will not match a command
    // containing `cd /tmp/foo-extended` because the character after `foo` is `-`, not one of the separators.
    let mut glob_patterns: Vec<String> = Vec::new();
    for candidate in &candidates {
        glob_patterns.push(format!("*cd {candidate}[ ;&|]*"));
        glob_patterns.push(format!("*cd {candidate}"));
    }

    let where_clause = vec!["c.command GLOB ?"; glob_patterns.len()].join(" OR ");

    // The join chain matches a Warp pane via command-history correlation, structured to handle the case where the shell never
    // rendered a prompt before claude took over the TTY and so Warp never wrote ANY `precmd-<session>-*` block for the shell.
    // Block-based linking alone fails in that case. The trick is to correlate via `commands.pwd` (the shell's cwd at command
    // execution time, which for a compound command in a freshly opened tab equals the pane's inherited initial cwd) to
    // `terminal_panes.cwd` (which stays at the inherited value when the shell never OSC'd a new cwd).
    //
    // Three ordering signals disambiguate when multiple panes share the same initial cwd (common: Warp opens new tabs inheriting
    // cwd from the previously-focused tab, so two sibling tabs both started at /tmp/foo will both show cwd='/tmp/foo' in
    // terminal_panes):
    //
    // 1. `has_matching_block DESC`: prefer a pane that is already linked via a precmd block to the command's own shell session.
    //    When a block exists, the pane assignment is definitive and we should always take it.
    //
    // 2. `NOT EXISTS (... foreign block ...)` in WHERE: exclude panes that are already "owned" by a different shell session via a
    //    precmd block. Without this filter, a query for test-c would return the test-b pane (because they share the same stale
    //    cwd in terminal_panes, and test-b's pane is higher-id). test-b is visibly wrong: it has a block linked to test-b's
    //    session_id, not test-c's.
    //
    // 3. `c.id DESC, tp.id DESC`: most recent command, most recent pane wins. This is the tiebreaker when neither the positive
    //    block-link nor the negative foreign-block exclusion disambiguates.
    //
    // The outer JOIN on `terminal_panes` is also load-bearing: Warp prunes terminal_panes rows when the user closes a tab but
    // leaves `commands` and `blocks` history in place. On a real database the ratio is routinely ~1000 orphan blocks per live
    // pane. Joining against terminal_panes keeps the result constrained to currently-live panes so a miss degrades cleanly to "no
    // precise pane mapping available" rather than chasing ghost uuids.
    let sql = format!(
        "SELECT hex(tp.uuid) \
         FROM commands c \
         JOIN terminal_panes tp ON tp.cwd = c.pwd \
         LEFT JOIN blocks b_match \
             ON b_match.pane_leaf_uuid = tp.uuid \
             AND b_match.block_id GLOB 'precmd-' || c.session_id || '-*' \
         WHERE ({where_clause}) \
           AND NOT EXISTS ( \
               SELECT 1 FROM blocks b_foreign \
               WHERE b_foreign.pane_leaf_uuid = tp.uuid \
                 AND b_foreign.block_id GLOB 'precmd-*-*' \
                 AND b_foreign.block_id NOT GLOB 'precmd-' || c.session_id || '-*' \
           ) \
         ORDER BY (b_match.id IS NOT NULL) DESC, \
                  c.id DESC, \
                  tp.id DESC \
         LIMIT 1;"
    );
    first_text(db, &sql, glob_patterns)
}

/// Warp's current "active window" pointer.
///
/// Primary source: `app.active_window_id`. Warp sometimes leaves this NULL during transient states; in that case the fallback is
/// `MIN(window_id)` from tabs, which equals the only window for the overwhelmingly common single-window case. `None` only when both
/// the primary and fallback queries give nothing actionable, at which point callers should skip the active-window filter rather
/// than reject all panes.
fn fetch_active_window_id(db: &Connection) -> Option<i64> {
    if let Some(value) = fetch_single_i64(db, "SELECT active_window_id FROM app LIMIT 1") {
        return Some(value);
    }
    fetch_single_i64(db, "SELECT MIN(window_id) FROM tabs")
}

/// Executes a SQL query that is expected to return a single integer column and row. `None` when the query yields no rows or the
/// column is NULL: the caller decides how to interpret the absence.
fn fetch_single_i64(db: &Connection, sql: &str) -> Option<i64> {
    db.query_row(sql, [], |row| row.get::<_, Option<i64>>(0)).optional().ok().flatten().flatten()
}

/// `windows.active_tab_index` for the given window, or `None` when the row is missing or the column is NULL.
fn fetch_active_tab_index(db: &Connection, window_id: i64) -> Option<i64> {
    db.query_row("SELECT active_tab_index FROM windows WHERE id = ?", params![window_id], |row| row.get::<_, Option<i64>>(0)).optional().ok().flatten().flatten()
}

/// The tab_id at `offset` within the given window's tab list, ordered by `tabs.id ASC` (matches Warp's left-to-right tab strip
/// layout).
fn fetch_tab_id_at_offset(db: &Connection, window_id: i64, offset: i64) -> Option<i64> {
    db.query_row("SELECT id FROM tabs WHERE window_id = ? ORDER BY id ASC LIMIT 1 OFFSET ?", params![window_id, offset], |row| row.get::<_, Option<i64>>(0))
        .optional()
        .ok()
        .flatten()
        .flatten()
}

// ── WarpProcessResolver

/// Identifies a specific Warp pane via its hosting shell process chain (`WarpProcessResolver.PaneContext`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneContext {
    /// PID of the shell that is the direct child of `terminal_server_pid`. Unique per Warp pane within a running Warp instance.
    pub shell_pid: u32,
    /// PID of the `stable terminal-server` helper process. Stable for as long as Warp is running.
    pub terminal_server_pid: u32,
}

/// Walks the calling process's ancestor chain to locate the Warp pane that hosts it, without depending on Warp's SQLite cwd column
/// (`WarpProcessResolver`).
///
/// The core observation is that Warp spawns one shell subprocess per pane as a direct child of its `terminal-server` process. From
/// any descendant of such a shell (like the hook CLI running inside a `claude` process), walking `getppid` upward will eventually
/// hit a process whose parent is the terminal-server. That process's pid uniquely identifies the pane, even when two sibling panes
/// share the same working directory.
pub struct WarpProcessResolver;

impl WarpProcessResolver {
    /// Resolves the pane context of the calling process (typically the hook CLI running inside a Claude/Codex child of a Warp
    /// shell). `None` when the process is not a descendant of a Warp terminal-server (e.g. running under Ghostty or Terminal.app).
    pub fn resolve_current_pane_context() -> Option<PaneContext> {
        Self::resolve_pane_context_of(parent_of_current_process(), &default_parent_pid_provider, &default_command_provider)
    }

    /// Resolves the pane context of the agent process `pid` (the monitor knows the agent's pid, not the hook's).
    pub fn resolve_pane_context_of(starting_from: u32, parent_pid_provider: &dyn Fn(u32) -> Option<u32>, command_provider: &dyn Fn(u32) -> Option<String>) -> Option<PaneContext> {
        Self::resolve_pane_context(starting_from, parent_pid_provider, command_provider)
    }

    /// Internal walker. Starts at `initial` and climbs the parent chain until a process whose parent is a Warp terminal-server is
    /// found, or until the depth cap is hit.
    ///
    /// The depth cap (16) is generous enough to cover realistic nesting (hook CLI -> claude -> zsh -> optional wrapper -> Warp shell)
    /// while bounding the walk so a broken ps chain cannot loop forever.
    pub(crate) fn resolve_pane_context(initial: u32, parent_pid_provider: &dyn Fn(u32) -> Option<u32>, command_provider: &dyn Fn(u32) -> Option<String>) -> Option<PaneContext> {
        let mut current = initial;
        for _ in 0..16 {
            if current <= 1 {
                return None;
            }
            let parent = parent_pid_provider(current).filter(|p| *p > 1)?;
            if let Some(parent_command) = command_provider(parent) {
                if Self::is_warp_terminal_server(&parent_command) {
                    return Some(PaneContext { shell_pid: current, terminal_server_pid: parent });
                }
            }
            current = parent;
        }
        None
    }

    /// True when `command` looks like Warp's `terminal-server` helper invocation. Matches both Warp Stable and Warp Preview because
    /// both ship the binary under `/Warp.app/` and pass the `terminal-server` subcommand on the argv line. On Windows the binary
    /// is `warp.exe` / `warp-preview.exe` (backslashes are folded to `/` first).
    pub(crate) fn is_warp_terminal_server(command: &str) -> bool {
        let lower = command.to_lowercase().replace('\\', "/");
        let is_warp_binary = lower.contains("/warp.app/") || lower.contains("/warp.exe") || lower.contains("/warp-preview.exe");
        is_warp_binary && lower.contains("terminal-server")
    }
}

/// The Warp pane that hosts the agent (`ClaudeHookPayload.defaultWarpPaneResolver`): the pid-based lookup first (unambiguous even
/// for sibling tabs sharing a cwd), the cwd-based lookup when pid correlation is unavailable. `starting_from` is the pid whose
/// ancestors are searched (`None`: the calling process).
pub fn default_warp_pane_resolver(cwd: &str, starting_from: Option<u32>) -> Option<String> {
    let reader = WarpSqliteReader::standard();
    let context = match starting_from {
        Some(pid) => WarpProcessResolver::resolve_pane_context_of(pid, &default_parent_pid_provider, &default_command_provider),
        None => WarpProcessResolver::resolve_current_pane_context(),
    };
    if let Some(context) = context {
        if let Some(uuid) = reader.lookup_pane_uuid_by_shell_pid_of_server(context.shell_pid, context.terminal_server_pid) {
            return Some(uuid);
        }
    }
    reader.lookup_pane_uuid_for_cwd(cwd)
}

#[cfg(not(windows))]
fn parent_of_current_process() -> u32 {
    std::os::unix::process::parent_id()
}

#[cfg(windows)]
fn parent_of_current_process() -> u32 {
    let me = std::process::id();
    crate::tmux_pane::winproc::table().iter().find(|e| e.pid == me).map(|e| e.ppid).unwrap_or(0)
}

#[cfg(not(windows))]
fn default_parent_pid_provider(pid: u32) -> Option<u32> {
    waitplay_core::subprocess::output("/bin/ps", &["-o", "ppid=", "-p", &pid.to_string()], waitplay_core::subprocess::DEFAULT_TIMEOUT)?.trim().parse().ok()
}

#[cfg(not(windows))]
fn default_command_provider(pid: u32) -> Option<String> {
    waitplay_core::subprocess::output("/bin/ps", &["-o", "command=", "-p", &pid.to_string()], waitplay_core::subprocess::DEFAULT_TIMEOUT).map(|s| s.trim().to_string())
}

#[cfg(windows)]
fn default_parent_pid_provider(pid: u32) -> Option<u32> {
    crate::tmux_pane::winproc::table().iter().find(|e| e.pid == pid).map(|e| e.ppid)
}

#[cfg(windows)]
fn default_command_provider(pid: u32) -> Option<String> {
    crate::tmux_pane::winproc::command_line(pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    // MARK: - WarpSQLiteReaderTests

    #[test]
    fn default_database_path_points_to_warp_group_container() {
        let path = WarpSqliteReader::default_database_path_in("/Users/u", None, false);
        assert!(path.ends_with("/Library/Group Containers/2BBY89MBSN.dev.warp/Library/Application Support/dev.warp.Warp-Stable/warp.sqlite"));
        // Path should be absolute and start with the user's home dir.
        assert!(path.starts_with("/Users/u"));
        // the live answer of this system starts with the user's home dir (macOS) or %LOCALAPPDATA% (Windows)
        let live = WarpSqliteReader::default_database_path();
        if cfg!(windows) {
            assert!(live.ends_with("\\warp\\Warp\\data\\warp.sqlite"));
        } else {
            assert!(live.ends_with("/dev.warp.Warp-Stable/warp.sqlite"));
        }
    }

    #[test]
    fn windows_database_lives_under_local_app_data() {
        assert_eq!(WarpSqliteReader::default_database_path_in("C:\\Users\\u", Some("C:\\Users\\u\\AppData\\Local"), true), "C:\\Users\\u\\AppData\\Local\\warp\\Warp\\data\\warp.sqlite");
        assert_eq!(WarpSqliteReader::default_database_path_in("C:\\Users\\u\\", None, true), "C:\\Users\\u\\AppData\\Local\\warp\\Warp\\data\\warp.sqlite");
    }

    #[test]
    fn reader_accepts_explicit_path_override() {
        let custom = "/tmp/warp-fixture.sqlite";
        let reader = WarpSqliteReader::new(custom);
        assert_eq!(reader.database_path, custom);
    }

    #[test]
    fn lookup_pane_uuid_returns_uppercase_hex_for_claude_in_known_cwd() {
        let fx = Fixture::new(Scenario::ThreeTabsTwoClaudes);
        let reader = fx.reader();
        let uuid = reader.lookup_pane_uuid_for_cwd("/Users/u/open-vibe-island");
        assert_eq!(uuid.as_deref(), Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"));
    }

    #[test]
    fn lookup_pane_uuid_returns_nil_for_cwd_without_claude_command() {
        let fx = Fixture::new(Scenario::ThreeTabsTwoClaudes);
        assert_eq!(fx.reader().lookup_pane_uuid_for_cwd("/nonexistent"), None);
    }

    #[test]
    fn lookup_pane_uuid_returns_nil_for_missing_database_file() {
        let reader = WarpSqliteReader::new("/nonexistent/path/warp.sqlite");
        assert_eq!(reader.lookup_pane_uuid_for_cwd("/any"), None);
    }

    #[test]
    fn lookup_pane_uuid_falls_back_to_command_history_when_terminal_panes_cwd_is_stale() {
        // Regression for the compound-command flow: user opens a new Warp tab and pastes `mkdir -p /tmp/compound-test && cd
        // /tmp/compound-test && claude` as one line. Warp's shell integration wrote a precmd-<session>-1 block at the very first
        // prompt render (before the compound command ran), linking the shell session to the pane uuid, but terminal_panes.cwd
        // was never updated past the initial /Users/u because the second prompt never rendered. The primary cwd lookup returns
        // nil; the fallback must inspect the commands history, match the `cd /tmp/compound-test` pattern, follow
        // commands.session_id -> blocks.precmd-<session_id>-* -> pane_leaf_uuid.
        let fx = Fixture::new(Scenario::CompoundCommandFlow);
        let uuid = fx.reader().lookup_pane_uuid_for_cwd("/tmp/compound-test");
        assert_eq!(uuid.as_deref(), Some("DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD"));
    }

    #[test]
    fn lookup_pane_uuid_fallback_accepts_firmlink_flipped_input() {
        // Hook payloads arrive with /private/tmp/compound-test because Claude Code captures cwd via getcwd() which resolves the
        // firmlink. The original command was typed as `cd /tmp/compound-test`. The fallback must try both forms so the
        // cross-match succeeds.
        let fx = Fixture::new(Scenario::CompoundCommandFlow);
        let uuid = fx.reader().lookup_pane_uuid_for_cwd("/private/tmp/compound-test");
        assert_eq!(uuid.as_deref(), Some("DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD"));
    }

    #[test]
    fn lookup_pane_uuid_by_shell_pid_returns_uuid_at_the_same_index_as_shell_in_sorted_siblings() {
        // Core correlation: Warp spawns one shell child per pane in tab creation order, and writes terminal_panes rows in the same
        // order. The Nth child of Warp's terminal-server (by pid ASC) owns the Nth pane (by tab_id ASC). This is the signal that
        // disambiguates sibling tabs sharing the same cwd, a case neither the primary cwd lookup nor the commands-history
        // fallback can resolve.
        let fx = Fixture::new(Scenario::ThreeTabsTwoClaudes);
        let reader = fx.reader();
        let siblings = [2001, 2002, 2003];

        // Shell 2001 (index 0 after sort) -> first pane in tab order = AAAA (giftcard).
        assert_eq!(reader.lookup_pane_uuid_by_shell_pid(2001, &siblings).as_deref(), Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"));
        // Shell 2002 (index 1) -> second pane = BBBB (open-vibe-island).
        assert_eq!(reader.lookup_pane_uuid_by_shell_pid(2002, &siblings).as_deref(), Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"));
        // Shell 2003 (index 2) -> third pane = CCCC (/tmp).
        assert_eq!(reader.lookup_pane_uuid_by_shell_pid(2003, &siblings).as_deref(), Some("CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC"));
    }

    #[test]
    fn lookup_pane_uuid_by_shell_pid_returns_nil_when_shell_is_not_in_siblings() {
        // Guards against a stale shellPID (e.g. the shell exited and a new one took its pid, or the caller passed a pid that is
        // not a direct child of terminal-server). The correct fallback is nil: never guess.
        let fx = Fixture::new(Scenario::ThreeTabsTwoClaudes);
        assert_eq!(fx.reader().lookup_pane_uuid_by_shell_pid(9999, &[2001, 2002, 2003]), None);
    }

    #[test]
    fn lookup_pane_uuid_by_shell_pid_sorts_siblings_before_indexing() {
        // Caller may pass siblings in arbitrary order (e.g. the order pgrep prints them in, which is not guaranteed to be sorted).
        // The pid->index correlation depends on ASCENDING sort, so the method must impose the ordering itself.
        let fx = Fixture::new(Scenario::ThreeTabsTwoClaudes);
        // pgrep output order flipped: still must resolve to the right pane.
        assert_eq!(fx.reader().lookup_pane_uuid_by_shell_pid(2001, &[2003, 2001, 2002]).as_deref(), Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"));
    }

    #[test]
    fn lookup_pane_uuid_by_shell_pid_returns_nil_when_pane_is_in_background_window() {
        // Regression for PR #266 Codex review [P1]: the jump only cycles tabs within Warp's frontmost window. If the pid-based
        // lookup returns a pane uuid from a background window, the cycle loop can never match it and the jump times out with
        // "could not confirm precision focus", a consistent failure for every multi-window user.
        //
        // Fixture has two windows: window 1 is active (tabs 1..2), window 2 is background (tabs 3..4). Shell pid 3003 maps to the
        // index 2 pane globally, which is window 2's first tab. The lookup must return nil for that shell even though the pid <->
        // index correlation itself is correct, because the resolved pane is not in the active window.
        let fx = Fixture::new(Scenario::TwoWindowsFourPanes);
        let reader = fx.reader();
        let siblings = [3001, 3002, 3003, 3004];

        // Shells for panes in window 1 (active): accepted.
        assert_eq!(reader.lookup_pane_uuid_by_shell_pid(3001, &siblings).as_deref(), Some("11111111111111111111111111111111"));
        assert_eq!(reader.lookup_pane_uuid_by_shell_pid(3002, &siblings).as_deref(), Some("22222222222222222222222222222222"));
        // Shells for panes in window 2 (background): rejected.
        assert_eq!(reader.lookup_pane_uuid_by_shell_pid(3003, &siblings), None);
        assert_eq!(reader.lookup_pane_uuid_by_shell_pid(3004, &siblings), None);
    }

    #[test]
    fn lookup_pane_uuid_by_shell_pid_falls_back_to_smallest_window_when_active_window_is_null() {
        // On real hardware `app.active_window_id` occasionally reads back NULL while Warp is mid-transition. Blindly rejecting
        // would break every lookup, including the common single-window case where every pane is obviously reachable. The fallback
        // uses `MIN(window_id)` from tabs, which equals the only window when there is only one.
        let fx = Fixture::new(Scenario::TwoWindowsActiveNull);
        let reader = fx.reader();
        // With active_window_id NULL, MIN(window_id) = 1 (the smaller of the two). Window 1's panes are still accepted; window 2's
        // are still rejected, but now by the fallback, not by the primary query.
        let siblings = [3001, 3002, 3003, 3004];
        assert_eq!(reader.lookup_pane_uuid_by_shell_pid(3001, &siblings).as_deref(), Some("11111111111111111111111111111111"));
        assert_eq!(reader.lookup_pane_uuid_by_shell_pid(3003, &siblings), None);
    }

    #[test]
    fn current_focused_pane_uuid_returns_focused_leaf_of_active_tab_with_splits() {
        // Regression for PR #266 Codex review [P1]: the previous `currentFocusedPaneUUID` query offset into `tabs JOIN pane_nodes`
        // using `windows.active_tab_index`, but `active_tab_index` counts tabs while the join returns one row per LEAF pane. The
        // moment any earlier tab has a split, the join row count no longer matches and the offset returns the wrong leaf.
        //
        // Fixture: window 1 has 3 tabs, tab 1 is split into two leaves. active_tab_index = 1 means "the second tab". The focused
        // leaf of tab 2 must come back, NOT tab 1's second split leaf (which is what the old query returned).
        let fx = Fixture::new(Scenario::ThreeTabsWithFirstSplit);
        assert_eq!(fx.reader().current_focused_pane_uuid().as_deref(), Some("66666666666666666666666666666666"));
    }

    #[test]
    fn current_focused_pane_uuid_recovers_when_active_window_id_is_null() {
        // Real-world regression: on a live Warp database we observed `app.active_window_id` was NULL mid-session (Warp writes it
        // lazily, and between certain transitions it reads back as NULL). The previous nested-subquery form propagated NULL into
        // the OFFSET expression and SQLite aborted with "datatype mismatch": every call to current_focused_pane_uuid() returned
        // nil, which broke the precision-jump cycle loop (initialFocused unknown -> loop cannot shortcut via fast-path).
        //
        // The fix is to do the active-window resolution in the caller, falling back to MIN(window_id) when `app.active_window_id`
        // is NULL.
        let fx = Fixture::new(Scenario::SingleWindowActiveNull);
        // Single window with 2 tabs; active_tab_index=1 (second tab). Fallback sets active window = 1, query drills into tab 2 and
        // returns its leaf pane.
        assert_eq!(fx.reader().current_focused_pane_uuid().as_deref(), Some("22222222222222222222222222222222"));
    }

    #[test]
    fn current_focused_pane_uuid_prefers_the_focused_leaf_within_a_split_tab() {
        // Within a single split tab, `pane_leaves.is_focused` picks the right leaf. Without this filter, every jump into a split
        // tab would land on whichever leaf has the lowest pane_nodes.id, and the user's live terminal would not be the focused
        // target.
        let fx = Fixture::new(Scenario::SingleTabSplitLeftFocused);
        // The split tab has two leaves; pane_leaves marks the right leaf (uuid BBBB) as focused. The left leaf (AAAA) must NOT be
        // returned even though its pane_nodes.id is smaller.
        assert_eq!(fx.reader().current_focused_pane_uuid().as_deref(), Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"));
    }

    #[test]
    fn lookup_pane_uuid_by_shell_pid_returns_nil_when_index_is_out_of_range() {
        // Simulates a transient state where siblings list contains more entries than terminal_panes. Could happen if Warp is
        // mid-spawn on a new tab, or if a helper process is counted as a sibling by accident. Better to return nil than guess.
        let fx = Fixture::new(Scenario::ThreeTabsTwoClaudes);
        // Six siblings, but only 3 panes: shell 2006 (index 5) is out of range.
        assert_eq!(fx.reader().lookup_pane_uuid_by_shell_pid(2006, &[2001, 2002, 2003, 2004, 2005, 2006]), None);
    }

    #[test]
    fn lookup_pane_uuid_fallback_finds_pane_even_without_any_precmd_blocks() {
        // Discovered against a real Warp SQLite during local E2E testing: Warp does NOT always write `precmd-<session>-1` for a
        // shell session. Specifically, when the user opens a new tab and immediately pastes a compound command like `mkdir -p
        // /tmp/foo && cd /tmp/foo && claude`, claude grabs the TTY before Warp's shell integration has a chance to record even
        // the first prompt. The commands row exists but the blocks table has ZERO precmd entries for that session_id.
        //
        // This breaks any fallback that depends on a precmd block linking session -> pane uuid. We instead correlate via
        // `commands.pwd = terminal_panes.cwd` (both reflect the pane's inherited initial cwd), with the NOT EXISTS filter
        // excluding panes already "owned" by a different session via their own precmd blocks. In this fixture there's a sibling
        // pane with blocks tying it to a different session: the orphan pane (no blocks) is the only valid match.
        let fx = Fixture::new(Scenario::CompoundCommandInSiblingTabFlow);
        // Scenario: two sibling tabs both with inherited cwd /tmp/sibling. Tab X (uuid AAAA) has precmd blocks tied to its own
        // shell session 10001. Tab Y (uuid CCCC) has NO precmd blocks at all: the compound-command-hijacks-TTY flow. The `cd
        // /tmp/target && claude` command for tab Y's session 10002 lives in commands but is not linked to any pane via blocks.
        // The fallback must correlate commands.pwd with terminal_panes.cwd AND exclude tab X (owned by another session) to land
        // on tab Y.
        let uuid = fx.reader().lookup_pane_uuid_for_cwd("/tmp/target");
        assert_eq!(uuid.as_deref(), Some("CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC"));
    }

    #[test]
    fn lookup_pane_uuid_fallback_skips_orphan_blocks_from_closed_tabs() {
        // When the user closes a Warp tab, Warp prunes the `terminal_panes` row for that tab but leaves the historical `commands`
        // and `blocks` entries in place: this is visible on the real database, which routinely has ~1000+ blocks against a
        // handful of live terminal_panes rows. The fallback must reject matches whose resolved pane_leaf_uuid is no longer
        // present in terminal_panes, otherwise a stale hit would pass a ghost uuid to the precision jump cycle loop, which would
        // spin its entire cap never seeing that uuid in the focused pane read. Graceful degradation is "activate Warp, no precise
        // target", not "cycle for a second then give up".
        let fx = Fixture::new(Scenario::CompoundCommandFlow);
        // The fixture has an orphan command+block pair pointing at pane uuid FFFF... with no matching terminal_panes row.
        assert_eq!(fx.reader().lookup_pane_uuid_for_cwd("/tmp/closed-tab-cwd"), None);
    }

    #[test]
    fn lookup_pane_uuid_fallback_does_not_false_positive_on_substring_cwd() {
        // The fallback uses GLOB '*cd <target>[ ;&|]*' which must not be vulnerable to substring collision: a query for `/tmp/foo`
        // must not match a command like `cd /tmp/foo-extended`. Pin the boundary behavior.
        let fx = Fixture::new(Scenario::CompoundCommandFlow);
        // The fixture has a `cd /tmp/compound-test-extended && claude` command pointed at a different pane uuid. A lookup for the
        // shorter path must NOT match it.
        assert_eq!(fx.reader().lookup_pane_uuid_for_cwd("/tmp/compound"), None);
    }

    #[test]
    fn lookup_pane_uuid_primary_still_wins_when_terminal_panes_cwd_is_populated() {
        // When terminal_panes.cwd IS populated (normal case where the user ran a non-TUI command between `cd` and `claude`), the
        // primary cwd query should still win and we should not fall through to the slower commands-table fallback. This is
        // pinned by reusing the threeTabsTwoClaudes scenario which has populated terminal_panes.cwd for
        // /Users/u/open-vibe-island.
        let fx = Fixture::new(Scenario::ThreeTabsTwoClaudes);
        let uuid = fx.reader().lookup_pane_uuid_for_cwd("/Users/u/open-vibe-island");
        assert_eq!(uuid.as_deref(), Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"));
    }

    #[test]
    fn current_focused_pane_uuid_returns_active_tabs_uuid() {
        let fx = Fixture::new(Scenario::ThreeTabsTwoClaudes);
        // Scenario has active_tab_index = 1 which is tab id 2 (open-vibe-island).
        assert_eq!(fx.reader().current_focused_pane_uuid().as_deref(), Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"));
    }

    #[test]
    fn current_focused_pane_uuid_returns_nil_for_missing_database() {
        let reader = WarpSqliteReader::new("/nonexistent.sqlite");
        assert_eq!(reader.current_focused_pane_uuid(), None);
    }

    #[test]
    fn tab_count_in_active_window_returns_count() {
        let fx = Fixture::new(Scenario::ThreeTabsTwoClaudes);
        assert_eq!(fx.reader().tab_count_in_active_window(), 3);
    }

    #[test]
    fn tab_count_in_active_window_returns_zero_for_missing_database() {
        let reader = WarpSqliteReader::new("/nonexistent.sqlite");
        assert_eq!(reader.tab_count_in_active_window(), 0);
    }

    #[test]
    fn cwd_lookup_candidates_adds_the_firmlink_flipped_sibling() {
        assert_eq!(WarpSqliteReader::cwd_lookup_candidates("/tmp/foo"), vec!["/tmp/foo", "/private/tmp/foo"]);
        assert_eq!(WarpSqliteReader::cwd_lookup_candidates("/private/tmp"), vec!["/private/tmp", "/tmp"]);
        assert_eq!(WarpSqliteReader::cwd_lookup_candidates("/var/x"), vec!["/var/x", "/private/var/x"]);
        assert_eq!(WarpSqliteReader::cwd_lookup_candidates("/private/var/x"), vec!["/private/var/x", "/var/x"]);
        assert_eq!(WarpSqliteReader::cwd_lookup_candidates("/Users/u"), vec!["/Users/u"]);
        assert_eq!(WarpSqliteReader::cwd_lookup_candidates("/tmpfoo"), vec!["/tmpfoo"]);
    }

    #[test]
    fn the_database_is_opened_read_only() {
        let fx = Fixture::new(Scenario::ThreeTabsTwoClaudes);
        let db = fx.reader().open_read_only().expect("opens");
        assert!(db.execute("INSERT INTO app (id, active_window_id) VALUES (9, 9)", []).is_err());
    }

    // MARK: - Fixture

    /// Builds a minimal synthetic warp.sqlite with the exact schema columns the reader queries. Only the queried subset is present;
    /// other tables and constraints are omitted intentionally to keep the fixture short. Lives in a temp dir, removed on drop.
    struct Fixture {
        dir: std::path::PathBuf,
        path: std::path::PathBuf,
    }

    impl Fixture {
        fn new(scenario: Scenario) -> Fixture {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!("warp-fixture-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("warp.sqlite");
            let db = Connection::open(&path).expect("open (create)");
            let schema = "CREATE TABLE app (id INTEGER PRIMARY KEY, active_window_id INTEGER); \
                          CREATE TABLE windows (id INTEGER PRIMARY KEY, active_tab_index INTEGER NOT NULL); \
                          CREATE TABLE tabs (id INTEGER PRIMARY KEY, window_id INTEGER NOT NULL); \
                          CREATE TABLE pane_nodes (id INTEGER PRIMARY KEY, tab_id INTEGER NOT NULL, is_leaf BOOLEAN NOT NULL); \
                          CREATE TABLE terminal_panes (id INTEGER PRIMARY KEY, uuid BLOB NOT NULL, cwd TEXT); \
                          CREATE TABLE commands (id INTEGER PRIMARY KEY, session_id INTEGER, command TEXT, pwd TEXT); \
                          CREATE TABLE blocks (id INTEGER PRIMARY KEY, pane_leaf_uuid BLOB, block_id TEXT); \
                          CREATE TABLE pane_leaves (pane_node_id INTEGER PRIMARY KEY, is_focused BOOLEAN NOT NULL DEFAULT 0);";
            db.execute_batch(schema).expect("schema");
            for row in scenario.rows() {
                db.execute_batch(row).unwrap_or_else(|e| panic!("insert failed: {e}: {row}"));
            }
            drop(db);
            Fixture { dir, path }
        }

        fn reader(&self) -> WarpSqliteReader {
            WarpSqliteReader::new(&self.path.to_string_lossy())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    enum Scenario {
        /// Models the "compound command" flow where Warp's shell integration never updates `terminal_panes.cwd` past the initial
        /// shell cwd because the user ran `cd <target> && claude` as a single pasted line and claude's TUI took over before a
        /// second prompt could render.
        ///
        /// Pane D had one prompt render at shell startup (cwd /Users/u), wrote precmd-9001-1, then executed the compound command,
        /// so terminal_panes.cwd stays /Users/u but the commands table records the full text with `cd /tmp/compound-test`.
        ///
        /// Pane E is a separate shell that ran a NEAR-miss command (`cd /tmp/compound-test-extended`) so we can pin that the
        /// fallback doesn't false-positive on substring collisions.
        CompoundCommandFlow,
        /// Models the "compound command in a sibling tab" flow where Warp did not write ANY precmd block for the new shell. The
        /// user has two tabs, both with inherited initial cwd /tmp/sibling:
        ///
        /// - Tab A (pane uuid AAAA): an older shell session 10001 that ran a `pwd` (or similar non-TUI command) before starting
        ///   claude, so Warp did write precmd-10001-1 and precmd-10001-2 blocks tying the pane to session 10001. This is the
        ///   "test-b" equivalent: the already-running tab the user is NOT targeting.
        ///
        /// - Tab C (pane uuid CCCC): a newer shell session 10002 that was opened as a new tab (inheriting cwd from Tab A's focus)
        ///   and IMMEDIATELY pasted a compound command. claude took the TTY before Warp's shell integration could render a first
        ///   prompt, so there are ZERO precmd blocks for session 10002. This is the "test-c" equivalent: the target the user IS
        ///   trying to jump to.
        ///
        /// The fallback must correlate commands.pwd (/tmp/sibling) -> terminal_panes.cwd (/tmp/sibling) and exclude Tab A via the
        /// NOT EXISTS foreign-block check, leaving Tab C as the only valid match even though Tab C has zero blocks of its own.
        CompoundCommandInSiblingTabFlow,
        /// Models a user with two Warp windows open: window 1 is active (`app.active_window_id = 1`), each window has two tabs,
        /// one leaf pane per tab. The pid-based lookup must reject panes in window 2 even though the pid index maps to them
        /// correctly, because the jump only cycles tabs in the frontmost window and would otherwise chase an unreachable uuid.
        TwoWindowsFourPanes,
        /// Same topology as `TwoWindowsFourPanes` but with `app.active_window_id = NULL`. Exercises the fallback to
        /// `MIN(window_id)` that keeps single-window lookups working even when Warp hasn't populated the pointer yet.
        TwoWindowsActiveNull,
        /// Pins `current_focused_pane_uuid` handling of a split tab earlier in the tab order. Window 1 has three tabs; tab 1 is
        /// split into TWO leaf panes (`pane_nodes` ids 10 and 11, both `is_leaf = 1`, tab_id = 1), tab 2 and tab 3 each have a
        /// single leaf (ids 20 and 30). `active_tab_index = 1` means "the second tab", which is tab_id 2, pane 20.
        ///
        /// The OLD query `LIMIT 1 OFFSET 1` against `tabs JOIN pane_nodes` would skip past pane 10 and land on pane 11 (tab 1's
        /// second split leaf), which is wrong. The new query selects tab 2 by offset and then drills into its leaves.
        ThreeTabsWithFirstSplit,
        /// Single-window database with `app.active_window_id` NULL, two tabs, `windows.active_tab_index=1` (second tab). The
        /// fallback to `MIN(window_id)` must pick window 1 and the query must drill into tab 2's leaf.
        SingleWindowActiveNull,
        /// Pins the "prefer the focused leaf within a split tab" behavior. Single tab with two leaves; `pane_leaves` marks the
        /// right leaf (pane_nodes 11 -> pane uuid BBBB) as focused. The lookup must return BBBB, NOT AAAA, even though AAAA has
        /// the smaller pane_nodes.id and would win a naive ordering.
        SingleTabSplitLeftFocused,
        /// Three tabs in one window. Tab 1 cwd=giftcard (pane uuid AAAA...), tab 2 cwd=open-vibe-island (pane uuid BBBB...), tab 3
        /// cwd=/tmp (pane uuid CCCC...). Claude was launched in giftcard from Warp shell session 1001 and in open-vibe-island
        /// from 1002.
        ThreeTabsTwoClaudes,
    }

    impl Scenario {
        fn rows(&self) -> Vec<&'static str> {
            match self {
                Scenario::CompoundCommandFlow => vec![
                    "INSERT INTO app (id, active_window_id) VALUES (1, 1);",
                    "INSERT INTO windows (id, active_tab_index) VALUES (1, 0);",
                    "INSERT INTO tabs (id, window_id) VALUES (1, 1), (2, 1);",
                    "INSERT INTO pane_nodes (id, tab_id, is_leaf) VALUES (1, 1, 1), (2, 2, 1);",
                    "INSERT INTO terminal_panes (id, uuid, cwd) VALUES \
                     (1, x'DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD', '/Users/u'),\
                     (2, x'EEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEE', '/Users/u');",
                    "INSERT INTO commands (id, session_id, command, pwd) VALUES \
                     (300, 9001, 'mkdir -p /tmp/compound-test && cd /tmp/compound-test && claude', '/Users/u'),\
                     (301, 9002, 'mkdir -p /tmp/compound-test-extended && cd /tmp/compound-test-extended && claude', '/Users/u'),\
                     (302, 9003, 'cd /tmp/closed-tab-cwd && claude', '/Users/u');",
                    // Orphan row 302/FFFF: represents a shell session whose tab was closed. commands + blocks linger but
                    // terminal_panes is pruned. The fallback must not return FFFF... because no such pane exists anymore.
                    "INSERT INTO blocks (id, pane_leaf_uuid, block_id) VALUES \
                     (1, x'DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD', 'precmd-9001-1'),\
                     (2, x'EEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEE', 'precmd-9002-1'),\
                     (3, x'FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF', 'precmd-9003-1');",
                ],
                Scenario::CompoundCommandInSiblingTabFlow => vec![
                    "INSERT INTO app (id, active_window_id) VALUES (1, 1);",
                    "INSERT INTO windows (id, active_tab_index) VALUES (1, 0);",
                    "INSERT INTO tabs (id, window_id) VALUES (1, 1), (2, 1);",
                    "INSERT INTO pane_nodes (id, tab_id, is_leaf) VALUES (1, 1, 1), (2, 2, 1);",
                    // Both panes inherited the same initial cwd because the new tab opened as a sibling to the first.
                    "INSERT INTO terminal_panes (id, uuid, cwd) VALUES \
                     (1, x'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA', '/tmp/sibling'),\
                     (2, x'CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC', '/tmp/sibling');",
                    // Both shell sessions ran commands with pwd=/tmp/sibling. Session 10001 has non-compound command history (a
                    // plain `pwd` before claude). Session 10002 has ONLY the compound cd+claude.
                    "INSERT INTO commands (id, session_id, command, pwd) VALUES \
                     (400, 10001, 'pwd', '/tmp/sibling'),\
                     (401, 10001, 'claude', '/tmp/sibling'),\
                     (402, 10002, 'mkdir -p /tmp/target && cd /tmp/target && claude', '/tmp/sibling');",
                    // Session 10001 has two precmd blocks (one at first prompt, one after `pwd` completed). Session 10002 has no
                    // blocks at all: the compound command ran before the first prompt.
                    "INSERT INTO blocks (id, pane_leaf_uuid, block_id) VALUES \
                     (1, x'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA', 'precmd-10001-1'),\
                     (2, x'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA', 'precmd-10001-2');",
                ],
                Scenario::TwoWindowsFourPanes => vec![
                    "INSERT INTO app (id, active_window_id) VALUES (1, 1);",
                    "INSERT INTO windows (id, active_tab_index) VALUES (1, 0), (2, 0);",
                    // window 1 tabs (active), window 2 tabs (background)
                    "INSERT INTO tabs (id, window_id) VALUES (1, 1), (2, 1), (3, 2), (4, 2);",
                    "INSERT INTO pane_nodes (id, tab_id, is_leaf) VALUES (1, 1, 1), (2, 2, 1), (3, 3, 1), (4, 4, 1);",
                    "INSERT INTO terminal_panes (id, uuid, cwd) VALUES \
                     (1, x'11111111111111111111111111111111', '/window-1-tab-1'),\
                     (2, x'22222222222222222222222222222222', '/window-1-tab-2'),\
                     (3, x'33333333333333333333333333333333', '/window-2-tab-1'),\
                     (4, x'44444444444444444444444444444444', '/window-2-tab-2');",
                ],
                Scenario::TwoWindowsActiveNull => vec![
                    "INSERT INTO app (id, active_window_id) VALUES (1, NULL);",
                    "INSERT INTO windows (id, active_tab_index) VALUES (1, 0), (2, 0);",
                    "INSERT INTO tabs (id, window_id) VALUES (1, 1), (2, 1), (3, 2), (4, 2);",
                    "INSERT INTO pane_nodes (id, tab_id, is_leaf) VALUES (1, 1, 1), (2, 2, 1), (3, 3, 1), (4, 4, 1);",
                    "INSERT INTO terminal_panes (id, uuid, cwd) VALUES \
                     (1, x'11111111111111111111111111111111', '/window-1-tab-1'),\
                     (2, x'22222222222222222222222222222222', '/window-1-tab-2'),\
                     (3, x'33333333333333333333333333333333', '/window-2-tab-1'),\
                     (4, x'44444444444444444444444444444444', '/window-2-tab-2');",
                ],
                Scenario::ThreeTabsWithFirstSplit => vec![
                    "INSERT INTO app (id, active_window_id) VALUES (1, 1);",
                    "INSERT INTO windows (id, active_tab_index) VALUES (1, 1);",
                    "INSERT INTO tabs (id, window_id) VALUES (1, 1), (2, 1), (3, 1);",
                    // Tab 1: SPLIT into two leaves. Tab 2: single leaf. Tab 3: single leaf.
                    "INSERT INTO pane_nodes (id, tab_id, is_leaf) VALUES (10, 1, 1), (11, 1, 1), (20, 2, 1), (30, 3, 1);",
                    "INSERT INTO terminal_panes (id, uuid, cwd) VALUES \
                     (10, x'44444444444444444444444444444444', '/tab-1-left'),\
                     (11, x'55555555555555555555555555555555', '/tab-1-right'),\
                     (20, x'66666666666666666666666666666666', '/tab-2'),\
                     (30, x'77777777777777777777777777777777', '/tab-3');",
                    // pane_leaves: none focused explicitly; the single-leaf tabs (20, 30) have no split so focus is trivially the
                    // only leaf.
                    "INSERT INTO pane_leaves (pane_node_id, is_focused) VALUES (10, 0), (11, 0), (20, 1), (30, 0);",
                ],
                Scenario::SingleWindowActiveNull => vec![
                    "INSERT INTO app (id, active_window_id) VALUES (1, NULL);",
                    "INSERT INTO windows (id, active_tab_index) VALUES (1, 1);",
                    "INSERT INTO tabs (id, window_id) VALUES (1, 1), (2, 1);",
                    "INSERT INTO pane_nodes (id, tab_id, is_leaf) VALUES (1, 1, 1), (2, 2, 1);",
                    "INSERT INTO terminal_panes (id, uuid, cwd) VALUES \
                     (1, x'11111111111111111111111111111111', '/tab-1'),\
                     (2, x'22222222222222222222222222222222', '/tab-2');",
                ],
                Scenario::SingleTabSplitLeftFocused => vec![
                    "INSERT INTO app (id, active_window_id) VALUES (1, 1);",
                    "INSERT INTO windows (id, active_tab_index) VALUES (1, 0);",
                    "INSERT INTO tabs (id, window_id) VALUES (1, 1);",
                    "INSERT INTO pane_nodes (id, tab_id, is_leaf) VALUES (10, 1, 1), (11, 1, 1);",
                    "INSERT INTO terminal_panes (id, uuid, cwd) VALUES \
                     (10, x'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA', '/left'),\
                     (11, x'BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB', '/right');",
                    "INSERT INTO pane_leaves (pane_node_id, is_focused) VALUES (10, 0), (11, 1);",
                ],
                Scenario::ThreeTabsTwoClaudes => vec![
                    "INSERT INTO app (id, active_window_id) VALUES (1, 1);",
                    // tab index 1 = second tab (0-based)
                    "INSERT INTO windows (id, active_tab_index) VALUES (1, 1);",
                    "INSERT INTO tabs (id, window_id) VALUES (1, 1), (2, 1), (3, 1);",
                    "INSERT INTO pane_nodes (id, tab_id, is_leaf) VALUES (1, 1, 1), (2, 2, 1), (3, 3, 1);",
                    "INSERT INTO terminal_panes (id, uuid, cwd) VALUES \
                     (1, x'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA', '/Users/u/giftcard'),\
                     (2, x'BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB', '/Users/u/open-vibe-island'),\
                     (3, x'CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC', '/tmp');",
                    "INSERT INTO commands (id, session_id, command, pwd) VALUES \
                     (100, 1001, 'cd giftcard', '/Users/u'),\
                     (101, 1001, 'claude --dangerously-skip-permissions', '/Users/u/giftcard'),\
                     (200, 1002, 'claude --dangerously-skip-permissions', '/Users/u/open-vibe-island');",
                    "INSERT INTO blocks (id, pane_leaf_uuid, block_id) VALUES \
                     (1, x'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA', 'precmd-1001-1'),\
                     (2, x'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA', 'precmd-1001-2'),\
                     (3, x'BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB', 'precmd-1002-1');",
                ],
            }
        }
    }

    // MARK: - WarpProcessResolverTests

    fn resolve(parents: &HashMap<u32, u32>, commands: &HashMap<u32, &str>, starting_from: u32) -> Option<PaneContext> {
        WarpProcessResolver::resolve_pane_context(starting_from, &|p| parents.get(&p).copied(), &|p| commands.get(&p).map(|c| c.to_string()))
    }

    #[test]
    fn resolve_returns_shell_and_server_when_parent_chain_reaches_terminal_server() {
        // Simulates the real chain: hook CLI (1000) -> claude (900) -> zsh (500) -> Warp terminal-server (200). The walker climbs
        // from its `startingFrom` argument, so we start at 900 (mimicking what getppid() would return if the hook CLI's own pid
        // were 1000). The expected shellPID is the LAST pid whose parent IS terminal-server: that's 500.
        let parents = HashMap::from([(900, 500), (500, 200), (200, 1)]);
        let commands = HashMap::from([
            (900, "claude --dangerously-skip-permissions"),
            (500, "-zsh"),
            (200, "/Applications/Warp.app/Contents/MacOS/stable terminal-server --parent-pid=199"),
            (1, "launchd"),
        ]);
        assert_eq!(resolve(&parents, &commands, 900), Some(PaneContext { shell_pid: 500, terminal_server_pid: 200 }));
    }

    #[test]
    fn resolve_returns_nil_when_running_outside_warp() {
        // Simulates a Ghostty-hosted claude: parent chain never reaches a Warp terminal-server, just terminates at launchd.
        let parents = HashMap::from([(900, 500), (500, 150), (150, 1)]);
        let commands = HashMap::from([
            (900, "claude --dangerously-skip-permissions"),
            (500, "-zsh"),
            (150, "/Applications/Ghostty.app/Contents/MacOS/ghostty"),
            (1, "launchd"),
        ]);
        assert_eq!(resolve(&parents, &commands, 900), None);
    }

    #[test]
    fn resolve_caps_walk_depth_to_prevent_infinite_loops() {
        // Simulates a pathological chain that never terminates. The walker must give up via its depth cap rather than loop forever.
        // Use a cycle: 100 -> 200 -> 100.
        let parents = HashMap::from([(100, 200), (200, 100)]);
        let commands: HashMap<u32, &str> = HashMap::new(); // no Warp terminal-server anywhere
        assert_eq!(resolve(&parents, &commands, 100), None);
    }

    #[test]
    fn is_warp_terminal_server_matches_stable_build() {
        assert!(WarpProcessResolver::is_warp_terminal_server("/Applications/Warp.app/Contents/MacOS/stable terminal-server --parent-pid=8347"));
    }

    #[test]
    fn is_warp_terminal_server_is_case_insensitive() {
        // Real `ps` output is lowercase but documented behavior should not depend on case: pin the case-insensitive match so a
        // future Warp version that capitalizes `Warp.app` differently doesn't silently break the resolver.
        assert!(WarpProcessResolver::is_warp_terminal_server("/Applications/WARP.APP/Contents/MacOS/stable TERMINAL-SERVER --parent-pid=1"));
    }

    #[test]
    fn is_warp_terminal_server_rejects_main_warp_process() {
        // Warp's main GUI process runs the same binary but without the `terminal-server` subcommand. The walker must not treat it
        // as the pane-spawning terminal-server, otherwise the shellPID would point one level too high in the tree.
        assert!(!WarpProcessResolver::is_warp_terminal_server("/Applications/Warp.app/Contents/MacOS/stable"));
    }

    #[test]
    fn is_warp_terminal_server_rejects_unrelated_process() {
        assert!(!WarpProcessResolver::is_warp_terminal_server("/Applications/Ghostty.app/Contents/MacOS/ghostty"));
    }

    #[test]
    fn resolve_stops_at_main_warp_ancestor_without_reporting_it() {
        // When the chain reaches Warp's main process (which is NOT a terminal-server), the walker should keep climbing. If the next
        // parent IS launchd, it should give up with nil: we should never report "Warp main" as the terminal-server.
        let parents = HashMap::from([(900, 500), (500, 8347), (8347, 1)]);
        let commands = HashMap::from([
            (900, "claude"),
            (500, "-zsh"),
            (8347, "/Applications/Warp.app/Contents/MacOS/stable"), // main, not terminal-server
            (1, "launchd"),
        ]);
        assert_eq!(resolve(&parents, &commands, 900), None);
    }

    #[test]
    fn is_warp_terminal_server_matches_the_windows_binary() {
        assert!(WarpProcessResolver::is_warp_terminal_server("\"C:\\Users\\u\\AppData\\Local\\Programs\\Warp\\warp.exe\" terminal-server --parent-pid=4242"));
        assert!(!WarpProcessResolver::is_warp_terminal_server("C:\\Users\\u\\AppData\\Local\\Programs\\Warp\\warp.exe"));
        assert!(!WarpProcessResolver::is_warp_terminal_server("C:\\Windows\\System32\\cmd.exe /c terminal-server"));
    }

    #[cfg(windows)]
    #[test]
    fn enumerate_child_pids_lists_the_children_of_a_process() {
        let mut child = std::process::Command::new("cmd").args(["/c", "ping -n 3 127.0.0.1 >nul"]).stdout(std::process::Stdio::null()).spawn().expect("spawns cmd");
        let kids = WarpSqliteReader::enumerate_child_pids(std::process::id()).expect("the process table can be read");
        let _ = child.kill();
        let _ = child.wait();
        assert!(kids.contains(&child.id()), "{kids:?} should contain {}", child.id());
    }
}
