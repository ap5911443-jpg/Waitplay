// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The HTML pages the app hosts (settings, widget) with the page language layer built in.
//!
//! Each page says `<script src="i18n.js"></script>`, which is how it loads next to the file when it is opened in a browser (design
//! review, the page test); the app has no base URL for `with_html`, so [`localized_page`] puts the script's text in its place together
//! with the language the page starts in (the page then follows the language the app sends with every state). The settings page also
//! loads the companion (`mascot.js`) and the drawings of its Personalization pane (`personalization_preview.js`) the same way.

use waitplay_core::i18n::Lang;

/// The page language layer and its string table (`assets/i18n.js`).
pub const I18N_JS: &str = include_str!("../assets/i18n.js");

const SCRIPT_TAG: &str = "<script src=\"i18n.js\"></script>";

/// The companion (`assets/mascot.js`), the island's animated graphics (`assets/island_fx.js`, which the widget and the settings page share)
/// and the Personalization pane's drawings (`assets/personalization_preview.js`), which the pages load.
const MASCOT_JS: &str = include_str!("../assets/mascot.js");
const FX_JS: &str = include_str!("../assets/island_fx.js");
const PREVIEW_JS: &str = include_str!("../assets/personalization_preview.js");
const MASCOT_TAG: &str = "<script src=\"mascot.js\"></script>";
const FX_TAG: &str = "<script src=\"island_fx.js\"></script>";
const PREVIEW_TAG: &str = "<script src=\"personalization_preview.js\"></script>";

/// `html` with the language layer inlined and `lang` as the language the page starts in, and the scripts it loads from next to it inlined.
pub fn localized_page(html: &str, lang: Lang) -> String {
    html.replace(SCRIPT_TAG, &format!("<script>window.__WP_LANG=\"{}\";\n{}</script>", lang.code(), I18N_JS))
        .replace(MASCOT_TAG, &format!("<script>{}</script>", MASCOT_JS))
        .replace(FX_TAG, &format!("<script>{}</script>", FX_JS))
        .replace(PREVIEW_TAG, &format!("<script>{}</script>", PREVIEW_JS))
}

/// May one of the app's own pages (widget, settings, account) navigate to `url`? These pages are loaded from a string and never leave it:
/// every IPC message they can send (settings, installs, typing into a terminal, approvals) trusts the page, so a dropped `.html` file or
/// a link that replaced the page must not be able to take its place. Links that should open go through the `openUrl` message, which
/// opens the system browser.
pub fn stays_on_app_page(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    !(u.starts_with("file:") || u.starts_with("http:") || u.starts_with("https:") || u.starts_with("ftp:") || u.starts_with("javascript:") || u.starts_with("blob:") || u.starts_with("ws:") || u.starts_with("wss:"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_app_pages_do_not_navigate_away() {
        for ok in ["about:blank", "data:text/html;charset=utf-8,%3Cp%3E", "about:srcdoc"] {
            assert!(stays_on_app_page(ok), "{ok}");
        }
        for bad in ["file:///C:/Users/me/x.html", "FILE:///x", "https://evil.example/", " http://127.0.0.1:3150/", "javascript:alert(1)", "blob:null/abc", "ftp://x/"] {
            assert!(!stays_on_app_page(bad), "{bad}");
        }
    }

    use std::collections::HashSet;
    use waitplay_core::i18n;

    const SETTINGS: &str = include_str!("../assets/settings.html");
    const WIDGET: &str = include_str!("../assets/mac_widget.html");

    /// The rows of the table in `i18n.js`: one JSON array per line between `const ROWS = [` and `];`.
    fn rows() -> Vec<[String; 3]> {
        let body = I18N_JS.split("const ROWS = [").nth(1).expect("the table starts with `const ROWS = [`").split("\n  ];").next().unwrap();
        body.lines()
            .map(str::trim)
            .filter(|l| l.starts_with('['))
            .map(|l| {
                let v: Vec<String> = serde_json::from_str(l.trim_end_matches(',')).unwrap_or_else(|e| panic!("row {l}: {e}"));
                <[String; 3]>::try_from(v).unwrap_or_else(|v| panic!("a row needs English, Simplified and Traditional Chinese: {v:?}"))
            })
            .collect()
    }

    fn slots(s: &str) -> Vec<usize> {
        (0..6).filter(|i| s.contains(&format!("{{{}}}", i))).collect()
    }

    #[test]
    fn every_page_row_has_all_languages_with_the_same_placeholders() {
        let rows = rows();
        assert!(rows.len() > 300, "the table was not read: {} rows", rows.len());
        let mut seen = HashSet::new();
        for [en, hans, hant] in &rows {
            assert!(!en.is_empty() && !hans.is_empty() && !hant.is_empty(), "empty text in {en:?}");
            assert_eq!(slots(en), slots(hans), "{en}: placeholders of the Simplified text");
            assert_eq!(slots(en), slots(hant), "{en}: placeholders of the Traditional text");
            assert!(seen.insert(en.clone()), "duplicate key {en:?}");
        }
    }

    #[test]
    fn the_native_table_is_part_of_the_page_table() {
        let rows = rows();
        for (en, hans, hant) in i18n::rows() {
            let row = rows.iter().find(|r| r[0] == *en).unwrap_or_else(|| panic!("{en:?} is in i18n.rs but not in i18n.js"));
            assert_eq!((row[1].as_str(), row[2].as_str()), (*hans, *hant), "{en}: the menu and the pages must say the same");
        }
    }

    /// The keys the pages ask for by name (`T("...")`, `I18N.t("...")`): every one is in the table, so each exists in every language.
    #[test]
    fn every_key_a_page_asks_for_by_name_exists() {
        let keys: HashSet<String> = rows().into_iter().map(|r| r[0].clone()).collect();
        let mut asked = 0;
        for (name, page) in [("settings.html", SETTINGS), ("mac_widget.html", WIDGET)] {
            for start in ["T(\"", "I18N.t(\""] {
                for part in page.split(start).skip(1) {
                    // the literal ends at the first unescaped quote
                    let mut end = 0;
                    let b = part.as_bytes();
                    while end < b.len() && !(b[end] == b'"' && (end == 0 || b[end - 1] != b'\\')) {
                        end += 1;
                    }
                    let key: String = serde_json::from_str(&format!("\"{}\"", &part[..end])).unwrap();
                    assert!(keys.contains(&key), "{name} asks for {key:?}, which is not in i18n.js");
                    asked += 1;
                }
            }
        }
        assert!(asked >= 8, "the display picker asks for its words by name: found {asked}");
    }

    #[test]
    fn each_page_loads_the_language_layer_once_and_the_app_inlines_it() {
        for (name, page) in [("settings.html", SETTINGS), ("mac_widget.html", WIDGET)] {
            assert_eq!(page.matches(SCRIPT_TAG).count(), 1, "{name}");
            let out = localized_page(page, Lang::ZhHans);
            assert!(!out.contains(SCRIPT_TAG) && out.contains("window.__WP_LANG=\"zh-Hans\""), "{name}");
            assert!(out.contains("root.I18N = api"), "{name}");
        }
        assert!(!I18N_JS.to_ascii_lowercase().contains("</script"), "the inlined script must not end itself");
    }

    #[test]
    fn the_settings_page_gets_its_companion_and_drawings_inlined() {
        assert_eq!((SETTINGS.matches(MASCOT_TAG).count(), SETTINGS.matches(FX_TAG).count(), SETTINGS.matches(PREVIEW_TAG).count()), (1, 1, 1));
        let out = localized_page(SETTINGS, Lang::En);
        assert!(!out.contains("<script src="), "every script the page names is inlined");
        assert!(out.contains("const Mascot = ") && out.contains("const IslandFx = ") && out.contains("const PersonalizationPreview = "));
        assert!(out.find("const IslandFx = ") < out.find("const PersonalizationPreview = "), "the drawings use the graphics, so those load first");
        for js in [MASCOT_JS, FX_JS, PREVIEW_JS] {
            assert!(!js.to_ascii_lowercase().contains("</script"), "an inlined script must not end itself");
        }
    }

    /// The widget shows the same graphics as the pane that previews them, from the same file.
    #[test]
    fn the_widget_loads_the_island_graphics_once() {
        assert_eq!(WIDGET.matches(FX_TAG).count(), 1);
        let out = localized_page(WIDGET, Lang::En);
        assert!(!out.contains("<script src=") && out.contains("const IslandFx = "));
    }

    /// "Restore defaults" in Settings > Personalization puts back the values the page keeps in `APPEARANCE_DEFAULTS`: they are the Rust defaults.
    #[test]
    fn the_pages_appearance_defaults_are_the_rust_defaults() {
        let line = PREVIEW_JS.lines().find(|l| l.trim_start().starts_with("const APPEARANCE_DEFAULTS = ")).expect("the defaults line");
        let json = line.trim().trim_start_matches("const APPEARANCE_DEFAULTS = ").trim_end_matches(';');
        let page: serde_json::Value = serde_json::from_str(json).expect("the defaults are one JSON object");
        assert_eq!(page, serde_json::to_value(waitplay_core::island_prefs::Appearance::default()).unwrap());
    }

    #[test]
    fn the_languages_are_the_ones_open_island_ships() {
        assert!(I18N_JS.contains("const CODES = [\"en\", \"zh-Hans\", \"zh-Hant\"];"));
        for code in ["en", "zh-Hans", "zh-Hant"] {
            assert!(SETTINGS.contains(&format!("value: \"{code}\"")), "the language picker offers {code}");
        }
    }

    /// Run by hand (`cargo test -p waitplay-app untranslated -- --ignored --nocapture`): the English texts in the pages that have no row
    /// in the table. They show up in English in the other languages (per string), so this is a to-do list rather than a failure.
    #[test]
    #[ignore]
    fn untranslated_page_text_report() {
        let keys: Vec<String> = rows().into_iter().map(|r| r[0].clone()).collect();
        let covered = |lit: &str| keys.iter().any(|k| k.contains(lit.trim()));
        for (name, page) in [("settings.html", SETTINGS), ("mac_widget.html", WIDGET)] {
            let script = page.split("<script>").last().unwrap_or("");
            let mut missing: Vec<String> = Vec::new();
            for q in ['"', '\''] {
                for (i, lit) in script.split(q).enumerate() {
                    let lit = lit.trim();
                    let texty = lit.chars().next().is_some_and(|c| c.is_ascii_uppercase()) && lit.chars().filter(|c| c.is_ascii_lowercase()).count() >= 3 && !lit.contains(['{', '}', ';', '=', '<', '>']);
                    if i % 2 == 1 && texty && !covered(lit) && !missing.iter().any(|m| m == lit) {
                        missing.push(lit.to_string());
                    }
                }
            }
            println!("{name}: {} English texts without a row\n{}", missing.len(), missing.join("\n"));
        }
    }
}
