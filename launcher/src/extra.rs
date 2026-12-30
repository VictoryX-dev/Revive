//! The "Extra variables" editor's text (added to a run last, as a line of a launch script): one `NAME=value` per line.
//!
//! Only the lines that are on reach the plan, as `UserSettings::extra_env`; the text itself
//! is kept so that lines switched off with `#` survive. Forgiving about what gets pasted:
//! `set NAME=value`, `export NAME=value`, `$env:NAME = "value"` and play.ps1's
//! `@{NAME='value'; ...}` all read as `NAME=value`.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Blank,
    /// A `#` comment that is not a switched-off variable.
    Note,
    /// `on: false` for a variable switched off with `#`.
    Var {
        name: String,
        value: String,
        on: bool,
    },
    /// Not understood, and why.
    Bad(&'static str),
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix))
        .then(|| &s[prefix.len()..])
}

fn unquote(s: &str) -> &str {
    let s = s.trim();
    for q in ['"', '\''] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            return &s[1..s.len() - 1];
        }
    }
    s
}

pub fn parse_line(raw: &str) -> Line {
    let t = raw.trim();
    if t.is_empty() {
        return Line::Blank;
    }
    let (on, mut body) = match t.strip_prefix('#') {
        Some(rest) => (false, rest.trim()),
        None => (true, t),
    };
    for p in ["set ", "export ", "$env:"] {
        if let Some(rest) = strip_prefix_ci(body, p) {
            body = rest.trim_start();
            break;
        }
    }
    // cmd's `set "NAME=value"`.
    let body = unquote(body);
    let bad = |why| if on { Line::Bad(why) } else { Line::Note };
    let Some((k, v)) = body.split_once('=') else {
        return bad("no '=': not a NAME=value line");
    };
    let name = k.trim();
    if name.is_empty() {
        return bad("no name before '='");
    }
    if name.chars().any(char::is_whitespace) {
        return bad("the name has a space in it");
    }
    Line::Var {
        name: name.to_owned(),
        value: unquote(v).to_owned(),
        on,
    }
}

/// Every line, in order (index = line number - 1).
pub fn parse(text: &str) -> Vec<Line> {
    text.lines().map(parse_line).collect()
}

/// The variables that are on; a later line wins over an earlier one with the same name.
pub fn active(text: &str) -> BTreeMap<String, String> {
    parse(text)
        .into_iter()
        .filter_map(|l| match l {
            Line::Var { name, value, on: true } => Some((name, value)),
            _ => None,
        })
        .collect()
}

pub fn from_map(map: &BTreeMap<String, String>) -> String {
    map.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// play.ps1's `@{A='1'; B='2'}` spread out to one line each; other lines as they are.
pub fn spread_tables(text: &str) -> String {
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        match t.find("@{") {
            Some(i) => {
                let inner = &t[i + 2..];
                let inner = inner.rfind('}').map_or(inner, |j| &inner[..j]);
                out.extend(
                    inner
                        .split(';')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                );
            }
            None => out.push(line.to_owned()),
        }
    }
    out.join("\n")
}

/// Whether [`spread_tables`] would change `text`: a whole `@{...}` table is on a line.
pub fn has_table(text: &str) -> bool {
    text.lines().any(|l| l.contains("@{") && l.contains('}'))
}

/// Where the play.ps1 table of `line` lies in it, as [`spread_tables`] reads it: from its
/// `@{` to its last `}`, or to the line's end where it is not closed.
fn table_span(line: &str) -> Option<(usize, usize)> {
    let from = line.find("@{")?;
    let to = line[from + 2..].rfind('}').map_or(line.len(), |j| from + 2 + j + 1);
    Some((from, to))
}

/// The part of `new` that an edit of `old` put in, as a range of `new`'s bytes.
///
/// An edit is one insertion (a paste, a keystroke), with or without a selection it took the
/// place of, so the texts agree before it and after it. What they share counts as the old
/// text's: from the start as far as it goes, then from the end.
///
/// With nothing selected, a piece that begins like the rest of the line it went in front of
/// fits a few characters further on as well, in the middle of that line (`REVIVE_X=1` and a
/// line break in front of `REVIVE_A=1` reads as `X=1`, the break and `REVIVE_` put in
/// after `REVIVE_`). Found in the middle of a line, it is read as far back in that line as
/// it fits: at the line's start where it can, which cuts no line of the old text in two.
fn put_in(old: &str, new: &str) -> (usize, usize) {
    let mut head = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(head) {
        head -= 1;
    }
    let (old_rest, new_rest) = (&old[head..], &new[head..]);
    let mut tail = old_rest
        .bytes()
        .rev()
        .zip(new_rest.bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while !old_rest.is_char_boundary(old_rest.len() - tail) {
        tail -= 1;
    }
    let mut to = new.len() - tail;
    let in_a_line = old[head..].chars().next().is_some_and(|c| c != '\n' && c != '\r');
    if head + tail == old.len() && in_a_line {
        let line = old[..head].rfind('\n').map_or(0, |i| i + 1);
        // As far back as the piece ends like the line before it.
        let (before, piece) = (&old.as_bytes()[line..head], &new.as_bytes()[head..to]);
        let mut back = before
            .iter()
            .rev()
            .zip(piece.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        while !old.is_char_boundary(head - back) {
            back -= 1;
        }
        head -= back;
        to -= back;
    }
    (head, to)
}

/// The editor's text after an edit from `old` to `new`.
///
/// A play.ps1 table is spread out, as [`spread_tables`] does it. Where the table came in
/// whole with the edit (a paste), a variable or a note its line held before the edit stays,
/// on a line above the table's variables: what was pasted is what the plan reads. (The whole
/// new text went through `spread_tables`, which keeps of a table's line only the table: a
/// table pasted at the end of a variable's line took that variable with it, without a
/// word.) Everything else is the text as it was typed or pasted.
pub fn after_edit(old: &str, new: &str) -> String {
    // Whether a part of a line is worth a line of its own: a variable, on or off, or a
    // note with words in it. (Not `-More ` typed in front of the table, nor a few
    // characters the clipboard happens to share with the text it took the place of.)
    let says_something = |part: &str| match parse_line(part) {
        Line::Var { .. } => true,
        Line::Note => !part.trim().trim_start_matches('#').trim().is_empty(),
        Line::Blank | Line::Bad(_) => false,
    };
    if !has_table(new) {
        return new.to_owned();
    }
    let (from, to) = put_in(old, new);
    // Whether the edit took nothing out (no selection under the paste).
    let added_only = to - from + old.len() == new.len();
    let mut out = Vec::new();
    let mut start = 0;
    for piece in new.split_inclusive('\n') {
        // The line as `str::lines` gives it, and where it lies in `new`.
        let line = match piece.strip_suffix('\n') {
            Some(l) => l.strip_suffix('\r').unwrap_or(l),
            None => piece,
        };
        let (ls, le) = (start, start + line.len());
        start += piece.len();
        let Some((a, b)) = table_span(line) else {
            out.push(line.to_owned());
            continue;
        };
        // The old text's part of the line, in front of the piece and after it. A table the
        // edit only closed or added to is the line's own: all of it goes, as ever.
        let whole = from <= ls + a && ls + b <= to;
        let before = if whole && from > ls { &new[ls..from] } else { "" };
        let after = if whole && to < le { &new[to..le] } else { "" };
        // A piece put into a line with nothing taken out: the two parts are that line.
        // Over a selection they never were one line (`REVIVE_A=1` in front and a `1`
        // after, left of a clipboard that ended like the selection, are not `=11`).
        let kept = if added_only {
            vec![format!("{before}{after}")]
        } else {
            vec![before.to_owned(), after.to_owned()]
        };
        out.extend(kept.into_iter().filter(|part| says_something(part)));
        out.extend(spread_tables(line).lines().map(str::to_owned));
    }
    out.join("\n")
}

/// `pasted` merged into `text`. A pasted variable that is on takes the place of the line the
/// plan reads ([`active`]): the last line of that name that is on, or, where every one is
/// switched off, the first. A pasted line that is switched off never takes a live line's
/// place: it replaces the first switched-off line of that name. No pasted line takes the
/// place of another of the same paste: two lines of one name both come back, and of two
/// that are on the later one is the one the plan reads. Anything else is added at the end. (The first line of that name, on or
/// off, was replaced: with a switched-off variant above the live line the pasted value went
/// into the line nothing reads, a pasted switched-off line switched the variable off, and of
/// a switched-off variant pasted with its live line under it only the live line was left.)
pub fn merge(text: &str, pasted: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    // The lines this paste has written.
    let mut written = Vec::new();
    for p in spread_tables(pasted).lines() {
        let at = match parse_line(p) {
            Line::Blank => continue,
            Line::Var { name, on, .. } => {
                // Whether line `i` is this variable, and on.
                let named = |i: usize| match parse_line(&lines[i]) {
                    Line::Var { name: n, on, .. } if n == name => Some(on),
                    _ => None,
                };
                let fresh = |i: usize| !written.contains(&i);
                let live = (0..lines.len()).rev().find(|&i| named(i) == Some(true));
                let off = (0..lines.len()).find(|&i| named(i) == Some(false) && fresh(i));
                match live {
                    // (Over a live line of this same paste the new one goes to the end,
                    // where the plan reads it.)
                    Some(i) if on => fresh(i).then_some(i),
                    _ => off,
                }
            }
            _ => None,
        };
        match at {
            Some(i) => lines[i] = p.trim().to_owned(),
            None => lines.push(p.trim().to_owned()),
        }
        written.push(at.unwrap_or(lines.len() - 1));
    }
    lines.join("\n")
}

/// `text` with line `index` switched on (`#` removed) or off (`# ` added).
pub fn set_on(text: &str, index: usize, on: bool) -> String {
    edit_line(text, index, |l| {
        let t = l.trim();
        match (on, t.strip_prefix('#')) {
            (true, Some(rest)) => Some(rest.trim_start().to_owned()),
            (false, None) => Some(format!("# {t}")),
            _ => Some(l.to_owned()),
        }
    })
}

/// `text` without line `index`.
pub fn remove(text: &str, index: usize) -> String {
    edit_line(text, index, |_| None)
}

fn edit_line(text: &str, index: usize, f: impl FnOnce(&str) -> Option<String>) -> String {
    let mut f = Some(f);
    text.lines()
        .enumerate()
        .filter_map(|(i, l)| {
            if i == index {
                (f.take().unwrap())(l)
            } else {
                Some(l.to_owned())
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(name: &str, value: &str, on: bool) -> Line {
        Line::Var {
            name: name.into(),
            value: value.into(),
            on,
        }
    }

    #[test]
    fn reads_the_usual_forms() {
        assert_eq!(parse_line("REVIVE_PANEL=0"), var("REVIVE_PANEL", "0", true));
        assert_eq!(
            parse_line("  REVIVE_LOG = debug  "),
            var("REVIVE_LOG", "debug", true)
        );
        assert_eq!(parse_line("set REVIVE_A=1"), var("REVIVE_A", "1", true));
        assert_eq!(parse_line("SET \"REVIVE_A=1\""), var("REVIVE_A", "1", true));
        assert_eq!(parse_line("export REVIVE_A=1"), var("REVIVE_A", "1", true));
        assert_eq!(parse_line("$env:REVIVE_A = \"x y\""), var("REVIVE_A", "x y", true));
        assert_eq!(parse_line("REVIVE_A='1'"), var("REVIVE_A", "1", true));
        // A value may hold '='.
        assert_eq!(parse_line("REVIVE_A=b=c"), var("REVIVE_A", "b=c", true));
        assert_eq!(parse_line("REVIVE_A="), var("REVIVE_A", "", true));
    }

    #[test]
    fn hash_switches_off_and_notes_stay_notes() {
        assert_eq!(parse_line("# REVIVE_PANEL=0"), var("REVIVE_PANEL", "0", false));
        assert_eq!(parse_line("#REVIVE_PANEL=0"), var("REVIVE_PANEL", "0", false));
        assert_eq!(parse_line("# try this next"), Line::Note);
        assert_eq!(parse_line("   "), Line::Blank);
        assert!(matches!(parse_line("REVIVE_PANEL"), Line::Bad(_)));
        assert!(matches!(parse_line("=1"), Line::Bad(_)));
        assert!(matches!(parse_line("MY VAR=1"), Line::Bad(_)));
    }

    #[test]
    fn active_is_what_the_old_editor_gave_for_plain_lines() {
        let text = "REVIVE_A=1\n\nREVIVE_B = 2\n# REVIVE_C=3\nREVIVE_A=4";
        let m = active(text);
        assert_eq!(m.len(), 2);
        assert_eq!(m["REVIVE_A"], "4");
        assert_eq!(m["REVIVE_B"], "2");
        assert_eq!(active(&from_map(&m)), m);
    }

    #[test]
    fn tables_spread_and_merge_replaces_in_place() {
        assert_eq!(
            spread_tables("-More @{REVIVE_PANEL='1'; REVIVE_LOG='debug'}"),
            "REVIVE_PANEL='1'\nREVIVE_LOG='debug'"
        );
        assert!(has_table("@{A=1}"));
        assert!(!has_table("A=1"));
        let merged = merge("REVIVE_A=1\n# REVIVE_B=2\n", "REVIVE_B=5\nREVIVE_C=6\n\n");
        assert_eq!(merged, "REVIVE_A=1\nREVIVE_B=5\nREVIVE_C=6");
    }

    #[test]
    fn a_pasted_value_goes_into_the_line_the_plan_reads() {
        // A switched-off variant above the live line: the live one takes the value.
        let merged = merge(
            "# REVIVE_WINDOW_KB=4096\nREVIVE_WINDOW_KB=1024",
            "REVIVE_WINDOW_KB=2048",
        );
        assert_eq!(merged, "# REVIVE_WINDOW_KB=4096\nREVIVE_WINDOW_KB=2048");
        assert_eq!(active(&merged)["REVIVE_WINDOW_KB"], "2048");
        // Two live lines of one name: the later one, which wins.
        let merged = merge("REVIVE_A=1\nREVIVE_B=2\nREVIVE_A=4", "REVIVE_A=7");
        assert_eq!(merged, "REVIVE_A=1\nREVIVE_B=2\nREVIVE_A=7");
        assert_eq!(active(&merged)["REVIVE_A"], "7");
        // The live line first, its variant below: still the live one.
        let merged = merge("REVIVE_A=1\n# REVIVE_A=9", "REVIVE_A=2");
        assert_eq!(merged, "REVIVE_A=2\n# REVIVE_A=9");
        // Switched off everywhere: the first of that name, now on.
        let merged = merge("# REVIVE_A=1\n# REVIVE_A=2", "REVIVE_A=3");
        assert_eq!(merged, "REVIVE_A=3\n# REVIVE_A=2");
        assert_eq!(active(&merged)["REVIVE_A"], "3");
    }

    #[test]
    fn a_pasted_switched_off_line_leaves_the_live_line() {
        // A live line with its alternative under it comes back as it was copied.
        let copied = "REVIVE_A=1\n# REVIVE_A=9";
        assert_eq!(merge("", copied), copied);
        assert_eq!(merge("REVIVE_A=5", copied), copied);
        assert_eq!(active(&merge("REVIVE_A=5", copied))["REVIVE_A"], "1");
        // The alternative takes the place of the switched-off line, not of the live one.
        assert_eq!(
            merge("# REVIVE_A=0\nREVIVE_A=5", copied),
            "# REVIVE_A=9\nREVIVE_A=1"
        );
        // Alone, it is added: what the plan reads stays.
        let merged = merge("REVIVE_A=1\nREVIVE_A=2", "# REVIVE_A=7");
        assert_eq!(merged, "REVIVE_A=1\nREVIVE_A=2\n# REVIVE_A=7");
        assert_eq!(active(&merged)["REVIVE_A"], "2");
    }

    #[test]
    fn pasted_lines_of_one_name_all_come_back() {
        // The alternative above its live line: both, with nothing in the box to replace.
        let copied = "# REVIVE_WINDOW_KB=4096\nREVIVE_WINDOW_KB=1024";
        assert_eq!(merge("", copied), copied);
        // Two that are on, two that are off: as copied.
        assert_eq!(merge("", "REVIVE_A=1\nREVIVE_A=2"), "REVIVE_A=1\nREVIVE_A=2");
        assert_eq!(
            merge("", "# REVIVE_A=1\n# REVIVE_A=2"),
            "# REVIVE_A=1\n# REVIVE_A=2"
        );
        // Over a box that has the variable: the first takes its line, the second goes below
        // it, where the plan reads it.
        let merged = merge("REVIVE_A=0\nREVIVE_B=5", "REVIVE_A=1\nREVIVE_A=2");
        assert_eq!(merged, "REVIVE_A=1\nREVIVE_B=5\nREVIVE_A=2");
        assert_eq!(active(&merged)["REVIVE_A"], "2");
        // The box's own text pasted into it leaves what the plan reads.
        let text = "REVIVE_A=1\nREVIVE_A=2\n# REVIVE_B=3\nREVIVE_B=4";
        assert_eq!(active(&merge(text, text)), active(text));
    }

    #[test]
    fn a_table_pasted_into_the_box_leaves_its_line() {
        let table = "-More @{REVIVE_LOG='debug'; REVIVE_STALL_MS='0'}";
        let old = "REVIVE_PANEL=0\nREVIVE_WINDOW_KB=4096";
        let below = "REVIVE_PANEL=0\nREVIVE_WINDOW_KB=4096\nREVIVE_LOG='debug'\nREVIVE_STALL_MS='0'";
        // At the end of a line and in the middle of one: the line, then the variables.
        assert_eq!(after_edit(old, &format!("{old}{table}")), below);
        assert_eq!(
            after_edit(old, &format!("REVIVE_PANEL=0\nREVIVE_WIN{table}DOW_KB=4096")),
            below
        );
        // At the start of a line too: what was pasted is below it, and is what the plan reads.
        assert_eq!(
            after_edit(old, &format!("{table}{old}")),
            "REVIVE_PANEL=0\nREVIVE_LOG='debug'\nREVIVE_STALL_MS='0'\nREVIVE_WINDOW_KB=4096"
        );
        let pasted = after_edit(
            "REVIVE_LOG=info\nREVIVE_PANEL=0",
            "-More @{REVIVE_LOG='debug'}REVIVE_LOG=info\nREVIVE_PANEL=0",
        );
        assert_eq!(pasted, "REVIVE_LOG=info\nREVIVE_LOG='debug'\nREVIVE_PANEL=0");
        assert_eq!(active(&pasted)["REVIVE_LOG"], "debug");
        // Words typed in front of the table are not a line to keep.
        assert_eq!(after_edit("-More ", "-More @{REVIVE_A='1'}"), "REVIVE_A='1'");
        // More than the table on the clipboard: the line it landed on still stays whole.
        assert_eq!(
            after_edit(
                "REVIVE_PANEL=0",
                "REVIVE_PANEL=0.\\play.ps1 -Build release -More @{REVIVE_LOG='debug'}\n"
            ),
            "REVIVE_PANEL=0\nREVIVE_LOG='debug'"
        );
        // The pasted lines stay where they were pasted: at the end they are what the plan reads.
        let pasted = after_edit(
            "REVIVE_LOG=info\nREVIVE_PANEL=0",
            "REVIVE_LOG=info\nREVIVE_PANEL=0-More @{REVIVE_LOG='debug'}",
        );
        assert_eq!(pasted, "REVIVE_LOG=info\nREVIVE_PANEL=0\nREVIVE_LOG='debug'");
        assert_eq!(active(&pasted)["REVIVE_LOG"], "debug");
        // Over a selection: what was selected goes, the rest stays.
        assert_eq!(
            after_edit("REVIVE_A=1\nREVIVE_B=2", "REVIVE_A=1\n@{REVIVE_C='3'}"),
            "REVIVE_A=1\nREVIVE_C='3'"
        );
        assert_eq!(
            after_edit("REVIVE_A=1\nREVIVE_B=2", "REVIVE_A=1-More @{REVIVE_C='3'}"),
            "REVIVE_A=1\nREVIVE_C='3'"
        );
        // A table typed by hand is spread when its brace closes, as before.
        assert_eq!(after_edit("@{REVIVE_A='1'", "@{REVIVE_A='1'}"), "REVIVE_A='1'");
        assert_eq!(after_edit("-More @{", "-More @{REVIVE_A='1'}"), "REVIVE_A='1'");
    }

    /// Plain lines on the clipboard beside the table, beginning or ending like the text
    /// they meet: every line comes out whole.
    #[test]
    fn plain_lines_pasted_with_a_table_stay_whole() {
        let old = "REVIVE_A=1\nREVIVE_B=2";
        // Over everything (Ctrl+A): both begin with REVIVE_, or end with =2.
        assert_eq!(
            after_edit(old, "REVIVE_PANEL=0\n-More @{REVIVE_C='3'}"),
            "REVIVE_PANEL=0\nREVIVE_C='3'"
        );
        assert_eq!(
            after_edit(old, "-More @{REVIVE_C='3'}\nREVIVE_D=2"),
            "REVIVE_C='3'\nREVIVE_D=2"
        );
        // Over the second line.
        assert_eq!(
            after_edit(old, "REVIVE_A=1\nREVIVE_X=9\n-More @{REVIVE_C='3'}"),
            "REVIVE_A=1\nREVIVE_X=9\nREVIVE_C='3'"
        );
        // In front of everything, with and without a line break at the clipboard's end.
        assert_eq!(
            after_edit(old, &format!("REVIVE_LOG=debug\n-More @{{REVIVE_C='3'}}\n{old}")),
            "REVIVE_LOG=debug\nREVIVE_C='3'\nREVIVE_A=1\nREVIVE_B=2"
        );
        assert_eq!(
            after_edit(old, &format!("REVIVE_LOG=debug\n-More @{{REVIVE_C='3'}}{old}")),
            "REVIVE_LOG=debug\nREVIVE_A=1\nREVIVE_C='3'\nREVIVE_B=2"
        );
        // In front of the second line.
        assert_eq!(
            after_edit(
                old,
                "REVIVE_A=1\nREVIVE_LOG=debug\n-More @{REVIVE_C='3'}\nREVIVE_B=2"
            ),
            "REVIVE_A=1\nREVIVE_LOG=debug\nREVIVE_C='3'\nREVIVE_B=2"
        );
        // A table's line that begins like the line it went in front of.
        assert_eq!(
            after_edit(
                "$env:REVIVE_A = \"1\"",
                "$env:REVIVE_PANEL='0'; .\\play.ps1 -More @{REVIVE_C='3'}\n$env:REVIVE_A = \"1\""
            ),
            "REVIVE_C='3'\n$env:REVIVE_A = \"1\""
        );
        // Between `$env:` and the name: the name stays with its value.
        assert_eq!(
            after_edit(
                "$env:REVIVE_A = \"1\"",
                "$env:REVIVE_PANEL=0\n-More @{REVIVE_C='3'}REVIVE_A = \"1\""
            ),
            "$env:REVIVE_PANEL=0\nREVIVE_A = \"1\"\nREVIVE_C='3'"
        );
    }

    /// Over a selection, what stood in front of it and what stood after it are two lines,
    /// also where the clipboard begins or ends like the selection did; a few characters
    /// they share are no line at all.
    #[test]
    fn a_table_pasted_over_a_selection_joins_no_lines() {
        let old = "REVIVE_A=1\nREVIVE_A=1\nREVIVE_B=2";
        let play = ".\\play.ps1 -More @{REVIVE_C='3'} -Panel 1";
        // From the end of the first line to the end of the second (both end with `1`).
        let pasted = after_edit(old, &format!("REVIVE_A=1{play}\nREVIVE_B=2"));
        assert_eq!(pasted, "REVIVE_A=1\nREVIVE_C='3'\nREVIVE_B=2");
        // The second line and both its line breaks: the first and the third stay two lines.
        assert_eq!(
            after_edit(old, "REVIVE_A=1-More @{REVIVE_C='3'}REVIVE_B=2"),
            "REVIVE_A=1\nREVIVE_B=2\nREVIVE_C='3'"
        );
        // A note's line and its line break under a clipboard that begins with `#` too: the
        // next line is not switched off.
        assert_eq!(
            after_edit("# note\nREVIVE_B=2", "# -More @{REVIVE_C='3'}REVIVE_B=2"),
            "REVIVE_B=2\nREVIVE_C='3'"
        );
        // Over everything, with a first line that begins like the box did.
        assert_eq!(
            after_edit(
                "$env:REVIVE_A = \"1\"",
                "$env:REVIVE_PANEL='0'; .\\play.ps1 -More @{REVIVE_C='3'}"
            ),
            "REVIVE_C='3'"
        );
    }

    #[test]
    fn other_edits_are_left_as_typed() {
        // Any other edit is left as typed, text beyond ASCII included.
        assert_eq!(after_edit("REVIVE_A=1", "REVIVE_A=12"), "REVIVE_A=12");
        assert_eq!(
            after_edit("# árvíz\nREVIVE_A=1", "# árvíztűrő\nREVIVE_A=1"),
            "# árvíztűrő\nREVIVE_A=1"
        );
        assert_eq!(after_edit("# é", "# è"), "# è");
        assert_eq!(after_edit("# Ā", "# ŀ"), "# ŀ");
        assert_eq!(after_edit("REVIVE_A=1", ""), "");
    }

    #[test]
    fn switch_lines_on_off_and_remove() {
        let t = "REVIVE_A=1\nREVIVE_B=2";
        let off = set_on(t, 1, false);
        assert_eq!(off, "REVIVE_A=1\n# REVIVE_B=2");
        assert_eq!(set_on(&off, 1, true), t);
        assert_eq!(set_on(t, 0, true), t);
        assert_eq!(remove(t, 0), "REVIVE_B=2");
    }
}
