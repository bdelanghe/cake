//! What a record's text may not carry into a public pull request or commit message. A person reads
//! that text on GitHub, and GitHub acts on it: a mention sends mail, `fixes #12` closes an issue, HTML
//! hides words. Each check only finds. Nothing here changes a word: the slice is held, and a person
//! writes another record.

use std::sync::LazyLock;

use regex::Regex;

fn regex(s: &str) -> Regex {
    Regex::new(s).expect("a pattern written here compiles")
}

/// [`acts`]' name for text that closes an issue when its pull request lands.
pub const CLOSES: &str = "a closing keyword before an issue number";

/// What GitHub acts on, whoever wrote it.
static ACTS: LazyLock<[(Regex, &str); 4]> = LazyLock::new(|| {
    [
        // in a code span too: a commit message has none
        (regex(r"(?:^|[^A-Za-z0-9])@[A-Za-z0-9]"), "a mention (`@` before a name)"),
        // `#12`, `GH-12`, `owner/repo#12` or its address
        (
            regex(r"(?i)(?:^|[^A-Za-z0-9])(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?)(?:#\d|[\s:*_~`()\[\]]+(?:(?:[\w.-]+/[\w.-]+)?#\d|gh-\d|https?://\S+/(?:issues|pull)/\d))"),
            CLOSES,
        ),
        (regex(r"\[[xX]\]"), "a ticked checkbox"),
        (
            regex(r"(?i)\[(?:skip ci|ci skip|no ci|skip actions|actions skip)\]"),
            "an instruction to skip checks",
        ),
    ]
});

/// What only a record's own words are held to: a repository's template may have links and boxes.
/// A word starts after anything but a letter or a digit: Markdown's `_` is no part of one, as it is
/// for `\b` and `\w`. The secrets are common shapes, a net and not a guarantee.
static WORDS: LazyLock<[(Regex, &str); 14]> = LazyLock::new(|| {
    [
        (regex(r"<[A-Za-z/!?]|&#?\w+;"), "HTML"),
        (regex(r"!\[|\]\s*[(\[:]"), "a Markdown link or image (write a bare address)"),
        (regex(r"\[ \]"), "a checkbox"),
        (
            regex(r"(?m)^\s*(?:#{1,6}(?:\s|$)|>|[-*+]\s|\d{1,9}[.)]\s|```|~~~|\||(?:-{3,}|={3,}|\*{3,}|_{3,})\s*$)"),
            "a line that starts like a Markdown heading, quote, list, table or rule",
        ),
        (
            regex(r"(?im)^[\W_]*(?:stack|records|notice|[a-z0-9]+(?:-[a-z0-9]+)+)[\s*_~`]*:"),
            "a line that reads as a commit trailer or one of cake's own lines",
        ),
        (regex(r"(?i)landed[\W_]+by[\W_]+cake"), "cake's own landing notice"),
        (
            regex(r"(?im)(?:^|[.!?:;]\s)[\W_]*generated[\W_]+(?:with|by)(?:[\W_]|$)"),
            "a line that says what generated it",
        ),
        (
            regex(r"(?i)(?:^|[^a-z0-9])(?:generated|made|written|built|created|authored)[\W_]+(?:with|by|using)(?:[\s*_~`\[(]+[a-z']+){0,3}?[\s*_~`\[(]+(?:claude|anthropic|codex|copilot|chatgpt|openai|gemini|devin)(?:[^a-z0-9]|$)"),
            "a credit to an AI tool",
        ),
        (regex(r"(?i)claude\.ai/code|claude\.com/claude-code|noreply@anthropic\.com"), "a credit to an AI tool"),
        (regex(r"``"), "two backticks in a row"),
        (
            regex(r"(?:^|[^A-Za-z0-9.%-])(?:~/|/(?:Users|home|root|private|var/folders)/)|\$\{?HOME(?:[^A-Za-z0-9]|$)|file://|(?:^|[^A-Za-z0-9])[A-Za-z]:\\"),
            "a private path or host",
        ),
        (
            // a tailnet's names and its addresses, 100.64.0.0/10 and its IPv6 range
            regex(r"(?i)\.ts\.net(?:[^a-z0-9]|$)|(?:^|[^a-z0-9.])(?:100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}(?:[^0-9]|$)|fd7a:115c:a1e0:)"),
            "a private path or host",
        ),
        (
            regex(r"(?:^|[^A-Za-z0-9])(?:gh[pousr]_[A-Za-z0-9]|github_pat_|glpat-|sk-[A-Za-z0-9_-]{16}|[rs]k_(?:live|test)_|whsec_|xox[a-z]-|(?:AKIA|ASIA)[A-Z0-9]{8}|ops_[A-Za-z0-9+/=_-]{16}|eyJ[A-Za-z0-9_-]{8,}\.|tskey-[a-z]+-[A-Za-z0-9]|AIza[A-Za-z0-9_-]{16}|npm_[A-Za-z0-9]{16})|-----BEGIN|://[^\s/@:]*:(?:[^\s/@]+|[^\s/@]*[^\s/@0-9][^\s@]*)@"),
            "what looks like a secret",
        ),
        (
            regex(r"(?i)(?:^|[^a-z0-9])(?:seat:\w|idem(?::|\.is/)\w)|[:/]seat/\w"),
            "an agent's name",
        ),
    ]
});

/// Labels that are shaped like a commit trailer and are none.
static LABEL: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?im)^([\W_]*)(?:trade-offs?|follow-ups?|side-effects?|root-cause|non-goals?)([\s*_~`]*:)")
});
static SPAN: LazyLock<Regex> = LazyLock::new(|| regex(r"`[^`\n]*`"));
static PARAMETER: LazyLock<Regex> = LazyLock::new(|| regex(r"([A-Za-z0-9_:])<"));

/// `text` as [`WORDS`] reads it, without two things that only look unsafe: a [`LABEL`], and a type's `<`
/// in a code span (`Vec<String>`), which is no HTML there and none in a commit message. Every line must
/// close its spans, with no backslash about, or where one ends is not known and nothing is let by.
fn read(text: &str) -> String {
    let text = LABEL.replace_all(text, "${1}label${2}");
    if text.contains('\\') || text.lines().any(|l| l.matches('`').count() % 2 == 1) {
        return text.into_owned();
    }
    let span = |c: &regex::Captures| PARAMETER.replace_all(&c[0], "${1} ").into_owned();
    SPAN.replace_all(&text, span).into_owned()
}

/// A character a reader does not see, or that reorders the ones they do. A new line is not one.
fn unseen(c: char) -> bool {
    (c.is_control() && c != '\n')
        || matches!(c,
            '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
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
    let text = read(text);
    out.extend(WORDS.iter().filter(|(r, _)| r.is_match(&text)).map(|(_, what)| *what));
    out.dedup();
    out
}

/// `text` has one of the operator's agent `names` as a word of its own, in any case: not as part of a
/// longer hyphenated one. A `_` beside it does not hide it.
pub fn names_an_agent(text: &str, names: &[String]) -> bool {
    let text = text.to_lowercase();
    let part = |c: char| c.is_alphanumeric() || c == '-';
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
            "Prefix #4 stays, and fixtures/list#3 is an anchor.",
            "The types are generated with typify.",
            "A follow-up: the list has records: ten of them.",
            "The $HOMEBREW_PREFIX folder and version 100.6.1.2 stay.",
            "Rename ops_team and sk-learn; the task-list wraps.",
            // labels, and a type in a code span
            "Trade-off: the list is longer.",
            "It wraps.\n\n_Follow-up_: move it.",
            "Side-effect: none. Non-goals: speed.",
            "Uses `Vec<String>` and `Option<Vec<u8>>` now.",
            // no credit, no key
            "The page is built with care, and Claude can read it.",
            "Written by hand; made with typify.",
            "Set npm_config_registry to http://localhost:4873/list@1.2 or https://example.com/a@b.",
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
            // Markdown's `_` hides nothing
            ("_fixes #12_", "a closing keyword"),
            ("_Fixes_ #12", "a closing keyword"),
            ("the list wraps, __closes__ owner/repo#4", "a closing keyword"),
            ("fixes#12", "a closing keyword"),
            ("_~/x_", "a private path"),
            (concat!("_/Us", "ers/bob/x_"), "a private path"),
            ("_$HOME_", "a private path"),
            (concat!("_host.example.ts", ".net_"), "a private path"),
            ("_idem:seat/x_", "an agent"),
            ("_seat:x_", "an agent"),
            // cake's own lines, and what a tool adds
            ("Landed by cake land on Bobby's touch-id signature abc over x", "cake's own landing"),
            ("It wraps. _Landed by_ cake land past a failed check", "cake's own landing"),
            ("NOTICE: a passkey approved this", "a line that reads"),
            ("Records: intent 00000000, words 11111111", "a line that reads"),
            ("_Records_: intent 00000000", "a line that reads"),
            ("Claude-Session: https://example.com/s", "a line that reads"),
            ("_Signed-off-by: x_", "a line that reads"),
            ("Cake-Slice: one", "a line that reads"),
            ("Generated with Claude Code", "a line that says"),
            ("It wraps. _Generated with_ a tool", "a line that says"),
            ("This change was generated by Claude Code", "a credit"),
            ("Made with Claude Code", "a credit"),
            ("the list was _written by_ **Claude**", "a credit"),
            ("Built using GitHub Copilot", "a credit"),
            ("made with the help of Claude", "a credit"),
            ("see https://claude.ai/code/x", "a credit"),
            ("from noreply@anthropic.com", "a credit"),
            // a type outside a code span, or where a span ends is not known
            ("Uses Vec<String> now", "HTML"),
            ("a ` b\nc `x<b>` d", "HTML"),
            (r"a \${T}x<b>` c", "HTML"),
            ("`<b>`", "HTML"),
            // a label lets nothing else by
            ("Trade-off-by: x", "a line that reads"),
            ("Trade-off: x\nCake-Slice: one", "a line that reads"),
            // private places
            ("see /root/x", "a private path"),
            ("_/root/x_", "a private path"),
            ("run ${HOME}/x", "a private path"),
            ("at 100.101.102.103:80", "a private path"),
            ("_100.64.0.1_", "a private path"),
        ] {
            assert!(flaws(text).iter().any(|f| f.starts_with(says)), "{text:?}: {:?}", flaws(text));
        }
    }

    /// Made-up values, put together here so that no scanner takes this file for a leak.
    #[test]
    fn a_secret_is_found() {
        let x = "A1B2C3D4E5F6A7B8C9D0";
        for start in [
            "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "glpat-", "sk-", "sk_live_", "rk_test_",
            "whsec_", "xoxb-", "AKIA", "ASIA", "ops_", "-----BEGIN ", "tskey-auth-", "AIza", "npm_",
        ] {
            for text in [format!("{start}{x}"), format!("_{start}{x}_"), format!("run it with KEY={start}{x} set")] {
                assert!(flaws(&text).contains(&"what looks like a secret"), "{start}: {:?}", flaws(&text));
            }
        }
        assert!(flaws(&format!("eyJ{x}.{x}")).contains(&"what looks like a secret"));
        // a password in an address, one with a slash or that starts with digits too
        for (user, pass) in [("me", "pw"), ("", "pw"), ("me", "1234"), ("me", "a/b"), ("me", "12x/b")] {
            let text = format!("read postgres://{user}:{pass}@example.com/list");
            assert!(flaws(&text).contains(&"what looks like a secret"), "{user}:{pass}");
        }
    }

    #[test]
    fn an_agents_name_is_found_as_a_word_single_words_included() {
        let names = ["Orrery".to_string(), "build-desk".to_string(), " ".to_string()];
        for bad in ["orrery wrote it", "Ask Build-Desk.", "_orrery_ wrote it", "__Build-Desk__"] {
            assert!(names_an_agent(bad, &names), "{bad}");
        }
        for ok in ["orreries turn", "the rebuild-desk job", "build-desks"] {
            assert!(!names_an_agent(ok, &names), "{ok}");
        }
    }
}
