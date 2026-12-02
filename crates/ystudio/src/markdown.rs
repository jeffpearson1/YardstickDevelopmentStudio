//! Markdown as the Studio shows it: agent replies, docs, run reports and
//! plugin pages. Code blocks are coloured with the recipe editor's palette (see
//! [`crate::highlight`]) for every language syntect knows, plus PowerShell,
//! which it does not ship; code inside a sentence sits on the sentence's baseline.

use eframe::egui::{Color32, Ui};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};

use crate::highlight::palette;
use crate::theme;

/// The colour themes code blocks use, built from the editor's palette.
pub const THEME_DARK: &str = "yardstick-dark";
pub const THEME_LIGHT: &str = "yardstick-light";

/// A PowerShell grammar for syntect, which has none of its own.
pub const POWERSHELL_SYNTAX: &str = include_str!("powershell.sublime-syntax");

/// The Markdown cache, with PowerShell and the Studio's code colours added.
pub fn cache() -> CommonMarkCache {
    let mut cache = CommonMarkCache::default();
    if let Err(e) = cache.add_syntax_from_str(POWERSHELL_SYNTAX, None) {
        debug_assert!(false, "the PowerShell grammar does not load: {e}");
    }
    for (name, dark) in [(THEME_DARK, true), (THEME_LIGHT, false)] {
        if let Err(e) = cache.add_syntax_theme_from_bytes(name, tm_theme(dark).as_bytes()) {
            debug_assert!(false, "the {name} code theme does not load: {e}");
        }
    }
    cache
}

/// A viewer that uses the Studio's code colours.
pub fn viewer<'f>() -> CommonMarkViewer<'f> {
    CommonMarkViewer::new().syntax_theme_dark(THEME_DARK).syntax_theme_light(THEME_LIGHT)
}

/// Shows `text` with `viewer`, code in sentences on their baseline.
pub fn show(ui: &mut Ui, cache: &mut CommonMarkCache, viewer: CommonMarkViewer<'_>, text: &str) {
    theme::inline_code_scope(ui, |ui| {
        viewer.show(ui, cache, text);
    });
}

fn hex(c: Color32) -> String {
    format!("#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b())
}

/// A TextMate theme in the editor's colours, on the code-block background.
fn tm_theme(dark: bool) -> String {
    let p = palette(dark);
    let (background, number) = if dark { ("#2F2F2F", "#B5CEA8") } else { ("#FFFFFF", "#098658") };
    let rule = |name: &str, scope: &str, color: Color32| {
        format!(
            "<dict><key>name</key><string>{name}</string><key>scope</key><string>{scope}</string><key>settings</key><dict><key>foreground</key><string>{}</string></dict></dict>",
            hex(color)
        )
    };
    let number_rule = format!(
        "<dict><key>name</key><string>Numbers</string><key>scope</key><string>constant.numeric</string><key>settings</key><dict><key>foreground</key><string>{number}</string></dict></dict>"
    );
    let rules = [
        rule("Comments", "comment, punctuation.definition.comment", p.comment),
        rule("Strings", "string, punctuation.definition.string", p.string),
        rule("Escapes", "constant.character.escape", p.placeholder),
        rule("Keywords", "keyword, storage.modifier, keyword.operator.word", p.keyword),
        rule("Constants", "constant.language", p.keyword),
        rule("Variables", "variable, variable.other, variable.parameter, meta.interpolation", p.variable),
        rule("Keys", "entity.name.tag, meta.mapping.key, support.type.property-name, entity.name.function, support.function", p.key),
        rule("Types", "storage.type, entity.name.type, support.class", p.placeholder),
    ]
    .join("");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>name</key><string>{name}</string>
<key>settings</key><array>
<dict><key>settings</key><dict><key>background</key><string>{background}</string><key>foreground</key><string>{fg}</string><key>selection</key><string>{selection}</string></dict></dict>
{rules}{number_rule}
</array></dict></plist>"#,
        name = if dark { THEME_DARK } else { THEME_LIGHT },
        fg = hex(p.text),
        selection = if dark { "#264F78" } else { "#ADD6FF" },
    )
}

#[cfg(test)]
mod tests {
    use egui_commonmark::syntect::easy::HighlightLines;
    use egui_commonmark::syntect::parsing::SyntaxSet;

    use super::*;

    /// The colours each token of `line` gets in `language`, as (text, colour).
    fn colours(language: &str, line: &str) -> Vec<(String, String)> {
        let mut builder = SyntaxSet::load_defaults_newlines().into_builder();
        builder.add(egui_commonmark::syntect::parsing::SyntaxDefinition::load_from_str(POWERSHELL_SYNTAX, true, None).unwrap());
        let ps = builder.build();
        let theme = egui_commonmark::syntect::highlighting::ThemeSet::load_from_reader(&mut std::io::Cursor::new(tm_theme(true))).unwrap();
        let syntax = ps.find_syntax_by_token(language).unwrap_or_else(|| panic!("no syntax for {language}"));
        let mut h = HighlightLines::new(syntax, &theme);
        h.highlight_line(line, &ps)
            .unwrap()
            .into_iter()
            .filter(|(_, t)| !t.trim().is_empty())
            .map(|(s, t)| (t.trim().to_string(), format!("#{:02X}{:02X}{:02X}", s.foreground.r, s.foreground.g, s.foreground.b)))
            .collect()
    }

    #[test]
    fn powershell_is_coloured_like_the_editor() {
        let p = palette(true);
        let line = "$app = Get-Package -Name 'Notepad++' -ErrorAction SilentlyContinue # why\n";
        let c = colours("powershell", line);
        let of = |tok: &str| c.iter().find(|(t, _)| t == tok).map(|(_, col)| col.clone()).unwrap_or_else(|| panic!("{tok} not in {c:?}"));
        assert_eq!(of("$app"), hex(p.variable));
        assert_eq!(of("Get-Package"), hex(p.key));
        assert_eq!(of("-Name"), hex(p.variable));
        assert_eq!(of("Notepad++"), hex(p.string));
        assert_eq!(of("'"), hex(p.string));
        assert_eq!(of("# why"), hex(p.comment));
        for token in ["ps1", "psm1", "pwsh", "ps"] {
            assert!(colours(token, "if ($true) { return }\n").iter().any(|(t, col)| t == "if" && *col == hex(p.keyword)), "{token}");
        }
        let here = colours("powershell", "@\"\n");
        assert!(here.iter().all(|(_, col)| *col == hex(p.string)), "{here:?}");
    }

    #[test]
    fn yaml_keys_and_values_are_coloured() {
        let p = palette(true);
        let c = colours("yaml", "scopeTags: [Workstations] # pinned\n");
        assert_eq!(c[0], ("scopeTags".to_string(), hex(p.key)));
        assert!(c.iter().any(|(t, col)| t == "pinned" && *col == hex(p.comment)), "{c:?}");
        assert!(c.iter().any(|(t, col)| t == "Workstations" && *col == hex(p.string)), "{c:?}");
    }

    #[test]
    fn the_cache_has_powershell_and_both_themes() {
        // Loading failures are debug assertions inside `cache`.
        let _ = cache();
    }
}
