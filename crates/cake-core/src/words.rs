//! Pull request text from a typed record. A `pr-words` record holds the words of one pull request and
//! names the intent they speak for; with that intent, the slice's place in its stack and the
//! repository's own template boxes it makes one checked [`PullRequest`], and the title, the description
//! and the commit messages are views of it. Text that may not be public is refused, never rewritten.
//!
//! A repository asks for this with [`CONFIG`] on its wip; one without it is served as before.
//! `docs/derived-prs.md` has the rules.

use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};

use crate::derive::Place;
use crate::qual::{Pin, Record};
use crate::{safe, tree::git};

/// The types of both schemas, made when cake is built.
#[allow(clippy::all, dead_code)]
mod record {
    typify_macro::import_types!(schema = "schema/pr-words-v1.json");
}
#[allow(clippy::all, dead_code)]
mod object {
    typify_macro::import_types!(schema = "schema/pull-request-v1.json");
}
pub use object::PullRequest;
pub use record::PrWords;

/// Where cake's schemas are named: the full form, for a schema's own `$id`.
const SCHEMAS: &str = "https://idem.is/schema/bdelanghe/cake/";
/// The same place in the short form, for a record's type: a qual never holds an `https://idem.is`
/// URL. The type is hashed into the record's id, so once a real record exists this never changes.
const TYPES: &str = "idem:schema/bdelanghe/cake/";
const WORDS_V1: &str = "pr-words/v1";
/// The file that asks for this, beside the plan: `record = "pr-words/v1"`.
pub const CONFIG: &str = "cake/live/pr-text.toml";

/// How a description's last line starts: landing knows typed words by it.
pub const RECORDS: &str = "Records: intent ";

/// Qualifier's envelope, in the order an id hashes it.
const ENVELOPE: [&str; 8] =
    ["metabox", "type", "subject", "issuer", "issuer_type", "created_at", "id", "body"];

/// Whether the wip has [`CONFIG`].
pub fn opted(repo: &Path, wip: &str) -> Result<bool> {
    let there = git(repo, &["ls-tree", "--full-tree", "--name-only", wip, "--", CONFIG], &[], None)?;
    Ok(!there.trim().is_empty())
}

/// [`opted`], or `None` when `wip` is not here: no such ref or commit, or no repository. One that is here
/// and cannot be read is an error.
pub fn opted_here(repo: &Path, wip: &str) -> Result<Option<bool>> {
    // git takes any full id for one that resolves, so an id is looked up as a commit
    let id = wip.len() >= 40 && wip.bytes().all(|b| b.is_ascii_hexdigit());
    let name = if id { format!("{wip}^{{commit}}") } else { wip.to_string() };
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", "--quiet", &name])
        .env("LC_ALL", "C")
        .output()
        .context("run git")?;
    let said = String::from_utf8_lossy(&o.stderr);
    match o.status.code() {
        Some(0) => opted(repo, wip).map(Some),
        Some(1) => Ok(None),
        Some(128) if said.contains("not a git repository") => Ok(None),
        _ => bail!("git cannot say whether {wip} is here: {}", said.trim()),
    }
}

/// The type of a words record.
pub fn record_type() -> String {
    format!("{TYPES}{WORDS_V1}")
}

/// `v` as JSON with every object's keys sorted and no spaces. With ASCII keys and no numbers this is
/// RFC 8785.
pub fn canonical(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let of = |k: &String| format!("{}:{}", json!(k), canonical(&m[k]));
            format!("{{{}}}", keys.into_iter().map(of).collect::<Vec<_>>().join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(canonical).collect::<Vec<_>>().join(",")),
        _ => v.to_string(),
    }
}

/// `object` in its canonical form, and that form's SHA-256: what a dry run shows and a person can check.
pub fn sealed(object: &Value) -> (String, String) {
    let text = canonical(object);
    let sum = crate::pins::sha256(&text);
    (text, sum)
}

/// A record's line in Qualifier's own form, carrying `id`.
fn line(v: &Value, id: &str) -> String {
    let of = |k: &&str| match *k {
        "id" => Some(format!("\"id\":{}", json!(id))),
        k => v.get(k).map(|x| format!("\"{k}\":{}", canonical(x))),
    };
    format!("{{{}}}", ENVELOPE.iter().filter_map(of).collect::<Vec<_>>().join(","))
}

/// A record's id as Qualifier makes it: BLAKE3 of its line with the id empty.
pub fn record_id(v: &Value) -> String {
    blake3::hash(line(v, "").as_bytes()).to_hex().to_string()
}

/// A new words record's line. `body` is checked by [`House::load`], as every record is.
pub fn new_line(subject: &str, issuer: &str, issuer_type: &str, created_at: &str, body: &Value) -> String {
    let v = json!({
        "metabox": "1", "type": record_type(), "subject": subject, "issuer": issuer,
        "issuer_type": issuer_type, "created_at": created_at, "body": body,
    });
    line(&v, &record_id(&v))
}

/// Every `.qual` file of the working tree, name and text.
pub fn on_disk(repo: &Path) -> Result<Vec<(String, String)>> {
    let ls = ["ls-files", "--cached", "--others", "--exclude-standard", "--", ":(glob)**/.qual"];
    let names = git(repo, &ls, &[], None)?;
    names.lines().map(|n| Ok((n.to_string(), std::fs::read_to_string(repo.join(n))?))).collect()
}

/// A new words record: the `.qual` file that holds the intent `body` references, the record's line,
/// and its words, checked as every reader checks them. `quals` are the files as they are now.
/// `issuer_type` is what the caller says it is: there is no default, so none is ever claimed for them.
pub fn write(
    quals: &[(String, String)],
    issuer: &str,
    issuer_type: &str,
    created_at: &str,
    body: &Value,
) -> Result<(String, String, Text), String> {
    let id = body["references"].as_str().unwrap_or("");
    let all: Vec<&str> = quals.iter().map(|(_, t)| t.as_str()).collect();
    let mut records = crate::qual::parse(&all.join("\n"));
    records.retain(|r| r.id == id);
    let none = || match id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        true => format!("no .qual file here has a live intent {id}"),
        false => "its references is not an intent's id (64 hex characters)".to_string(),
    };
    let intent = records.first().ok_or_else(none)?;
    let (file, _) = quals
        .iter()
        .find(|(_, t)| crate::qual::parse(t).iter().any(|r| r.id == id))
        .ok_or_else(none)?;
    let new = new_line(&intent.subject, issuer, issuer_type, created_at, body);
    let mut then = quals.to_vec();
    then.push(("the new record".into(), new.clone()));
    let house = House::load(&format!("record = \"{WORDS_V1}\""), &then, "");
    let slice = crate::qual::purpose_slug(&intent.summary);
    let text = house.text(&slice, &[intent.file.clone()], &records)?;
    Ok((file.clone(), new, text))
}

const WORDS_SCHEMA: &str = include_str!("../schema/pr-words-v1.json");
const OBJECT_SCHEMA: &str = include_str!("../schema/pull-request-v1.json");

/// Which field of `v` breaks which rule of `schema`, said in the schema's own words: a field it does not
/// have is not named, and no value is shown. Asked only once the schema's type has refused `v`.
fn misfit(schema: &str, v: &Value) -> String {
    let schema: Value = serde_json::from_str(schema).expect("cake was built with this schema");
    let (Some(fields), Some(v)) = (schema["properties"].as_object(), v.as_object()) else {
        return "it is not an object".into();
    };
    if v.keys().any(|k| !fields.contains_key(k)) {
        return "it has a field its schema does not".into();
    }
    let mut needs = schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str);
    if let Some(k) = needs.find(|k| !v.contains_key(*k)) {
        return format!("it has no {k}");
    }
    fields
        .iter()
        .find_map(|(k, rule)| Some(format!("its {k} breaks its schema's {}", broken(rule, v.get(k)?)?)))
        .unwrap_or_else(|| "it does not fit its schema".into())
}

/// The first of a field's rules that `x` breaks.
fn broken(rule: &Value, x: &Value) -> Option<String> {
    let kind = rule["type"].as_str().unwrap_or("");
    let is = match kind {
        "array" => x.is_array(),
        "object" => x.is_object(),
        _ => x.is_string(),
    };
    if !is {
        return Some(format!("type ({kind})"));
    }
    if let Some(items) = x.as_array() {
        return items.iter().find_map(|x| broken(&rule["items"], x));
    }
    let s = x.as_str()?;
    let long = s.chars().count() as u64;
    if rule["enum"].as_array().is_some_and(|e| !e.contains(x)) {
        return Some(format!("enum {}", rule["enum"]));
    }
    if let Some(n) = rule["minLength"].as_u64().filter(|n| long < *n) {
        return Some(format!("minLength ({n})"));
    }
    if let Some(n) = rule["maxLength"].as_u64().filter(|n| long > *n) {
        return Some(format!("maxLength ({n})"));
    }
    let p = rule["pattern"].as_str()?;
    let fits = regress::Regex::new(p).is_ok_and(|r| r.find(s).is_some());
    (!fits).then(|| format!("pattern ({p})"))
}

/// The first eight characters of an id.
fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

struct Words {
    id: String,
    subject: String,
    body: Value,
}

impl Words {
    fn str(&self, k: &str) -> &str {
        self.body[k].as_str().unwrap_or("")
    }
}

/// A slice's checked words: what its commit and its pull request both say.
#[derive(Debug, Clone, PartialEq)]
pub struct Text {
    pub title: String,
    pub why: String,
    pub summary: String,
    pub checks: Vec<String>,
    pub intent: String,
    pub words: String,
}

impl Text {
    /// What follows the title in the squash commit; the slice's own commit adds its trailer.
    pub fn commit(&self) -> String {
        format!("{}\n\n{}", self.why, self.summary)
    }

    /// Whether a word of the record or its intent is one of the operator's agent names.
    pub fn names_an_agent(&self, names: &[String]) -> bool {
        let all = [&self.title, &self.why, &self.summary].into_iter().chain(&self.checks);
        all.into_iter().any(|t| safe::names_an_agent(t, names))
    }
}

/// What an opted-in repository gives every slice: its words records and its template's boxes.
#[derive(Default)]
pub struct House {
    words: Vec<Words>,
    boxes: Vec<String>,
    /// what holds a slice: the intent it is about, or every slice when that is not known
    bad: Vec<(Option<String>, String)>,
}

impl House {
    /// `None` when the wip does not have [`CONFIG`].
    pub fn read(repo: &Path, base: &str, wip: &str) -> Result<Option<House>> {
        let names = |at: &str| git(repo, &["ls-tree", "-r", "--name-only", at], &[], None);
        let show = |at: &str, name: &str| git(repo, &["cat-file", "-p", &format!("{at}:{name}")], &[], None);
        if !opted(repo, wip)? {
            return Ok(None);
        }
        let here = names(wip)?;
        let mut quals = vec![];
        for n in here.lines().filter(|n| *n == ".qual" || n.ends_with("/.qual")) {
            quals.push((n.to_string(), show(wip, n)?));
        }
        // the template GitHub shows is the base's, in the order GitHub looks
        let there = names(base)?;
        let template = [".github/", "", "docs/"].iter().find_map(|d| {
            let want = format!("{d}pull_request_template.md");
            there.lines().find(|n| n.to_lowercase() == want)
        });
        let template = template.map(|n| show(base, n)).transpose()?.unwrap_or_default();
        Ok(Some(House::load(&show(wip, CONFIG)?, &quals, &template)))
    }

    /// The same, from text: [`CONFIG`]'s, each `.qual` file's name and text, and the template's.
    pub fn load(config: &str, quals: &[(String, String)], template: &str) -> House {
        let mut h = House::default();
        let asked: Option<toml::Table> = toml::from_str(config).ok();
        if asked != Some(toml::Table::from_iter([("record".to_string(), WORDS_V1.into())])) {
            h.bad.push((None, format!("{CONFIG} must say exactly `record = \"{WORDS_V1}\"`")));
        }
        for (name, text) in quals {
            for (i, l) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
                h.record(&format!("{name}:{}", i + 1), l);
            }
        }
        // a record replaces only words for the same intent
        for w in &h.words {
            if let Some(old) = h.words.iter().find(|o| o.id == w.str("supersedes"))
                && old.str("references") != w.str("references")
            {
                let why = format!("words record {} replaces one that speaks for another intent", short(&w.id));
                h.bad.extend([old, w].map(|x| (Some(x.str("references").to_string()), why.clone())));
            }
        }
        match boxes(template) {
            Ok(b) => h.boxes = b,
            Err(why) => h.bad.push((None, why)),
        }
        h
    }

    fn record(&mut self, at: &str, text: &str) {
        let v: Value = match serde_json::from_str(text) {
            Ok(v @ Value::Object(_)) => v,
            _ => return self.bad.push((None, format!("{at} is not a record cake can read"))),
        };
        let (kind, body, id) = (v["type"].as_str().unwrap_or(""), &v["body"], v["id"].as_str().unwrap_or(""));
        if kind.is_empty() {
            return self.bad.push((None, format!("{at} has no type")));
        }
        let long = kind.starts_with(&format!("{SCHEMAS}pr-words/"));
        if !long && !kind.starts_with(&format!("{TYPES}pr-words/")) {
            // an intent's words name it by id, so its id must be its contents' (a record with a span
            // is hashed with more than its line, and is left to Qualifier)
            if body["kind"] == "intent" && body.get("span").is_none() && record_id(&v) != id {
                self.bad.push((Some(id.to_string()), format!("{at}: the intent's id is not its contents'")));
            }
            return;
        }
        let shape = || serde_json::from_value::<PrWords>(body.clone()).err().map(|_| misfit(WORDS_SCHEMA, body));
        let has = |k: &str| v[k].as_str().is_some_and(|s| !s.trim().is_empty());
        let extra = v.as_object().is_some_and(|m| m.keys().any(|k| !ENVELOPE.contains(&k.as_str())));
        let why = if long {
            Some(format!("its type must be the short form, `{}`", record_type()))
        } else if kind != record_type() {
            Some("a version of pr-words this cake does not know".to_string())
        } else if extra {
            Some("a field its id does not cover".to_string())
        } else if record_id(&v) != id {
            Some("its id is not its contents'".to_string())
        } else if let Some(k) = ["issuer", "issuer_type", "created_at"].into_iter().find(|k| !has(k)) {
            Some(format!("it has no {k}"))
        } else if !matches!(v["issuer_type"].as_str(), Some("human" | "ai")) {
            Some("its issuer_type must be human or ai".to_string())
        } else {
            shape()
        };
        match why {
            Some(why) => {
                let about = body["references"].as_str().map(str::to_string);
                self.bad.push((about, format!("{at}: {why}")));
            }
            None if self.words.iter().any(|w| w.id == id) => {}
            None => self.words.push(Words {
                id: id.to_string(),
                subject: v["subject"].as_str().unwrap_or("").to_string(),
                body: body.clone(),
            }),
        }
    }

    /// The checked words of `slice`, which changes `files`, or why it is held.
    pub fn text(&self, slice: &str, files: &[String], records: &[Record]) -> Result<Text, String> {
        let (intents, _) = crate::qual::for_slice(slice, files, records);
        let ours = |id: &str| intents.iter().find(|i| i.id == id);
        let about = |b: &&(Option<String>, String)| b.0.as_deref().is_none_or(|id| ours(id).is_some());
        if let Some((_, why)) = self.bad.iter().find(about) {
            return Err(why.clone());
        }
        let live = move || self.words.iter().filter(move |w| !self.words.iter().any(|n| n.str("supersedes") == w.id));
        let mine: Vec<(&Words, &&Record)> =
            live().filter_map(|w| Some((w, ours(w.str("references"))?))).collect();
        let (w, intent) = match mine[..] {
            [one] => one,
            [] => return Err(self.no_words(&intents, live(), records)),
            _ => return Err(format!("{} live words records; one must replace the others", mine.len())),
        };
        if w.subject != intent.subject {
            return Err(format!("words record {} and its intent have different subjects", short(&w.id)));
        }
        let change = w.str("change");
        for t in intent.tags.iter().filter_map(|t| t.strip_prefix("change:")) {
            if t == "breaking" {
                return Err("its intent is tagged change:breaking, which has no words yet".into());
            }
            if t != change {
                return Err(format!("its words say {change} and its intent's tag says another change"));
            }
        }
        if intent.summary.is_empty() {
            return Err("its intent has no summary".into());
        }
        let mut summary = intent.summary.clone();
        if !summary.ends_with(['.', '!', '?']) {
            summary.push('.');
        }
        let checks: Vec<String> = w.body["checks"]
            .as_array()
            .map(|a| a.iter().filter_map(|c| c.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        for (what, text) in [("title", w.str("title")), ("why", w.str("why")), ("summary", summary.as_str())]
            .into_iter()
            .chain(checks.iter().map(|c| ("checks", c.as_str())))
        {
            let mut found = safe::flaws(text);
            if text.contains('\n') {
                found.push("more than one line");
            }
            if !found.is_empty() {
                return Err(format!("its {what} has {}", found.join(", ")));
            }
        }
        let text = Text {
            title: format!("{change}({}): {}", w.str("scope"), w.str("title")),
            why: w.str("why").into(),
            summary,
            checks,
            intent: intent.id.clone(),
            words: w.id.clone(),
        };
        // the parts together, as each commit has them: the squash's title ends with its number
        ready("commit message", &format!("{} (#1)\n\n{}", text.title, text.commit()))?;
        Ok(text)
    }

    /// [`House::text`] with its intent's pin, once the commit it names is seen to hold the record.
    pub fn pinned(
        &self,
        repo: &Path,
        slice: &str,
        files: &[String],
        records: &[Record],
    ) -> Result<(Text, Vec<Pin>), String> {
        let text = self.text(slice, files, records)?;
        let intent: Vec<&Record> = records.iter().filter(|r| r.id == text.intent).collect();
        let pins = crate::qual::pins(&intent);
        crate::qual::verify_pins(repo, &pins).map_err(|e| format!("{e:#}"))?;
        Ok((text, pins))
    }

    /// Why there are no words, with the likeliest cause: `--snapshot` keeps the words and folds away
    /// the intent they name.
    fn no_words<'a>(
        &self,
        intents: &[&Record],
        mut live: impl Iterator<Item = &'a Words>,
        records: &[Record],
    ) -> String {
        let why = match intents.first() {
            None => "it has no intent record".to_string(),
            Some(i) => format!("its intent {} has no words record ({})", short(&i.id), record_type()),
        };
        let gone = |w: &&Words| !records.iter().any(|r| r.id == w.str("references"));
        let same = |w: &&Words| intents.is_empty() || intents.iter().any(|i| i.subject == w.subject);
        match live.find(|w| gone(w) && same(w)) {
            None => why,
            Some(w) => format!(
                "{why}. Words record {} speaks for intent {}, which is gone: it was replaced, or `qualifier compact --snapshot` folded it away. Record the intent again, then words for it",
                short(&w.id),
                short(w.str("references"))
            ),
        }
    }

    /// The pull request of a slice with these words at `place`, checked as a whole.
    pub fn pull_request(&self, slice: &str, text: &Text, place: &Place) -> Result<Value, String> {
        let mut o = json!({
            "schema": format!("{SCHEMAS}pull-request/v1"),
            "title": text.title, "why": text.why, "summary": text.summary, "checks": text.checks,
            "boxes": self.boxes, "labels": ["cake"], "stack": { "into": place.into },
            "slice": slice, "intent": text.intent, "words": text.words,
        });
        if let Some(a) = &place.above {
            o["stack"]["above"] = json!(a);
        }
        if serde_json::from_value::<PullRequest>(o.clone()).is_err() {
            return Err(format!("its pull request: {}", misfit(OBJECT_SCHEMA, &o)));
        }
        ready("description", &description(&o))?;
        Ok(o)
    }
}

fn ready(what: &str, text: &str) -> Result<(), String> {
    match safe::acts(text)[..] {
        [] => Ok(()),
        ref found => Err(format!("its {what} has {}", found.join(", "))),
    }
}

/// A pull request's description.
pub fn description(o: &Value) -> String {
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let list = |k: &str| o[k].as_array().into_iter().flatten().map(s).collect::<Vec<_>>();
    let mut parts: Vec<String> = vec!["## Why".into(), s(&o["why"]), "## What changes".into(), s(&o["summary"])];
    let checks = list("checks");
    if !checks.is_empty() {
        let checks: Vec<String> = checks.iter().map(|c| format!("- `{c}`")).collect();
        parts.push(format!("Checks it names (cake did not run them):\n\n{}", checks.join("\n")));
    }
    let boxes = list("boxes");
    if !boxes.is_empty() {
        parts.push(boxes.join("\n"));
    }
    parts.push(crate::qual::stack_line(&s(&o["stack"]["into"]), o["stack"]["above"].as_str(), &|_| None));
    parts.push(format!("{RECORDS}{}, words {}", short(&s(&o["intent"])), short(&s(&o["words"]))));
    parts.join("\n\n") + "\n"
}

static COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").expect("compiles"));
static BOX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*[-*+] \[ \] ").expect("compiles"));

/// A template's boxes, each with its continuation lines. One that is already ticked is refused: a
/// person ticks a box, for one pull request.
fn boxes(template: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = vec![];
    let mut open = false;
    for l in COMMENT.replace_all(template, "").lines().map(str::trim_end) {
        if safe::acts(l).contains(&"a ticked checkbox") {
            return Err("the repository's pull request template has a ticked box".into());
        }
        if BOX.is_match(l) {
            out.push(l.to_string());
            open = true;
        } else if open && l.starts_with([' ', '\t']) {
            *out.last_mut().expect("a box is open") += &format!("\n{l}");
        } else {
            open = false;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // their ids, and the object's hash below, were made by another program than cake
    const INTENT: &str = r#"{"metabox":"1","type":"annotation","subject":"a.txt","issuer":"mailto:t@example.com","issuer_type":"human","created_at":"2026-12-02T00:00:00Z","id":"04d90161c624d265a2f06584cad48111bcc63180681f27dfb179b631388c2f58","body":{"kind":"intent","summary":"the list shows ten rows","tags":["change:feat"]}}"#;
    const WORDS: &str = r#"{"metabox":"1","type":"idem:schema/bdelanghe/cake/pr-words/v1","subject":"a.txt","issuer":"mailto:t@example.com","issuer_type":"human","created_at":"2026-12-02T00:00:00Z","id":"f6ed50ac2b79e2a7b7f1671afc18ec1e8e715932d8d93e74cb5691af196451b9","body":{"change":"feat","checks":["just list"],"references":"04d90161c624d265a2f06584cad48111bcc63180681f27dfb179b631388c2f58","scope":"list","title":"shorten the list","why":"The list ran off the page."}}"#;

    fn house(lines: &[&str], template: &str) -> House {
        House::load("record = \"pr-words/v1\"\n", &[(".qual".into(), lines.join("\n"))], template)
    }

    fn text(lines: &[&str]) -> Result<Text, String> {
        house(lines, "").text("one", &["a.txt".into()], &crate::qual::parse(&lines.join("\n")))
    }

    /// `line` with `k` of its body set to `v`, and its id made again.
    fn with(line_: &str, k: &str, v: Value) -> String {
        let mut r: Value = serde_json::from_str(line_).unwrap();
        r["body"][k] = v;
        line(&r, &record_id(&r))
    }

    #[test]
    fn ids_and_names_are_the_ones_the_schemas_and_another_program_give() {
        for l in [INTENT, WORDS] {
            let v: Value = serde_json::from_str(l).unwrap();
            assert_eq!(record_id(&v), v["id"].as_str().unwrap());
            assert_eq!(line(&v, &record_id(&v)), l);
        }
        for (file, name) in [
            (WORDS_SCHEMA, "pr-words/v1"),
            (OBJECT_SCHEMA, "pull-request/v1"),
        ] {
            assert_eq!(serde_json::from_str::<Value>(file).unwrap()["$id"], format!("{SCHEMAS}{name}"));
        }
        let t = text(&[INTENT, WORDS]).unwrap();
        let place = Place { n: 1, m: 1, into: "main".into(), above: None };
        let o = house(&[], "<!-- - [x] no -->\n# Ask\n- [ ] signed\n").pull_request("one", &t, &place).unwrap();
        let (canon, sum) = sealed(&o);
        assert!(canon.starts_with(r#"{"boxes":["- [ ] signed"],"checks":["just list"],"intent":"04d9"#), "{canon}");
        assert_eq!(sum, "e313e7248e58e6a7173505be3a288abd5b1db2be08c3070a095f3c6345f91711");
        assert_eq!(t.commit(), "The list ran off the page.\n\nthe list shows ten rows.");
        assert_eq!(
            description(&o),
            "## Why\n\nThe list ran off the page.\n\n## What changes\n\nthe list shows ten rows.\n\n\
             Checks it names (cake did not run them):\n\n- `just list`\n\n- [ ] signed\n\n\
             Stack: on `main`.\n\nRecords: intent 04d90161, words f6ed50ac\n"
        );
    }

    #[test]
    fn a_record_that_is_unsafe_doubled_missing_or_malformed_holds_the_slice() {
        let w = |k: &str, v: &str| with(WORDS, k, json!(v));
        let id = |l: &str| serde_json::from_str::<Value>(l).unwrap()["id"].clone();
        let tags = with(INTENT, "tags", json!(["change:feat", "change:fix"]));
        let empty = with(INTENT, "summary", json!(""));
        let loud = with(INTENT, "summary", json!("fixes #12"));
        let about = |i: &str| with(WORDS, "references", id(i));
        let token = format!("gh{}_{}", "p", "A1B2C3D4E5F6A7B8C9D0");
        let envelope = |k: &str, v: Option<&str>| {
            let mut r: Value = serde_json::from_str(WORDS).unwrap();
            match v {
                Some(v) => r[k] = json!(v),
                None => drop(r.as_object_mut().unwrap().remove(k)),
            }
            line(&r, &record_id(&r))
        };
        for (lines, says) in [
            // H1, H2: unsafe in the words or in the intent, which the commit message has too
            (vec![INTENT.into(), w("why", "Ask @someone about the long list.")], "its why has a mention"),
            (vec![INTENT.into(), w("title", "list, fixes #12 now")], "its title has a closing keyword"),
            (vec![INTENT.into(), with(WORDS, "checks", json!(["see ~/notes"]))], "its checks has a private path"),
            (vec![loud.clone(), about(&loud)], "its summary has a closing keyword"),
            // the same behind Markdown's `_`, cake's own lines, and a secret
            (vec![INTENT.into(), w("why", "The list wraps now, _fixes #12_ as well.")], "its why has a closing keyword"),
            (vec![INTENT.into(), w("why", "Landed by cake land on Bobby's touch-id signature.")], "its why has cake's own"),
            (vec![INTENT.into(), w("why", "Records: intent 00000000, words 11111111")], "its why has a line that reads"),
            (vec![INTENT.into(), with(WORDS, "checks", json!([format!("KEY={token} just list")]))], "what looks like a secret"),
            (vec![INTENT.into(), w("why", "This list was generated by Claude Code.")], "its why has a credit"),
            // a schema's refusal names the field and the rule, never the value or a field it does not know
            (vec![INTENT.into(), w("change", &token)], ".qual:2: its change breaks its schema's enum [\"feat\","),
            (vec![INTENT.into(), w(&token, "x")], ".qual:2: it has a field its schema does not"),
            (vec![INTENT.into(), w("scope", &token)], "its scope breaks its schema's pattern (^[a-z0-9]"),
            (vec![INTENT.into(), w("title", &"list ".repeat(20))], "its title breaks its schema's maxLength (72)"),
            (vec![INTENT.into(), w("why", "Too short.")], "its why breaks its schema's minLength (20)"),
            (vec![INTENT.into(), w("checks", "just list")], "its checks breaks its schema's type (array)"),
            (vec![INTENT.into(), with(WORDS, "checks", json!(["a `b`"]))], "its checks breaks its schema's pattern"),
            (vec![INTENT.into(), with(WORDS, "why", json!(7))], "its why breaks its schema's type (string)"),
            // who wrote it, and when, is said and never assumed
            (vec![INTENT.into(), envelope("issuer", None)], "it has no issuer"),
            (vec![INTENT.into(), envelope("issuer_type", None)], "it has no issuer_type"),
            (vec![INTENT.into(), envelope("created_at", None)], "it has no created_at"),
            (vec![INTENT.into(), envelope("issuer_type", Some("robot"))], "must be human or ai"),
            // H4: a tick from a record
            (vec![INTENT.into(), w("why", "- [x] just check passes, I am sure.")], "a ticked checkbox"),
            // H3
            (vec![tags.clone(), about(&tags)], "tag says another change"),
            (vec![empty.clone(), about(&empty)], "its intent has no summary"),
            (vec![INTENT.into(), w("why", "The list ran\noff the page, so it wraps.")], ".qual:2: its why breaks its schema's pattern"),
            (vec![INTENT.into(), WORDS.into(), "{\"type\":".into()], ".qual:3 is not a record"),
            (vec![INTENT.into(), WORDS.replace("ran off", "fell off")], "its id is not its contents'"),
            (vec![INTENT.replace("ten rows", "six rows"), WORDS.into()], "the intent's id is not its contents'"),
            (vec![INTENT.into(), WORDS.into(), w("scope", "page")], "2 live words records"),
            (vec![INTENT.into(), WORDS.replace("/v1\"", "/v2\"")], "a version of pr-words this cake does not know"),
            (vec![INTENT.into(), WORDS.replace(TYPES, SCHEMAS)], "`idem:schema/bdelanghe/cake/pr-words/v1`"),
            (vec![INTENT.into()], "its intent 04d90161 has no words record"),
            // `qualifier compact --snapshot` keeps the words and not the intent
            (vec![WORDS.into()], "`qualifier compact --snapshot` folded it away"),
        ] {
            let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
            let why = text(&lines).unwrap_err();
            assert!(why.contains(says) && !why.contains(&token), "{says}: {why}");
        }
        let newer = with(&w("scope", "page"), "supersedes", id(WORDS));
        assert_eq!(text(&[INTENT, WORDS, &newer]).unwrap().title, "feat(page): shorten the list");
        // the repository's own files hold every slice
        let files = [(".qual".to_string(), format!("{INTENT}\n{WORDS}"))];
        for (config, template) in [("record = \"pr-words/v2\"", ""), ("record = \"pr-words/v1\"", "- [x] signed")] {
            let h = House::load(config, &files, template);
            assert!(h.text("one", &["a.txt".into()], &crate::qual::parse(&files[0].1)).is_err(), "{config}");
        }
    }

    #[test]
    fn a_new_record_is_the_line_that_is_read_back() {
        let v: Value = serde_json::from_str(WORDS).unwrap();
        let add = |body: &Value| {
            let quals = [("x/.qual".to_string(), String::new()), (".qual".to_string(), INTENT.to_string())];
            write(&quals, "mailto:t@example.com", "human", "2026-12-02T00:00:00Z", body)
        };
        let (file, new, _) = add(&v["body"]).unwrap();
        assert_eq!((file.as_str(), new.as_str()), (".qual", WORDS));
        for kind in ["", "robot"] {
            let quals = [(".qual".to_string(), INTENT.to_string())];
            let made = write(&quals, "mailto:t@example.com", kind, "2026-12-02T00:00:00Z", &v["body"]);
            assert!(made.unwrap_err().contains("issuer_type"), "{kind}");
        }
        let mut lost = v["body"].clone();
        lost["references"] = json!("0".repeat(64));
        assert!(add(&lost).unwrap_err().contains("no .qual file here has a live intent"));
        lost["references"] = json!("orrery");
        assert_eq!(add(&lost).unwrap_err(), "its references is not an intent's id (64 hex characters)");
        lost.as_object_mut().unwrap().remove("title");
        assert_eq!(misfit(WORDS_SCHEMA, &lost), "it has no title");
    }
}
