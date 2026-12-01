//! Texts of the hub tools' cards and answers — a port of `hub-text.ts`: one-line summaries that
//! say when they are cut, the diff of a file about to be rewritten, and addresses without what
//! may be a secret.

use hubness_core::HubActionDetail;

/// The longest text a card shows in full (UTF-16 units, as the TS server counts); a longer one
/// is refused, never approved unseen.
pub(super) const MAX_CARD_TEXT: usize = 100_000;
/// The longest one-line summary on a card.
pub(super) const LINE_MAX: usize = 300;

/// The length the TS server sees (`string.length`).
pub(super) fn utf16_len(t: &str) -> usize {
    t.encode_utf16().count()
}

/// Newlines (and the blanks around them) become one space.
pub(super) fn one_line(t: &str) -> String {
    t.split('\n').map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

/// One line of at most `n` characters; a cut one says how much of it is shown.
pub(super) fn cut_note(t: &str, n: usize) -> String {
    let one = one_line(t);
    let count = one.chars().count();
    if count == 0 {
        "(empty)".into()
    } else if count > n {
        format!("{}… ({n} of {count} characters)", one.chars().take(n).collect::<String>())
    } else {
        one
    }
}

/// Does the one-line summary leave something out (cut, or several lines folded into one)?
pub(super) fn needs_detail(t: &str) -> bool {
    one_line(t).chars().count() > LINE_MAX || t.trim().contains('\n')
}

/// A text of a change on its card: one line (a cut one says how much of it is shown), and the
/// whole text in `details` when the line leaves something out.
pub(super) fn text_line(label: &str, text: &str, details: &mut Vec<HubActionDetail>) -> String {
    if needs_detail(text) {
        details.push(HubActionDetail { label: label.into(), text: text.into(), diff: None });
    }
    let below = if one_line(text).chars().count() > LINE_MAX { ", the whole text is below" } else { "" };
    format!("{label}: {}{below}", cut_note(text, LINE_MAX))
}

pub(super) fn details_or_none(details: Vec<HubActionDetail>) -> Option<Vec<HubActionDetail>> {
    if details.is_empty() { None } else { Some(details) }
}

/// An address without what may be a secret: the user and password before the host and the
/// query are left out (`https://host/path?…`). Anything that is not `scheme://…` is given as
/// it is.
pub(super) fn mask_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_string() };
    let mut chars = scheme.chars();
    let scheme_ok =
        chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
    if !scheme_ok {
        return url.to_string();
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let tail = tail.split_once('#').map_or(tail, |(t, _)| t);
    let (path, query) = match tail.split_once('?') {
        Some((p, _)) => (p, "?…"),
        None => (tail, ""),
    };
    format!("{scheme}://{host}{path}{query}")
}

/// The lines of a text; the newline at its end starts no line.
fn lines_of(t: &str) -> Vec<&str> {
    if t.is_empty() {
        return vec![];
    }
    let mut l: Vec<&str> = t.split('\n').collect();
    if l.last() == Some(&"") {
        l.pop();
    }
    l
}

/// Up to this many cells the changed middle is compared line by line; a larger one is shown as
/// removed, then added.
const DIFF_CELLS: usize = 250_000;
const CONTEXT: usize = 3;

/// What changes between two texts, line by line: `-` a line that goes, `+` a line that comes,
/// a space for one that stays (three around each change; `@@ N unchanged lines @@` for the
/// rest). Empty when nothing changes.
pub(super) fn line_diff(before: &str, after: &str) -> String {
    let (a, b) = (lines_of(before), lines_of(after));
    let mut head = 0;
    while head < a.len() && head < b.len() && a[head] == b[head] {
        head += 1;
    }
    let mut tail = 0;
    while tail < a.len() - head && tail < b.len() - head && a[a.len() - 1 - tail] == b[b.len() - 1 - tail] {
        tail += 1;
    }
    let x = &a[head..a.len() - tail];
    let y = &b[head..b.len() - tail];
    if x.is_empty() && y.is_empty() {
        return String::new();
    }

    let mut ops: Vec<(char, &str)> = a[..head].iter().map(|l| (' ', *l)).collect();
    let (n, m) = (x.len(), y.len());
    if n.saturating_mul(m) <= DIFF_CELLS {
        // the longest common subsequence, from the end: lcs[i * (m + 1) + j] of x[i..] and y[j..]
        let w = m + 1;
        let mut lcs = vec![0u32; (n + 1) * w];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[i * w + j] = if x[i] == y[j] { lcs[(i + 1) * w + j + 1] + 1 } else { lcs[(i + 1) * w + j].max(lcs[i * w + j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            if x[i] == y[j] {
                ops.push((' ', x[i]));
                i += 1;
                j += 1;
            } else if lcs[(i + 1) * w + j] >= lcs[i * w + j + 1] {
                ops.push(('-', x[i]));
                i += 1;
            } else {
                ops.push(('+', y[j]));
                j += 1;
            }
        }
        ops.extend(x[i..].iter().map(|l| ('-', *l)));
        ops.extend(y[j..].iter().map(|l| ('+', *l)));
    } else {
        ops.extend(x.iter().map(|l| ('-', *l)));
        ops.extend(y.iter().map(|l| ('+', *l)));
    }
    ops.extend(a[a.len() - tail..].iter().map(|l| (' ', *l)));

    // every change with its context; the unchanged runs between are counted, not shown
    let mut keep = vec![false; ops.len()];
    for (k, (kind, _)) in ops.iter().enumerate() {
        if *kind != ' ' {
            for slot in &mut keep[k.saturating_sub(CONTEXT)..=(k + CONTEXT).min(ops.len() - 1)] {
                *slot = true;
            }
        }
    }
    let mut out: Vec<String> = vec![];
    let mut skipped = 0usize;
    let flush = |skipped: &mut usize, out: &mut Vec<String>| {
        if *skipped > 0 {
            out.push(format!("@@ {skipped} unchanged {} @@", if *skipped == 1 { "line" } else { "lines" }));
        }
        *skipped = 0;
    };
    for (k, (kind, text)) in ops.iter().enumerate() {
        if !keep[k] {
            skipped += 1;
            continue;
        }
        flush(&mut skipped, &mut out);
        out.push(format!("{kind}{text}"));
    }
    flush(&mut skipped, &mut out);
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_joins_lines() {
        assert_eq!(one_line("a\n  b \n\n c"), "a b c");
        assert_eq!(one_line("  x  "), "x");
    }

    #[test]
    fn a_cut_line_says_how_much_of_it_is_shown_and_the_whole_text_goes_along() {
        assert_eq!(cut_note("  a\n\n  b \n c  ", 300), "a b c");
        assert_eq!(cut_note("", 300), "(empty)");
        assert_eq!(cut_note("абвгд", 3), "абв… (3 of 5 characters)");
        assert_eq!(cut_note("😀😀😀", 2), "😀😀… (2 of 3 characters)");
        assert!(
            !needs_detail("one line")
                && needs_detail("two\nlines")
                && needs_detail(&"x".repeat(301))
                && !needs_detail("ends with a newline\n")
        );
        let mut details = vec![];
        assert_eq!(text_line("Note", "short", &mut details), "Note: short");
        assert_eq!(
            text_line("Note", &"x".repeat(400), &mut details),
            format!("Note: {}… (300 of 400 characters), the whole text is below", "x".repeat(300))
        );
        assert_eq!(text_line("Note", "a\nb", &mut details), "Note: a b");
        assert_eq!(details.iter().map(|d| d.text.len()).collect::<Vec<_>>(), [400, 3]);
    }

    #[test]
    fn an_address_is_shown_without_its_user_password_and_query() {
        for (url, shown) in [
            ("https://user:pass@host.example:8443/a/b?token=1&x=2#frag", "https://host.example:8443/a/b?…"),
            ("https://host.example/a", "https://host.example/a"),
            ("https://a@b@host.example", "https://host.example"),
            ("ssh://git@host.example/team/app.git", "ssh://host.example/team/app.git"),
            ("https://host.example?k=v", "https://host.example?…"),
            ("https://host.example/p/@x?k=v", "https://host.example/p/@x?…"),
            ("git@host.example:team/app.git", "git@host.example:team/app.git"),
            ("", ""),
        ] {
            assert_eq!(mask_url(url), shown, "{url}");
        }
    }

    #[test]
    fn the_diff_of_a_file_about_to_be_rewritten() {
        assert_eq!(line_diff("a\nb\n", "a\nb\n"), "");
        assert_eq!(line_diff("", ""), "");
        assert_eq!(line_diff("", "a\nb\n"), "+a\n+b");
        assert_eq!(line_diff("a\nb", ""), "-a\n-b");
        assert_eq!(line_diff("a\nb\nc\n", "a\nB\nc\n"), " a\n-b\n+B\n c");
        assert_eq!(line_diff("a\n", "a"), "");
        let many: Vec<String> = (0..20).map(|i| format!("l{i}")).collect();
        let mut edited = many.clone();
        edited[2] = "two".into();
        edited.remove(15);
        edited.push("end".into());
        assert_eq!(
            line_diff(&many.join("\n"), &edited.join("\n")),
            [
                " l0",
                " l1",
                "-l2",
                "+two",
                " l3",
                " l4",
                " l5",
                "@@ 6 unchanged lines @@",
                " l12",
                " l13",
                " l14",
                "-l15",
                " l16",
                " l17",
                " l18",
                " l19",
                "+end"
            ]
            .join("\n")
        );
        assert_eq!(line_diff("x\ny", "y\nx"), "-x\n y\n+x");
        // a middle too large to compare line by line: removed, then added
        let big: Vec<String> = (0..600).map(|i| format!("a{i}")).collect();
        let other: Vec<String> = (0..600).map(|i| format!("b{i}")).collect();
        let d = line_diff(&format!("top\n{}\nbottom", big.join("\n")), &format!("top\n{}\nbottom", other.join("\n")));
        let d: Vec<&str> = d.split('\n').collect();
        assert_eq!((d.len(), d[0], d[1], d[600], d[601], d[1200], d[1201]), (1202, " top", "-a0", "-a599", "+b0", "+b599", " bottom"));
    }
}
