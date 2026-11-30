//! Syntax highlighting (syntect) and diff rendering.
//!
//! The grammars are syntect's defaults plus bat's (`two-face`: TypeScript, TSX, TOML,
//! Dockerfile…). Colors come from the TUI palette through the same scope → role rules as the
//! web app's highlighter (`apps/web/src/lib/highlight.ts`), so code follows the Omarchy theme.

use std::str::FromStr;
use std::sync::{Arc, OnceLock, RwLock};

use edtui::SyntaxHighlighter;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Color as SynColor, FontStyle, ScopeSelectors, StyleModifier, Theme as SynTheme, ThemeItem, ThemeSettings};
use syntect::parsing::{SyntaxReference, SyntaxSet};

use super::Theme;

fn syntaxes() -> &'static Arc<SyntaxSet> {
    static S: OnceLock<Arc<SyntaxSet>> = OnceLock::new();
    S.get_or_init(|| Arc::new(two_face::syntax::extra_newlines()))
}

fn syn(c: Color) -> Option<SynColor> {
    match c {
        Color::Rgb(r, g, b) => Some(SynColor { r, g, b, a: 0xff }),
        _ => None,
    }
}

/// The highlighting roles of the web app (`--syntax-*`), taken from a TUI palette.
struct Roles {
    comment: Color,
    keyword: Color,
    constant: Color,
    entity: Color,
    function: Color,
    tag: Color,
    string: Color,
}

impl Roles {
    fn of(t: &Theme) -> Self {
        Roles { comment: t.muted, keyword: t.magenta, constant: t.warn, entity: t.cyan, function: t.accent, tag: t.danger, string: t.ok }
    }
}

/// A syntect theme built from the palette (the web app's GitHub-style rules).
fn build_theme(t: &Theme) -> SynTheme {
    let r = Roles::of(t);
    let fg = t.fg;
    let (b, i) = (FontStyle::BOLD, FontStyle::ITALIC);
    let rules: &[(&str, Option<Color>, Option<FontStyle>)] = &[
        ("comment, punctuation.definition.comment, string.comment", Some(r.comment), None),
        ("constant.other.placeholder, constant.character", Some(r.keyword), None),
        (
            "constant, entity.name.constant, variable.other.constant, variable.other.enummember, variable.language, entity",
            Some(r.constant),
            None,
        ),
        ("entity.name, meta.export.default, meta.definition.variable", Some(r.entity), None),
        (
            "variable.parameter.function, meta.jsx.children, meta.block, meta.tag.attributes, meta.object.member, meta.embedded.expression",
            Some(fg),
            None,
        ),
        ("entity.name.function, meta.function-call.generic, variable.function, support.function", Some(r.function), None),
        ("entity.name.tag, support.class.component", Some(r.tag), None),
        ("keyword, storage, storage.type", Some(r.keyword), None),
        ("storage.modifier.package, storage.modifier.import, storage.type.java", Some(fg), None),
        ("string, string punctuation.section.embedded source", Some(r.string), None),
        ("support, meta.property-name, support.constant, support.variable, meta.module-reference", Some(r.constant), None),
        ("variable", Some(r.entity), None),
        ("variable.other", Some(fg), None),
        ("invalid.broken, invalid.deprecated, invalid.illegal, invalid.unimplemented, message.error", Some(t.danger), Some(i)),
        ("string variable", Some(r.constant), None),
        ("source.regexp, string.regexp", Some(r.string), None),
        ("string.regexp constant.character.escape", Some(r.tag), Some(b)),
        ("support.type.property-name.json", Some(r.tag), None),
        ("punctuation.definition.list.begin.markdown", Some(r.entity), None),
        ("markup.heading, markup.heading entity.name", Some(r.constant), Some(b)),
        ("markup.quote", Some(r.tag), None),
        ("markup.italic", None, Some(i)),
        ("markup.bold", None, Some(b)),
        ("markup.inline.raw, markup.raw.inline", Some(r.constant), None),
        ("markup.deleted, meta.diff.header.from-file, punctuation.definition.deleted", Some(t.danger), None),
        ("markup.inserted, meta.diff.header.to-file, punctuation.definition.inserted", Some(t.ok), None),
        ("markup.changed, punctuation.definition.changed", Some(r.entity), None),
        ("punctuation.section.embedded", Some(r.keyword), None),
        ("meta.diff.range", Some(r.function), Some(b)),
        ("meta.diff.header", Some(r.constant), None),
        ("constant.other.reference.link, string.other.link", Some(r.string), None),
    ];
    SynTheme {
        name: Some("hubness".into()),
        settings: ThemeSettings { foreground: syn(fg), ..ThemeSettings::default() },
        scopes: rules
            .iter()
            .filter_map(|(scope, fg, font)| {
                Some(ThemeItem {
                    scope: ScopeSelectors::from_str(scope).ok()?,
                    style: StyleModifier { foreground: fg.and_then(syn), background: None, font_style: *font },
                })
            })
            .collect(),
        ..SynTheme::default()
    }
}

/// The syntect theme of the current palette (rebuilt when the palette changes).
fn theme() -> Arc<SynTheme> {
    static T: RwLock<Option<(Theme, Arc<SynTheme>)>> = RwLock::new(None);
    let palette = Theme::get();
    if let Some((p, th)) = T.read().expect("syntax theme lock").as_ref()
        && *p == palette
    {
        return th.clone();
    }
    let th = Arc::new(build_theme(&palette));
    *T.write().expect("syntax theme lock") = Some((palette, th.clone()));
    th
}

/// Languages and file names the grammars don't list themselves.
fn alias(key: &str) -> Option<&'static str> {
    Some(match key {
        "mts" | "cts" => "ts",
        "mjs" | "cjs" => "js",
        "jsonc" | "json5" => "json",
        "hh" | "hpp" | "cxx" => "cpp",
        "kts" => "kt",
        "htm" => "html",
        "svg" | "plist" | "csproj" => "xml",
        "zsh" | "shell" | "console" => "sh",
        "lock" => "toml",
        "containerfile" => "Dockerfile",
        _ => return None,
    })
}

/// The grammar for a language name or a file path (`rs`, `typescript`, `src/a.tsx`, `Dockerfile`).
fn find_syntax(lang_or_path: &str) -> Option<&'static SyntaxReference> {
    let ss = syntaxes();
    let name = lang_or_path.rsplit('/').next().unwrap_or(lang_or_path);
    let lower = name.to_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or(&lower);
    let by = |key: &str| ss.find_syntax_by_extension(key).or_else(|| ss.find_syntax_by_token(key)).or_else(|| ss.find_syntax_by_name(key));
    by(name)
        .or_else(|| by(&lower))
        .or_else(|| (ext != lower).then(|| by(ext)).flatten())
        .or_else(|| alias(&lower).or_else(|| alias(ext)).and_then(by))
        .or_else(|| lower.starts_with(".env").then(|| by("env")).flatten())
        .or_else(|| lower.starts_with("dockerfile").then(|| by("Dockerfile")).flatten())
}

/// Highlight `code` by a language name or file path (`rs`, `ts`, `rust`, `README.md`…).
pub fn highlight(code: &str, lang_or_path: &str) -> Vec<Line<'static>> {
    let Some(syntax) = find_syntax(lang_or_path) else { return code.lines().map(|l| Line::raw(l.to_string())).collect() };
    let ss = syntaxes();
    let theme = theme();
    let mut h = HighlightLines::new(syntax, &theme);
    code.lines()
        .map(|line| {
            let with_nl = format!("{line}\n");
            match h.highlight_line(&with_nl, ss) {
                Ok(regions) => Line::from(
                    regions
                        .into_iter()
                        .map(|(st, text)| {
                            let mut s = Style::default().fg(Color::Rgb(st.foreground.r, st.foreground.g, st.foreground.b));
                            if st.font_style.contains(FontStyle::BOLD) {
                                s = s.add_modifier(Modifier::BOLD);
                            }
                            if st.font_style.contains(FontStyle::ITALIC) {
                                s = s.add_modifier(Modifier::ITALIC);
                            }
                            Span::styled(text.trim_end_matches('\n').to_string(), s)
                        })
                        .collect::<Vec<_>>(),
                ),
                Err(_) => Line::raw(line.to_string()),
            }
        })
        .collect()
}

/// The editor's (edtui) highlighter for a file: the same grammars and colors as the viewer.
pub fn editor_highlighter(path: &str) -> Option<SyntaxHighlighter> {
    let syntax = find_syntax(path)?;
    Some(SyntaxHighlighter::with_sets((*theme()).clone(), edtui::THEME_SET.clone(), syntax.clone(), syntaxes().clone()))
}

/// A unified diff with added/removed/hunk lines colored.
pub fn diff(text: &str) -> Vec<Line<'static>> {
    let t = Theme::get();
    text.lines()
        .map(|l| {
            let style = if l.starts_with("+++") || l.starts_with("---") || l.starts_with("diff ") || l.starts_with("index ") {
                t.bold()
            } else if l.starts_with('+') {
                Style::default().fg(t.ok)
            } else if l.starts_with('-') {
                Style::default().fg(t.danger)
            } else if l.starts_with("@@") {
                Style::default().fg(t.info)
            } else {
                Style::default()
            };
            Line::styled(l.to_string(), style)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors(lines: &[Line]) -> std::collections::HashSet<Option<Color>> {
        lines.iter().flat_map(|l| l.spans.iter().map(|s| s.style.fg)).collect()
    }

    #[test]
    fn finds_grammars_beyond_syntect_defaults() {
        for path in ["src/a.ts", "App.tsx", "Cargo.toml", "Dockerfile", "x.mts", "pnpm-lock.yaml", ".env.example", "a.rs", "rust"] {
            assert!(find_syntax(path).is_some(), "{path}");
        }
        assert!(find_syntax("notes.zzz").is_none());
    }

    #[test]
    fn highlights_typescript_in_several_colors() {
        let lines = highlight("// hi\nexport const a: string = 'x';\nfunction f() { return 1; }\n", "a.ts");
        assert_eq!(lines.len(), 3);
        assert!(colors(&lines).len() >= 4, "{:?}", colors(&lines));
        let comment = lines[0].spans.iter().find(|s| s.content.contains("hi")).expect("comment span");
        assert_eq!(comment.style.fg, Some(Theme::get().muted));
    }

    #[test]
    fn editor_gets_a_highlighter() {
        assert!(editor_highlighter("a.tsx").is_some());
        assert!(editor_highlighter("blob.zzz").is_none());
    }
}
