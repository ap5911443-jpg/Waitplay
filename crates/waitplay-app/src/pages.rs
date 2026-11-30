// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The HTML pages the app hosts (settings, widget) with the page language layer built in.
//!
//! Each page says `<script src="i18n.js"></script>`, which is how it loads next to the file when it is opened in a browser (design
//! review, the page test); the app has no base URL for `with_html`, so [`localized_page`] puts the script's text in its place together
//! with the language the page starts in (the page then follows the language the app sends with every state).

use waitplay_core::i18n::Lang;

/// The page language layer and its string table (`assets/i18n.js`).
pub const I18N_JS: &str = include_str!("../assets/i18n.js");

const SCRIPT_TAG: &str = "<script src=\"i18n.js\"></script>";

/// `html` with the language layer inlined and `lang` as the language the page starts in.
pub fn localized_page(html: &str, lang: Lang) -> String {
    html.replace(SCRIPT_TAG, &format!("<script>window.__WP_LANG=\"{}\";\n{}</script>", lang.code(), I18N_JS))
}

#[cfg(test)]
mod tests {
    use super::*;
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
