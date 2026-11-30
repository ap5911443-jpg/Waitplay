// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Languages and the strings the native side shows (tray menu, window titles).
//!
//! Open Island ships English, Simplified Chinese (`zh-Hans`) and Traditional Chinese (`zh-Hant`) and lets the user pick one or follow
//! the system (`LanguageManager.AppLanguage`); this is the same set and the same resolution rule. The pages (settings and widget)
//! carry their own tables in `crates/waitplay-app/assets/i18n.js`; this file holds only what Rust itself puts on screen.
//!
//! A string is looked up by its English text, so a missing translation falls back to English per string, and text with a variable
//! part is a template: `{0}`, `{1}` stand for the parts. [`localize`] also turns an already formatted English sentence (what the
//! status code produces: "Claude Code is working") back into its template, so the code that builds the sentence stays in English
//! and its tests stay readable.

use crate::settings::Language;

/// A concrete language: what [`Language::System`] resolves to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Lang {
    #[default]
    En,
    ZhHans,
    ZhHant,
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::ZhHans => "zh-Hans",
            Lang::ZhHant => "zh-Hant",
        }
    }
}

/// The language for a system language tag (`zh-Hant-TW`, `zh_CN`, `en-US`, ...): Open Island's `AppLanguage.resolvedCode`, which sends
/// Traditional-script and Taiwan / Hong Kong / Macao Chinese to `zh-Hant`, every other Chinese to `zh-Hans`, everything else to English.
/// Tags are compared without regard to case and `_` counts as `-` (Windows and POSIX write them differently from macOS).
pub fn from_system_tag(tag: &str) -> Lang {
    let t = tag.trim().replace('_', "-").to_ascii_lowercase();
    if ["zh-hant", "zh-tw", "zh-hk", "zh-mo"].iter().any(|p| t.starts_with(p)) {
        Lang::ZhHant
    } else if t.starts_with("zh") {
        Lang::ZhHans
    } else {
        Lang::En
    }
}

/// The language to show for the user's setting; `system_tag` is the operating system's preferred language.
pub fn resolve(setting: Language, system_tag: &str) -> Lang {
    match setting {
        Language::System => from_system_tag(system_tag),
        Language::En => Lang::En,
        Language::ZhHans => Lang::ZhHans,
        Language::ZhHant => Lang::ZhHant,
    }
}

/// (English, Simplified Chinese, Traditional Chinese). The English text is the key. Every row has all three, so a missing translation
/// cannot compile; the tests check the placeholders match.
const TABLE: &[(&str, &str, &str)] = &[
    // the menu
    ("Disable Automation", "关闭自动化", "關閉自動化"),
    ("Enable Automation", "开启自动化", "開啟自動化"),
    ("AI Agents", "AI 代理", "AI 代理"),
    ("No agents detected", "未检测到代理", "未偵測到代理"),
    ("{0} \u{2014} working", "{0} \u{2014} 工作中", "{0} \u{2014} 工作中"),
    ("{0} \u{2014} needs you", "{0} \u{2014} 需要你", "{0} \u{2014} 需要你"),
    ("Open {0} Now", "立即打开 {0}", "立即開啟 {0}"),
    ("Entertainment: {0}", "娱乐：{0}", "娛樂：{0}"),
    ("Show Floating Widget", "显示悬浮窗", "顯示浮動視窗"),
    ("Account\u{2026}", "账户\u{2026}", "帳號\u{2026}"),
    ("Settings\u{2026}", "设置\u{2026}", "設定\u{2026}"),
    ("Quit Vibe Play", "退出 Vibe Play", "結束 Vibe Play"),
    // what the status line says (the same sentences the widget shows)
    ("Paused", "已暂停", "已暫停"),
    ("Automation is off", "自动化已关闭", "自動化已關閉"),
    ("Needs attention", "需要处理", "需要處理"),
    ("Local bridge is not running", "本地桥接未运行", "本機橋接未執行"),
    ("Idle", "空闲", "閒置"),
    ("Waiting for an agent", "等待代理", "等待代理"),
    ("{0} agents working", "{0} 个代理正在工作", "{0} 個代理正在工作"),
    ("{0} is working", "{0} 正在工作", "{0} 正在工作"),
    ("{0} needs you", "{0} 需要你", "{0} 需要你"),
    ("Entertainment open", "娱乐已打开", "娛樂已開啟"),
    ("{0} and {1}", "{0} 和 {1}", "{0} 和 {1}"),
    ("{0} and {1} more", "{0} 和另外 {1} 个", "{0} 和另外 {1} 個"),
    ("Sign in to continue", "登录后继续", "登入後繼續"),
    ("Open Vibe Play and sign in", "打开 Vibe Play 并登录", "開啟 Vibe Play 並登入"),
    // windows
    ("Vibe Play Settings", "Vibe Play 设置", "Vibe Play 設定"),
];

fn column(lang: Lang, row: &(&'static str, &'static str, &'static str)) -> &'static str {
    match lang {
        Lang::En => row.0,
        Lang::ZhHans => row.1,
        Lang::ZhHant => row.2,
    }
}

/// `{0}`, `{1}`, ... in `template` replaced by `args`; a placeholder without an argument is left as it is.
fn fill(template: &str, args: &[&str]) -> String {
    let mut out = template.to_string();
    for (i, a) in args.iter().enumerate() {
        out = out.replace(&format!("{{{}}}", i), a);
    }
    out
}

/// The translation of an English string or template with `args` filled in; the English text (filled in) when there is none.
pub fn tr(lang: Lang, key: &str, args: &[&str]) -> String {
    let found = TABLE.iter().find(|r| r.0 == key).map(|r| column(lang, r)).unwrap_or(key);
    fill(found, args)
}

/// The literal parts of a template around its `{n}` placeholders, and how many placeholders there are; `None` for text without any.
fn split_template(template: &str) -> Option<(Vec<&str>, usize)> {
    let mut parts = Vec::new();
    let (mut rest, mut count) = (template, 0usize);
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else { break };
        let name = &rest[open + 1..open + close];
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_digit()) {
            break;
        }
        parts.push(&rest[..open]);
        rest = &rest[open + close + 1..];
        count += 1;
    }
    parts.push(rest);
    (count > 0).then_some((parts, count))
}

/// The parts of `text` that fill the placeholders of a template whose literal parts are `lits`; each part is non-empty.
fn match_parts<'a>(lits: &[&str], text: &'a str) -> Option<Vec<&'a str>> {
    let (first, last) = (lits[0], lits[lits.len() - 1]);
    if !text.starts_with(first) || text.len() < first.len() + last.len() || !text.ends_with(last) {
        return None;
    }
    let mut body = &text[first.len()..text.len() - last.len()];
    let mut out = Vec::new();
    for lit in &lits[1..lits.len() - 1] {
        let at = if lit.is_empty() { return None } else { body.find(lit)? };
        out.push(&body[..at]);
        body = &body[at + lit.len()..];
    }
    out.push(body);
    out.iter().all(|p| !p.is_empty()).then_some(out)
}

/// An English sentence the code already built, in `lang`: an exact table entry, else the template it was made from (the parts are
/// localized too, so "A and B is working" keeps working with names), else each side of a " \u{b7} " join, else the text as it is.
pub fn localize(lang: Lang, text: &str) -> String {
    if lang == Lang::En || text.is_empty() {
        return text.to_string();
    }
    if let Some(row) = TABLE.iter().find(|r| r.0 == text) {
        return column(lang, row).to_string();
    }
    if text.contains(" \u{b7} ") {
        return text.split(" \u{b7} ").map(|p| localize(lang, p)).collect::<Vec<_>>().join(" \u{b7} ");
    }
    // the template with the most literal text wins: "{0} and {1} more" before "{0} and {1}"
    let mut best: Option<(usize, &(&str, &str, &str), Vec<&str>)> = None;
    for row in TABLE {
        let Some((lits, _)) = split_template(row.0) else { continue };
        if let Some(parts) = match_parts(&lits, text) {
            let weight: usize = lits.iter().map(|l| l.len()).sum();
            if best.as_ref().map_or(true, |b| weight > b.0) {
                best = Some((weight, row, parts));
            }
        }
    }
    match best {
        Some((_, row, parts)) => {
            let local: Vec<String> = parts.iter().map(|p| localize(lang, p)).collect();
            fill(column(lang, row), &local.iter().map(String::as_str).collect::<Vec<_>>())
        }
        None => text.to_string(),
    }
}

/// The rows of the native table: (English, Simplified, Traditional). The page table (`crates/waitplay-app/assets/i18n.js`) holds every
/// one of them with the same texts, so the tray menu and the pages never disagree; a test in the app crate checks that.
pub fn rows() -> &'static [(&'static str, &'static str, &'static str)] {
    TABLE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_language_resolves_like_open_island() {
        // Open Island's AppLanguage.resolvedCode: Traditional script, Taiwan, Hong Kong and Macao -> zh-Hant; other Chinese -> zh-Hans
        for tag in ["zh-Hant", "zh-Hant-TW", "zh-TW", "zh-HK", "zh-MO", "zh-Hant-HK"] {
            assert_eq!(from_system_tag(tag), Lang::ZhHant, "{tag}");
        }
        for tag in ["zh", "zh-Hans", "zh-Hans-CN", "zh-CN", "zh-SG"] {
            assert_eq!(from_system_tag(tag), Lang::ZhHans, "{tag}");
        }
        for tag in ["en", "en-US", "de-DE", "ja-JP", "", "x"] {
            assert_eq!(from_system_tag(tag), Lang::En, "{tag}");
        }
        // Windows and POSIX spell it differently
        assert_eq!(from_system_tag("ZH-tw"), Lang::ZhHant);
        assert_eq!(from_system_tag("zh_TW"), Lang::ZhHant);
        assert_eq!(from_system_tag("zh_CN.UTF-8"), Lang::ZhHans);
        assert_eq!(from_system_tag("zhuang"), Lang::ZhHans, "a plain prefix test, as Open Island's hasPrefix(\"zh\")");
    }

    #[test]
    fn an_explicit_language_ignores_the_system() {
        assert_eq!(resolve(Language::En, "zh-CN"), Lang::En);
        assert_eq!(resolve(Language::ZhHans, "en-US"), Lang::ZhHans);
        assert_eq!(resolve(Language::ZhHant, "en-US"), Lang::ZhHant);
        assert_eq!(resolve(Language::System, "zh-TW"), Lang::ZhHant);
        assert_eq!(Lang::ZhHant.code(), "zh-Hant");
    }

    #[test]
    fn every_row_has_all_three_texts_with_the_same_placeholders() {
        let slots = |s: &str| (0..4).filter(|i| s.contains(&format!("{{{}}}", i))).collect::<Vec<_>>();
        for (en, hans, hant) in TABLE {
            assert!(!hans.is_empty() && !hant.is_empty() && hans != en && hant != en || en.starts_with("Vibe") || en.contains("Account"), "{en}");
            assert_eq!(slots(en), slots(hans), "{en}: placeholders of the Simplified text");
            assert_eq!(slots(en), slots(hant), "{en}: placeholders of the Traditional text");
        }
        let mut keys: Vec<&str> = TABLE.iter().map(|r| r.0).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), TABLE.len(), "no duplicate key");
    }

    #[test]
    fn a_missing_translation_falls_back_to_english() {
        assert_eq!(tr(Lang::ZhHans, "Settings\u{2026}", &[]), "设置\u{2026}");
        assert_eq!(tr(Lang::ZhHant, "Open {0} Now", &["YouTube"]), "立即開啟 YouTube");
        assert_eq!(tr(Lang::ZhHans, "Something new {0}", &["x"]), "Something new x");
        assert_eq!(tr(Lang::En, "Open {0} Now", &["X"]), "Open X Now");
        assert_eq!(tr(Lang::ZhHans, "Unknown", &[]), "Unknown");
    }

    #[test]
    fn a_built_sentence_is_translated_through_its_template() {
        assert_eq!(localize(Lang::ZhHans, "Claude Code is working"), "Claude Code 正在工作");
        assert_eq!(localize(Lang::ZhHant, "3 agents working"), "3 個代理正在工作");
        assert_eq!(localize(Lang::ZhHans, "Idle"), "空闲");
        // the parts are translated as well, and the longer template wins over the shorter one
        assert_eq!(localize(Lang::ZhHans, "Claude Code and 2 more"), "Claude Code 和另外 2 个");
        assert_eq!(localize(Lang::ZhHans, "Claude Code and Codex needs you"), "Claude Code 和 Codex 需要你");
        // the status line joins the detail and the platform with a middle dot
        assert_eq!(localize(Lang::ZhHans, "Claude Code \u{b7} Instagram"), "Claude Code \u{b7} Instagram");
        assert_eq!(localize(Lang::ZhHant, "Waiting for an agent \u{b7} X"), "等待代理 \u{b7} X");
        // English and unknown text are untouched, and an empty placeholder never matches
        assert_eq!(localize(Lang::En, "Claude Code is working"), "Claude Code is working");
        assert_eq!(localize(Lang::ZhHans, "Free text from an agent"), "Free text from an agent");
        assert_eq!(localize(Lang::ZhHans, " is working"), " is working");
        assert_eq!(localize(Lang::ZhHans, ""), "");
    }

    #[test]
    fn what_the_menu_and_the_status_code_produce_is_in_the_table() {
        // the strings of crates/waitplay-app/src/mac/menu_model.rs and status.rs that reach the screen
        for text in [
            "Disable Automation",
            "Enable Automation",
            "AI Agents",
            "No agents detected",
            "Show Floating Widget",
            "Account\u{2026}",
            "Settings\u{2026}",
            "Quit Vibe Play",
            "Paused",
            "Automation is off",
            "Needs attention",
            "Local bridge is not running",
            "Idle",
            "Waiting for an agent",
            "Entertainment open",
            "Claude Code \u{2014} working",
            "Codex \u{2014} needs you",
            "Entertainment: YouTube",
            "Open Instagram Now",
            "2 agents working",
            "Codex needs you",
        ] {
            assert_ne!(localize(Lang::ZhHans, text), text, "{text}");
            assert_ne!(localize(Lang::ZhHant, text), text, "{text}");
        }
    }
}
