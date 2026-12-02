//! What a hand changed in a node, for a person deciding it: the words of
//! its text removed and added, against what the home's history holds, with
//! a few words around each change, and each field of its front matter that
//! changed.
//!
//! Marked as git's plain word diff marks it, readable without color:
//! `[-removed-]{+added+}`. With `color`, removed words are red and added
//! ones green, the marks kept.

use knowledge_node::Node;

/// How many words are kept on each side of a change; the rest is `…`.
const CONTEXT: usize = 4;

/// The most word pairs compared: past it, what differs between the common
/// start and end is shown removed whole, then added whole.
const MAX_CELLS: usize = 1 << 20;

/// A gap between two changes, or before the first or after the last, of
/// fewer words than this is shown whole, never cut to `…`.
const SHORT_GAP: usize = 3;

const RED: &str = "\u{1b}[31m";
const GREEN: &str = "\u{1b}[32m";
const PLAIN: &str = "\u{1b}[0m";

/// What a hand changed from `held` (what the home's history holds) to
/// `now`: the text's words, then each field of the front matter that
/// changed, one entry each (the text's may span lines). Nothing when
/// nothing differs.
pub fn node_changes(held: &Node, now: &Node, color: bool) -> Vec<String> {
    let one = |value: String| vec![value];
    let named = |values: &[String]| values.to_vec();
    let fields = [
        (
            "kind",
            one(held.kind.name().into()),
            one(now.kind.name().into()),
        ),
        (
            "status",
            one(held.status.name().into()),
            one(now.status.name().into()),
        ),
        (
            "as_of",
            one(held.as_of.to_string()),
            one(now.as_of.to_string()),
        ),
        ("origin", named(&held.origin), named(&now.origin)),
        (
            "supersedes",
            named(&held.supersedes),
            named(&now.supersedes),
        ),
        (
            "refines",
            held.refines.iter().cloned().collect(),
            now.refines.iter().cloned().collect(),
        ),
        (
            "holds_while",
            held.holds_while.iter().map(ToString::to_string).collect(),
            now.holds_while.iter().map(ToString::to_string).collect(),
        ),
    ];
    let mut lines = Vec::new();
    let text = words(&held.body, &now.body, color);
    if !text.is_empty() {
        lines.push(text);
    }
    for (name, old, new) in fields {
        if let Some(changed) = values_changed(&old, &new, color) {
            lines.push(format!("{name}: {changed}"));
        }
    }
    lines
}

/// A field's values as the history holds them (`old`) against the file's
/// (`new`): each removed, then each added at the end, counting repeats; or
/// both lists whole when the values both hold changed their order, or one
/// was added before another. `None` when they are the same.
fn values_changed(old: &[String], new: &[String], color: bool) -> Option<String> {
    if old == new {
        return None;
    }
    let mut matched = vec![false; new.len()];
    let mut kept_old = Vec::new();
    let mut gone = Vec::new();
    for value in old {
        match (0..new.len()).find(|at| !matched[*at] && new[*at] == *value) {
            Some(at) => {
                matched[at] = true;
                kept_old.push(value);
            }
            None => gone.push(value),
        }
    }
    let kept_new: Vec<&String> = new
        .iter()
        .zip(&matched)
        .filter(|(_, m)| **m)
        .map(|(v, _)| v)
        .collect();
    // Added values all after those both hold read as added; one between
    // them, or a new order, only as the whole list.
    let appended = matched.iter().skip_while(|m| **m).all(|m| !*m);
    if kept_old != kept_new || !appended {
        return Some(format!(
            "{} {}",
            mark(Op::Gone, &old.join(", "), color),
            mark(Op::Came, &new.join(", "), color)
        ));
    }
    let came = new
        .iter()
        .zip(&matched)
        .filter(|(_, m)| !**m)
        .map(|(v, _)| v);
    let said: Vec<String> = gone
        .into_iter()
        .map(|value| mark(Op::Gone, value, color))
        .chain(came.map(|value| mark(Op::Came, value, color)))
        .collect();
    Some(said.join(" "))
}

/// `old` against `new`, word by word, each change with [`CONTEXT`] words
/// around it; an empty string when they hold the same words, spaced the
/// same. Line breaks are kept, and so is spacing other than one space
/// between two words (indentation, two spaces, a tab), which goes with the
/// word after it; spacing at the end of a line is not compared.
pub fn words(old: &str, new: &str, color: bool) -> String {
    let (old, new) = (tokens(old), tokens(new));
    render(&compare(&old, &new), color)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Same,
    Gone,
    Came,
}

/// `text` as its words, each with the spacing before it unless that is one
/// space after another word, and each line break a token of its own (`\n`).
fn tokens(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for (at, line) in text.split('\n').enumerate() {
        if at > 0 {
            out.push("\n");
        }
        let mut from = 0;
        while let Some(start) = line[from..].find(|c: char| !c.is_whitespace()) {
            let start = from + start;
            let end = line[start..]
                .find(char::is_whitespace)
                .map_or(line.len(), |end| start + end);
            let plain = &line[from..start] == " " && from > 0 || start == from;
            out.push(if plain {
                &line[start..end]
            } else {
                &line[from..end]
            });
            from = end;
        }
    }
    out
}

/// Each word of `old` and `new` as the same, removed or added: the longest
/// common sequence between their common start and end, or, past
/// [`MAX_CELLS`], all of `old` there removed and all of `new` added.
fn compare<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(Op, &'a str)> {
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (old_rest, new_rest) = (&old[start..], &new[start..]);
    let end = old_rest
        .iter()
        .rev()
        .zip(new_rest.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let a = &old_rest[..old_rest.len() - end];
    let b = &new_rest[..new_rest.len() - end];
    let mut ops: Vec<(Op, &str)> = old[..start].iter().map(|word| (Op::Same, *word)).collect();
    if a.len().saturating_mul(b.len()) <= MAX_CELLS {
        common(a, b, &mut ops);
    } else {
        ops.extend(a.iter().map(|word| (Op::Gone, *word)));
        ops.extend(b.iter().map(|word| (Op::Came, *word)));
    }
    ops.extend(old_rest[a.len()..].iter().map(|word| (Op::Same, *word)));
    ops
}

/// The longest common subsequence of `a` and `b`, walked into `ops`, a
/// removal before an addition. `a.len() * b.len()` is at most
/// [`MAX_CELLS`], so no length passes `u16`.
fn common<'a>(a: &[&'a str], b: &[&'a str], ops: &mut Vec<(Op, &'a str)>) {
    let (n, m) = (a.len(), b.len());
    let width = m + 1;
    // `after[i * width + j]`: the longest common subsequence of a[i..], b[j..].
    let mut after = vec![0u16; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            after[i * width + j] = if a[i] == b[j] {
                after[(i + 1) * width + j + 1] + 1
            } else {
                after[(i + 1) * width + j].max(after[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            ops.push((Op::Same, a[i]));
            i += 1;
            j += 1;
        } else if after[(i + 1) * width + j] >= after[i * width + j + 1] {
            ops.push((Op::Gone, a[i]));
            i += 1;
        } else {
            ops.push((Op::Came, b[j]));
            j += 1;
        }
    }
    ops.extend(a[i..].iter().map(|word| (Op::Gone, *word)));
    ops.extend(b[j..].iter().map(|word| (Op::Came, *word)));
}

/// `text` marked as removed or added, painted when `color`.
fn mark(op: Op, text: &str, color: bool) -> String {
    let (open, close, paint) = match op {
        Op::Gone => ("[-", "-]", RED),
        Op::Came => ("{+", "+}", GREEN),
        Op::Same => return text.to_owned(),
    };
    if color {
        format!("{paint}{open}{text}{close}{PLAIN}")
    } else {
        format!("{open}{text}{close}")
    }
}

/// The words of `ops`, with each change and [`CONTEXT`] words around it,
/// and `…` for what lies beyond.
fn render(ops: &[(Op, &str)], color: bool) -> String {
    if ops.iter().all(|(op, _)| *op == Op::Same) {
        return String::new();
    }
    let word = |at: usize| ops[at].1 != "\n";
    // Where each word is, so each change finds its context at once, and
    // each stretch shown is marked at its ends: linear in the words.
    let words: Vec<usize> = (0..ops.len()).filter(|at| word(*at)).collect();
    let mut ends = vec![0i64; ops.len() + 1];
    for at in (0..ops.len()).filter(|at| ops[*at].0 != Op::Same) {
        let before = words.partition_point(|word| *word < at);
        let from = before.checked_sub(CONTEXT).map_or(0, |first| words[first]);
        let after = words.partition_point(|word| *word <= at);
        let to = words
            .get(after + CONTEXT - 1)
            .copied()
            .unwrap_or(ops.len() - 1);
        ends[from] += 1;
        ends[to + 1] -= 1;
    }
    let mut open = 0;
    let mut shown: Vec<bool> = ends[..ops.len()]
        .iter()
        .map(|end| {
            open += end;
            open > 0
        })
        .collect();
    let mut at = 0;
    while at < ops.len() {
        let gap = at;
        while at < ops.len() && !shown[at] {
            at += 1;
        }
        if (gap..at).filter(|at| word(*at)).count() < SHORT_GAP {
            shown[gap..at].fill(true);
        }
        at += 1;
    }

    let mut out = Out::default();
    let mut at = 0;
    while at < ops.len() {
        if !shown[at] {
            while at < ops.len() && !shown[at] {
                at += 1;
            }
            out.token("…");
            continue;
        }
        let (op, from) = (ops[at].0, at);
        while at < ops.len() && shown[at] && ops[at].0 == op {
            at += 1;
        }
        let run: Vec<&str> = ops[from..at].iter().map(|(_, word)| *word).collect();
        if op == Op::Same {
            run.iter().for_each(|word| out.token(word));
        } else {
            // An addition right after a removal is glued to it.
            let glued = from > 0 && op == Op::Came && ops[from - 1].0 == Op::Gone;
            out.marked(op, &run, glued, color);
        }
    }
    out.text
}

/// Words written out, one space between them, a line break as itself.
#[derive(Default)]
struct Out {
    text: String,
    /// Nothing written yet on this line, or right after an opening mark.
    fresh: bool,
}

/// Whether `token` carries the spacing before it ([`tokens`]).
fn spaced(token: &str) -> bool {
    token.starts_with(char::is_whitespace) && token != "\n"
}

impl Out {
    fn token(&mut self, token: &str) {
        if token == "\n" {
            self.text.push('\n');
            self.fresh = true;
            return;
        }
        if !self.fresh && !self.text.is_empty() && !spaced(token) {
            self.text.push(' ');
        }
        self.text.push_str(token);
        self.fresh = false;
    }

    fn marked(&mut self, op: Op, run: &[&str], glued: bool, color: bool) {
        // Spacing the run carries, or a line break, needs none before it.
        let first_spaced = run
            .first()
            .is_some_and(|token| spaced(token) || *token == "\n");
        if !self.fresh && !glued && !self.text.is_empty() && !first_spaced {
            self.text.push(' ');
        }
        let mut inner = Out {
            text: String::new(),
            fresh: true,
        };
        run.iter().for_each(|word| inner.token(word));
        self.text.push_str(&mark(op, &inner.text, color));
        self.fresh = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use knowledge_node::{parse_node, Status};

    fn node(id: &str, extra: &str, body: &str) -> Node {
        parse_node(
            id,
            &format!(
                "+++\nid = \"{id}\"\nkind = \"lesson\"\nstatus = \"current\"\n\
                 as_of = 2026-09-20\norigin = [\"a test\"]\n{extra}+++\n{body}\n"
            ),
        )
        .unwrap()
    }

    #[test]
    fn one_word_changed_in_a_long_text_is_said_in_a_short_line() {
        let start = "First come many words of a rule that nobody changed at all today, \
                     as a lesson an agent wrote and a person accepted some weeks ago,";
        let end = "and after it many more words that stay exactly as they were decided, \
                   which a person deciding the edit has read before and need not again.";
        let old = format!("{start} so builds run in the VM {end}");
        let new = format!("{start} so builds run in the guest {end}");
        let said = words(&old, &new, false);
        assert_eq!(
            said,
            "… builds run in the [-VM-]{+guest+} and after it many …"
        );
        assert!(said.len() * 3 < new.len(), "short: {said}");
    }

    #[test]
    fn words_only_removed_or_only_added_are_marked_so() {
        assert_eq!(
            words("Keep it short.", "Keep it very short.", false),
            "Keep it {+very+} short."
        );
        assert_eq!(
            words("Keep it very short.", "Keep it short.", false),
            "Keep it [-very-] short."
        );
        assert_eq!(words("Same words.", "Same words.", false), "");
    }

    #[test]
    fn a_change_on_one_line_of_several_keeps_its_line() {
        let old = "Run the checks:\n  cargo test\n  cargo fmt\nThen push.";
        let new = "Run the checks:\n  cargo test --all\n  cargo fmt\nThen push.";
        assert_eq!(
            words(old, new, false),
            "Run the checks:\n  cargo test {+--all+}\n  cargo fmt\nThen push."
        );
    }

    /// Spacing a single space does not make is part of what is compared:
    /// indentation, and spaces inside a literal, are said when they change.
    #[test]
    fn indentation_and_spacing_inside_a_literal_are_said() {
        assert_eq!(
            words("Run:\n  cargo test", "Run:\n    cargo test", false),
            "Run:\n[-  cargo-]{+    cargo+} test"
        );
        assert_eq!(
            words("Say `a  b` here.", "Say `a b` here.", false),
            "Say `a[-  b`-]{+b`+} here."
        );
        assert_eq!(
            words("Same words.", "Same   words.", false),
            "Same [-words.-]{+   words.+}"
        );
    }

    /// A change of thousands of blank lines is said in time linear in its
    /// length, never once a line for each line.
    #[test]
    fn many_blank_lines_are_said_without_rescanning_them() {
        let blank = "\n".repeat(200_000);
        let started = std::time::Instant::now();
        let said = words("a b", &format!("a{blank}b"), false);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert!(said.starts_with("a{+\n\n"), "{:?}", &said[..10]);
    }

    #[test]
    fn color_paints_the_marks_only_when_asked() {
        let plain = words("a b c", "a x c", false);
        assert!(!plain.contains('\u{1b}'), "{plain:?}");
        let painted = words("a b c", "a x c", true);
        assert_eq!(
            painted,
            "a \u{1b}[31m[-b-]\u{1b}[0m\u{1b}[32m{+x+}\u{1b}[0m c"
        );
    }

    /// Two texts too long to compare word by word are still said, bounded:
    /// what differs between their common start and end, removed whole, then
    /// added whole, though they share words on the way.
    #[test]
    fn texts_too_long_to_compare_are_said_whole_between_what_they_share() {
        let old: Vec<String> = (0..1500).map(|n| format!("o{n} and")).collect();
        let new: Vec<String> = (0..1500).map(|n| format!("n{n} and")).collect();
        let (old, new) = (
            format!("same start {} same end", old.join(" ")),
            format!("same start {} same end", new.join(" ")),
        );
        let said = words(&old, &new, false);
        assert!(
            said.starts_with("same start [-o0 and o1 and "),
            "{}",
            &said[..40]
        );
        assert!(
            said.contains(" o1499-]{+n0 and n1 "),
            "removed whole, then added"
        );
        assert!(
            said.ends_with(" n1499+} and same end"),
            "{}",
            &said[said.len() - 40..]
        );
        // Short enough, the words they share are kept.
        assert_eq!(
            words("o0 and o1 and", "n0 and n1 and", false),
            "[-o0-]{+n0+} and [-o1-]{+n1+} and"
        );
    }

    #[test]
    fn each_field_that_changed_is_a_line_of_its_own() {
        let held = node(
            "rule",
            "supersedes = [\"older\"]\n",
            "Builds run in the VM.",
        );
        let mut now = held.clone();
        now.body = "Builds run in the guest.".to_owned();
        now.origin.push("a hand said so".to_owned());
        now.supersedes = vec!["oldest".to_owned()];
        now.status = Status::Retired;
        assert_eq!(
            node_changes(&held, &now, false),
            [
                "Builds run in the [-VM.-]{+guest.+}",
                "status: [-current-] {+retired+}",
                "origin: {+a hand said so+}",
                "supersedes: [-older-] {+oldest+}",
            ]
        );
        assert!(node_changes(&held, &held, false).is_empty());
    }

    /// A list whose order or repeats changed is said whole, as it was and
    /// as it is: accepting the edit keeps that order.
    #[test]
    fn a_list_reordered_or_repeated_is_said() {
        let held = node("rule", "supersedes = [\"one\", \"two\"]\n", "A rule.");
        let mut now = held.clone();
        now.supersedes = vec!["two".to_owned(), "one".to_owned()];
        now.origin = vec!["a test".to_owned(), "a test".to_owned()];
        assert_eq!(
            node_changes(&held, &now, false),
            [
                "origin: {+a test+}",
                "supersedes: [-one, two-] {+two, one+}",
            ]
        );
        // One added between two is said where it goes; one added at the
        // end, as added.
        now.supersedes = vec!["one".to_owned(), "new".to_owned(), "two".to_owned()];
        now.origin = held.origin.clone();
        assert_eq!(
            node_changes(&held, &now, false),
            ["supersedes: [-one, two-] {+one, new, two+}"]
        );
        now.supersedes = vec!["one".to_owned(), "two".to_owned(), "new".to_owned()];
        assert_eq!(node_changes(&held, &now, false), ["supersedes: {+new+}"]);
    }
}
