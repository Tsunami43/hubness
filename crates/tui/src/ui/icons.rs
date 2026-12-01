//! File and folder icons (Nerd Font glyphs), picked like the web app's `FileIcon`: the exact
//! name first (`package.json`, `Dockerfile`, `.gitignore`), then a compound extension
//! (`d.ts`), then the plain one; folders by name (`.git`, `.github`, `node_modules`).
//! Without Nerd Fonts (`HUBNESS_TUI_ICONS=0`) nothing is drawn.

use ratatui::style::{Color, Style};
use ratatui::text::Span;

use super::Theme;
use super::theme::icons;

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

const FILE: (&str, Color) = ("\u{f15b}", rgb(0x6d8086));

/// Glyph and color by exact (lowercased) file name.
fn by_name(name: &str) -> Option<(&'static str, Color)> {
    Some(match name {
        "cargo.toml" | "cargo.lock" | "rustfmt.toml" | "rust-toolchain" | "rust-toolchain.toml" | "clippy.toml" => {
            ("\u{e7a8}", rgb(0xdea584))
        }
        "package.json" | "package-lock.json" | ".nvmrc" | ".node-version" => ("\u{e718}", rgb(0x8cc84b)),
        ".npmrc" | ".npmignore" => ("\u{e71e}", rgb(0xe8274b)),
        "pnpm-lock.yaml" | "pnpm-workspace.yaml" | "yarn.lock" => ("\u{e71e}", rgb(0xf9ad00)),
        "tsconfig.json" | "jsconfig.json" => ("\u{e628}", rgb(0x519aba)),
        ".gitignore" | ".gitattributes" | ".gitmodules" | ".gitkeep" | ".mailmap" => ("\u{e702}", rgb(0xf54d27)),
        "dockerfile"
        | "containerfile"
        | ".dockerignore"
        | "docker-compose.yml"
        | "docker-compose.yaml"
        | "compose.yml"
        | "compose.yaml" => ("\u{f308}", rgb(0x458ee6)),
        "makefile" | "gnumakefile" | "justfile" => ("\u{e779}", rgb(0x6d8086)),
        "license" | "license.md" | "license.txt" | "licence" | "copying" => ("\u{e60a}", rgb(0xf05138)),
        "readme" | "readme.md" | "readme.txt" => ("\u{f05a}", rgb(0x42a5f5)),
        "changelog" | "changelog.md" | "history.md" => ("\u{f1da}", rgb(0x8bc34a)),
        "contributing.md" => ("\u{f0ea}", rgb(0xffca28)),
        "claude.md" | "agents.md" => ("\u{f069}", rgb(0xd97757)),
        ".env" | ".env.example" | ".env.local" | ".envrc" => ("\u{f1de}", rgb(0xfbc02d)),
        _ => return None,
    })
}

/// Glyph and color by (lowercased) extension.
fn by_ext(ext: &str) -> Option<(&'static str, Color)> {
    Some(match ext {
        "rs" => ("\u{e7a8}", rgb(0xdea584)),
        "ts" | "mts" | "cts" => ("\u{e628}", rgb(0x519aba)),
        "d.ts" => ("\u{e628}", rgb(0xd59855)),
        "tsx" | "jsx" => ("\u{e7ba}", rgb(0x20c2e3)),
        "js" | "mjs" | "cjs" => ("\u{e74e}", rgb(0xcbcb41)),
        "json" | "jsonc" | "json5" => ("\u{e60b}", rgb(0xcbcb41)),
        "md" | "mdx" | "markdown" => ("\u{e609}", rgb(0x42a5f5)),
        "toml" => ("\u{e6b2}", rgb(0x9c4221)),
        "yaml" | "yml" => ("\u{e6a8}", rgb(0xcb171e)),
        "lock" => ("\u{f023}", rgb(0xfbc02d)),
        "html" | "htm" => ("\u{e736}", rgb(0xe44d26)),
        "css" => ("\u{e749}", rgb(0x42a5f5)),
        "scss" | "sass" => ("\u{e603}", rgb(0xf55385)),
        "sh" | "bash" | "zsh" | "fish" => ("\u{f489}", rgb(0xff7043)),
        "py" | "pyi" => ("\u{e606}", rgb(0xffbc03)),
        "go" => ("\u{e627}", rgb(0x00add8)),
        "c" => ("\u{e61e}", rgb(0x599eff)),
        "h" | "hh" | "hpp" => ("\u{f0fd}", rgb(0xa074c4)),
        "cpp" | "cc" | "cxx" => ("\u{e61d}", rgb(0xf34b7d)),
        "java" => ("\u{e738}", rgb(0xcc3e44)),
        "kt" | "kts" => ("\u{e634}", rgb(0x7f52ff)),
        "rb" => ("\u{e739}", rgb(0xcc342d)),
        "php" => ("\u{e73d}", rgb(0xa074c4)),
        "lua" => ("\u{e620}", rgb(0x51a0cf)),
        "swift" => ("\u{e755}", rgb(0xe37933)),
        "sql" | "sqlite" | "db" => ("\u{e706}", rgb(0xdad8d8)),
        "xml" | "plist" => ("\u{f05c0}", rgb(0xe37933)),
        "svg" => ("\u{f0721}", rgb(0xffb13b)),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "bmp" | "avif" => ("\u{f1c5}", rgb(0xa074c4)),
        "pdf" => ("\u{f1c1}", rgb(0xb30b00)),
        "zip" | "gz" | "tgz" | "xz" | "bz2" | "zst" | "tar" | "7z" | "rar" => ("\u{f1c6}", rgb(0xeca517)),
        "txt" | "log" => ("\u{f15c}", rgb(0x89e051)),
        "pub" | "pem" | "key" | "crt" | "asc" | "gpg" => ("\u{f084}", rgb(0x26a69a)),
        "env" => ("\u{f1de}", rgb(0xfbc02d)),
        "service" | "timer" | "socket" | "conf" | "ini" | "cfg" => ("\u{e615}", rgb(0x6d8086)),
        "vim" => ("\u{e62b}", rgb(0x019833)),
        "mp4" | "mov" | "webm" | "mkv" => ("\u{f03d}", rgb(0xfd971f)),
        "mp3" | "wav" | "ogg" | "flac" => ("\u{f001}", rgb(0x00afff)),
        "woff" | "woff2" | "ttf" | "otf" => ("\u{f031}", rgb(0xececec)),
        _ => return None,
    })
}

/// Folder glyph and color by (lowercased) name; `None` means a plain folder.
fn folder(name: &str) -> Option<(&'static str, Color)> {
    Some(match name {
        ".git" => ("\u{e5fb}", rgb(0xf54d27)),
        ".github" => ("\u{e5fd}", rgb(0x8b949e)),
        "node_modules" => ("\u{e5fa}", rgb(0x8cc84b)),
        ".config" | ".vscode" | ".idea" => ("\u{e5fc}", rgb(0x6d8086)),
        _ => return None,
    })
}

/// Glyph and color of a file or folder (`open` — an expanded folder).
pub fn file_icon(name: &str, dir: bool, open: bool) -> (&'static str, Color) {
    let lower = name.to_lowercase();
    if dir {
        let plain = if open { "\u{f07c}" } else { "\u{f07b}" };
        return folder(&lower).unwrap_or((plain, Theme::get().accent));
    }
    if let Some(hit) = by_name(&lower) {
        return hit;
    }
    if lower.starts_with(".env") {
        return by_ext("env").unwrap_or(FILE);
    }
    if lower.starts_with("dockerfile") {
        return by_name("dockerfile").unwrap_or(FILE);
    }
    // compound extensions first: a.d.ts → d.ts → ts
    let mut rest = lower.as_str();
    while let Some(i) = rest.find('.') {
        rest = &rest[i + 1..];
        if let Some(hit) = by_ext(rest) {
            return hit;
        }
    }
    FILE
}

/// The icon as a span with a trailing space, or an empty span without Nerd Fonts.
pub fn file_icon_span(name: &str, dir: bool, open: bool) -> Span<'static> {
    if !icons() {
        return Span::raw("");
    }
    let (glyph, color) = file_icon(name, dir, open);
    Span::styled(format!("{glyph} "), Style::default().fg(color))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_by_name_then_compound_then_plain_extension() {
        assert_eq!(file_icon("Cargo.toml", false, false).0, "\u{e7a8}");
        assert_eq!(file_icon("CLAUDE.md", false, false).0, "\u{f069}");
        assert_eq!(file_icon("notes.md", false, false).0, "\u{e609}");
        assert_eq!(file_icon("index.d.ts", false, false), by_ext("d.ts").unwrap());
        assert_eq!(file_icon("App.test.tsx", false, false), by_ext("tsx").unwrap());
        assert_eq!(file_icon(".env.production", false, false), by_ext("env").unwrap());
        assert_eq!(file_icon("Dockerfile.dev", false, false), by_name("dockerfile").unwrap());
        assert_eq!(file_icon("unknown.zzz", false, false), FILE);
        assert_eq!(file_icon("Makefile", false, false), by_name("makefile").unwrap());
    }

    #[test]
    fn folders_by_name_and_state() {
        assert_eq!(file_icon(".github", true, false).0, "\u{e5fd}");
        assert_eq!(file_icon("src", true, false).0, "\u{f07b}");
        assert_eq!(file_icon("src", true, true).0, "\u{f07c}");
    }
}
