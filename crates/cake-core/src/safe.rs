//! What a record's text may not carry into a public pull request or commit message. A person reads
//! that text on GitHub, and GitHub acts on it: a mention sends mail, `fixes #12` closes an issue, HTML
//! hides words. Each check only finds. Nothing here changes a word: the slice is held, and a person
//! writes another record.

use std::sync::LazyLock;

use regex::Regex;

fn regex(s: &str) -> Regex {
    Regex::new(s).expect("a pattern written here compiles")
}

/// What GitHub acts on, whoever wrote it.
static ACTS: LazyLock<[(Regex, &str); 4]> = LazyLock::new(|| {
    [
        // in a code span too: a commit message has none
        (regex(r"(?:^|[^A-Za-z0-9])@[A-Za-z0-9]"), "a mention (`@` before a name)"),
        // `#12`, `GH-12`, `owner/repo#12` or its address
        (
            regex(r"(?i)\b(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?)\b[\s:*_`(\[]*(?:(?:[\w.-]+/[\w.-]+)?#\d|gh-\d|https?://\S+/(?:issues|pull)/\d)"),
            "a closing keyword before an issue number",
        ),
        (regex(r"\[[xX]\]"), "a ticked checkbox"),
        (
            regex(r"(?i)\[(?:skip ci|ci skip|no ci|skip actions|actions skip)\]"),
            "an instruction to skip checks",
        ),
    ]
});

/// What only a record's own words are held to: a repository's template may have links and boxes.
static WORDS: LazyLock<[(Regex, &str); 8]> = LazyLock::new(|| {
    [
        (regex(r"<[A-Za-z/!?]|&#?\w+;"), "HTML"),
        (regex(r"!\[|\]\s*[(\[:]"), "a Markdown link or image (write a bare address)"),
        (regex(r"\[ \]"), "a checkbox"),
        (
            regex(r"(?m)^\s*(?:#{1,6}(?:\s|$)|>|[-*+]\s|\d{1,9}[.)]\s|```|~~~|\||(?:-{3,}|={3,}|\*{3,}|_{3,})\s*$)"),
            "a line that starts like a Markdown heading, quote, list, table or rule",
        ),
        (
            regex(r"(?im)^(?:stack|cake-slice|skip-checks|[a-z]+(?:-[a-z]+)*-by):\s"),
            "a line that reads as a commit trailer or cake's own stack line",
        ),
        (regex(r"``"), "two backticks in a row"),
        (
            regex(r"(?:^|[^\w.%-])(?:~/|\$HOME\b|/(?:Users|home|private|var/folders)/)|file://|\b[A-Za-z]:\\|\.ts\.net\b"),
            "a private path or host",
        ),
        (regex(r"(?i)\bseat:\w|[:/]seat/\w|\bidem(?::|\.is/)\w"), "an agent's name"),
    ]
});

/// A character a reader does not see, or that reorders the ones they do. A new line is not one.
fn unseen(c: char) -> bool {
    (c.is_control() && c != '\n')
        || matches!(c,
            '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// `s` as it may be printed: unseen characters written out, and cut at 160 characters.
pub fn shown(s: &str) -> String {
    let one = |c: char| match unseen(c) || c == '\n' {
        true => c.escape_unicode().to_string(),
        false => c.to_string(),
    };
    s.chars().take(160).map(one).collect()
}

/// What is wrong with text that is ready to send, whoever wrote each part of it. A finding is a kind
/// and never the words: it is printed.
pub fn acts(text: &str) -> Vec<&'static str> {
    let unseen = text.chars().any(unseen).then_some("a control or invisible character");
    let found = ACTS.iter().filter(|(r, _)| r.is_match(text)).map(|(_, what)| *what);
    unseen.into_iter().chain(found).collect()
}

/// What is wrong with a record's own words: [`acts`], markup, and what is private.
pub fn flaws(text: &str) -> Vec<&'static str> {
    let mut out = acts(text);
    out.extend(WORDS.iter().filter(|(r, _)| r.is_match(text)).map(|(_, what)| *what));
    out
}

/// `text` has one of the operator's agent `names` as a word of its own, in any case: not as part of a
/// longer hyphenated one.
pub fn names_an_agent(text: &str, names: &[String]) -> bool {
    let text = text.to_lowercase();
    let part = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_');
    names.iter().map(|n| n.trim().to_lowercase()).filter(|n| !n.is_empty()).any(|n| {
        text.match_indices(&n)
            .any(|(i, m)| !text[..i].ends_with(part) && !text[i + m.len()..].starts_with(part))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_words_pass() {
        for ok in [
            "A retry paid twice, so each order now grants once.",
            "Reported in #12; the fix is small.",
            "Fix the parser (see owner/repo#12).",
            "Keep a < b and pkg@1.2 as they are.",
            "Pricing is per seat/month; the home page says so.",
            "See https://example.com/home/w for a walkthrough.",
            "Read `src/home/mod.rs` and `array[0]`.",
            "R&D uses it; 3.5 seconds is slow.",
        ] {
            assert_eq!(flaws(ok), Vec::<&str>::new(), "{ok}");
        }
    }

    #[test]
    fn unsafe_words_are_found() {
        for (text, says) in [
            ("ask @someone", "a mention"),
            ("_@someone_ knows", "a mention"),
            ("the `@types` package", "a mention"),
            ("fixes #123", "a closing keyword"),
            ("Closes: owner/repo#4", "a closing keyword"),
            ("RESOLVED GH-7", "a closing keyword"),
            ("close https://example.com/o/r/issues/9", "a closing keyword"),
            ("one\n\nfixed\n\n#3", "a closing keyword"),
            ("- [x] done", "a ticked checkbox"),
            ("tidy [skip ci]", "an instruction"),
            ("a\rb", "a control"),
            ("a\u{202e}b", "a control"),
            ("a\u{200b}b", "a control"),
            ("<!-- hidden", "HTML"),
            ("&#64;someone", "HTML"),
            ("[here](https://example.com)", "a Markdown link"),
            ("- [ ] signed", "a checkbox"),
            ("# Heading", "a line that starts"),
            ("Stack: on main.", "a line that reads"),
            ("Co-authored-by: x", "a line that reads"),
            ("a ``b", "two backticks"),
            ("in `~/notes`", "a private path"),
            (concat!("host.example.ts", ".net"), "a private path"),
            ("idem:seat/x", "an agent"),
        ] {
            assert!(flaws(text).iter().any(|f| f.starts_with(says)), "{text:?}: {:?}", flaws(text));
        }
    }

    #[test]
    fn an_agents_name_is_found_as_a_word_single_words_included() {
        let names = ["Orrery".to_string(), "build-desk".to_string(), " ".to_string()];
        for bad in ["orrery wrote it", "Ask Build-Desk."] {
            assert!(names_an_agent(bad, &names), "{bad}");
        }
        for ok in ["orreries turn", "the rebuild-desk job", "build-desks"] {
            assert!(!names_an_agent(ok, &names), "{ok}");
        }
    }
}
