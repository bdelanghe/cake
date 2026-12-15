//! `cake serve ui`: a read-mostly HTTP server so a plan can be read, and commented on with the
//! Clax extension, in a browser (tailnet, Caddy). GET only: there are no write endpoints, writes
//! stay cake verbs behind signing.
//!
//! The pages are a cake shop, and the same rules hold on every one of them (tests/ui.rs holds each
//! route to them): one shared layout (`shell`: the awning, the sign with its doors, one `<h1>`);
//! at most `TARGET_BUDGET` links on a screen, the sign's doors included; every link, image,
//! drawing and navigation named for a screen reader; no link to an address the server does not
//! answer; always more, never how many: whatever does not fit one screen is one turn of a rotary
//! away, and nothing is hidden behind a toggle. The owners of the repositories are the bakers.
//! One page is a document and not a screen: a slice's own page carries the pull request's text,
//! which is as long as it is, so that page scrolls.
//!
//! Pages: `/` (`?baker=<owner>`, `&page=<n>`) the shop window: the cake of the day (the first
//! thing that needs him, drawn at its grandest, almost no words) and the baker's cakes, each
//! drawn (`ui/art.rs`: a cake is built from a hash of its name) and each one link to its own
//! screen; `/attention` (`?baker=<owner>` for one baker's) what waits on his hand, all on one
//! screen, every word to see, each card naming who baked it; `/how` how cake
//! works; `/bakers` every baker; `/c/<owner>/<name>` a cake that is not a configured target,
//! from the shop snapshot; `/t/N` a configured cake: iced or not, its slices (each a pull
//! request card) and its drift from GitHub; `/t/N/s/ID` one slice, as a pull request (its title and
//! number, state, qualifier, selector, the diff they derive, drift); `/t/N/fridge`; `/t/N/pins`.
//! Every page follows the Clax page contract: a `<title>`, CSS tokens on `:root` with a dark mode,
//! an explicit body background, phone width.
//!
//! Each target page is built by running the cake verbs themselves in the wip's clone (`show`,
//! `serve pr --dry-run`), so the UI can never disagree with them. It makes no GitHub calls of its
//! own, for any page, the shop window included: drift is read from the last snapshot of what
//! GitHub holds, `<plan dir>/github.pulls.json` (GET .../pulls?state=open) and `.stacks.json`
//! (GET .../stacks), exactly the files `serve pr --update --open/--stacks` read; the shop window
//! is read from `<targets dir>/shop-<owner>.json`, exactly what `cake shop --owner <owner> --out
//! shop-<owner>.json` writes (a cron or `cake watch`-style job runs it; this page never does). An
//! owner with no such file, or one `cake shop` could not fully write, says so in words and still
//! shows that owner's configured targets.
//!
//! The same data is there for agents and scripts, read-only (GET and HEAD, like everything here):
//! `GET /api/` lists the endpoints; `/api/t/<n>` is exactly what `cake show --json` prints for
//! target n; `/api/shop` (`?baker=<owner>` for one) is built from the same shelf the shop window
//! shows, and `/api/attention` from the same `needs()`, each marked `hand` when it waits on his
//! hand and so is one the attention page lists. `GET /events` is
//! server-sent events: the `/api/shop` body on connect, and again only when it changes, from one
//! watcher shared by all subscribers. Each screen also registers read-only WebMCP tools
//! (`cake_shop`, `cake_show`, `cake_attention`) through `document.modelContext` (or
//! `navigator.modelContext`); each description names the CLI command that prints the same thing.
//!
//! `/api/pipeline` is every target's `cake show --pipeline` records, the schema Changeling reads,
//! each numbered by the revision that last changed it: `?since=<seq>` gives only the later ones.
//! `/events` also sends each record revised after `?since=<seq>` (or `Last-Event-ID`) as a
//! `pipeline` event whose id is its seq; its WebMCP tool is `cake_pipeline`.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use cake_core::{cut::Cut, pins::Pins};
use serde_json::Value;

use crate::mascots;
use crate::watch::{Targets, Wip};

pub(crate) mod art;
use art::{Look, PrState, SliceState};

/// Where a page's diff and review links go, and whether `/how` hands off to Changeling. Only
/// [`Links::Changeling`] (the default) names a tailnet address; the other two are for a crawl that
/// is published (site/build.sh, site/build-live.sh).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Links {
    /// the targets file's Changeling: the default
    Changeling,
    /// `--demo`: no diff or review link at all (made-up repos that GitHub does not have)
    None,
    /// `--public`: links to the compare and pull request views on github.com, for public repos
    GitHub,
}

pub struct Ui {
    pub cake: String,
    pub targets: Targets,
    /// Host header values (lowercased, without port) accepted besides loopback names.
    pub allow_hosts: Vec<String>,
    /// The targets file's own directory: where `shop-<owner>.json` is looked for. `None` when the
    /// targets file has no parent to speak of (it was given as a bare filename).
    pub shop_dir: Option<PathBuf>,
    /// Where the diff and review links go (see [`Links`]).
    pub links: Links,
    /// Slice pages by (target, slice) and a digest of everything they are made from.
    cache: Mutex<HashMap<(usize, String), (String, String)>>,
    /// The slow verb runs (`show`, `serve pr --dry-run`) every page and `/api` request shares.
    runs: Runs,
    /// How long a request waits for a run: [`VERB_WAIT`] (a test shortens it).
    wait: Duration,
    active: AtomicUsize,
    /// `/events` subscribers. One watcher (`watch_shop`) feeds all of them.
    events: Mutex<Events>,
    /// Whether the one watcher has been started (it starts with the first subscriber).
    watching: AtomicBool,
    /// The pipeline records, numbered (see [`Pipeline`]).
    pipeline: Mutex<Pipeline>,
}

/// One event for an `/events` subscriber: the `/api/shop` body (its digest the id), or one
/// pipeline record (its seq the id).
#[derive(Clone)]
enum Ev {
    Shop(String, String),
    Pipeline(u64, String),
}

/// Every target's `cake show --pipeline` records, each numbered by the revision that last changed
/// it. The numbers start at the time this shop started, in milliseconds, so a seq an earlier run
/// handed out is below all of this run's and gets the whole snapshot.
struct Pipeline {
    start: u64,
    seq: u64,
    /// by key: the target it came from, its seq, the record
    by_key: HashMap<String, (usize, u64, Value)>,
}

impl Pipeline {
    fn new() -> Pipeline {
        let start = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Pipeline { start, seq: start, by_key: HashMap::new() }
    }

    /// The seq a reader's `since` stands for in this run: 0 (everything) when it is none, or one
    /// this run never handed out.
    fn since(&self, since: Option<&str>) -> u64 {
        since
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|s| *s >= self.start && *s <= self.seq)
            .unwrap_or(0)
    }

    /// The records revised after `since`, oldest revision first; `repo` narrows to one repository.
    fn after(&self, since: u64, repo: Option<&str>) -> Vec<(u64, Value)> {
        let mut v: Vec<(u64, Value)> = self
            .by_key
            .values()
            .filter(|(_, s, r)| {
                *s > since && repo.is_none_or(|w| r["key"].as_str().is_some_and(|k| k.starts_with(&format!("{w}:"))))
            })
            .map(|(_, s, r)| (*s, r.clone()))
            .collect();
        v.sort_by_key(|(s, _)| *s);
        v
    }
}

/// What the one `/events` watcher last saw, and who is listening.
#[derive(Default)]
struct Events {
    /// The `/api/shop` body last seen and its digest, once the watcher has read one.
    last: Option<(String, String)>,
    subscribers: Vec<mpsc::Sender<Ev>>,
}

/// The slow verb runs, by (the wip's directory, the verb): a verb such as `show` on a big wip
/// takes minutes, and a request that ran its own copy of it piled one more process on every reload
/// and held its connection until then (GET /api/t/0 hung). So per (wip, verb) at most one run goes
/// at a time, its last answer is kept, and a request waits for it only [`VERB_WAIT`].
type Runs = Arc<(Mutex<HashMap<(PathBuf, String), Run>>, Condvar)>;

#[derive(Default)]
struct Run {
    /// The digest of what the run asked for last is made from (the verb's arguments, the wip
    /// commit among them, and the plan, lock, pins and GitHub snapshot).
    wanted: String,
    /// The last run that answered: its digest and value. An earlier one is served, said to be
    /// earlier, while the run for what is wanted now goes.
    done: Option<(String, Value)>,
    /// The last run that failed: its digest and why. Not kept as an answer, so asking again retries.
    failed: Option<(String, String)>,
    /// The digest of the run going now.
    going: Option<String>,
    /// The digest of the last run that ended, answered or failed: a page built from it is
    /// settled, a failure included (the page says the failure; waiting would not change it).
    ended: Option<String>,
}

/// How long a request waits for a verb's run before it is answered without it: with the last
/// answer, said to be earlier, or, when there has been none, a 503 to ask again.
/// Four seconds, so the page built after it and the proxy in front stay under six. The wait is the
/// request's, not each verb's: a page that asks for two verbs waits for both together
/// ([`REQUEST_DEADLINE`]).
const VERB_WAIT: Duration = Duration::from_secs(4);

thread_local! {
    /// When the request this thread is answering stops waiting for verbs: set once per request
    /// ([`Ui::begin_request`]), so every verb a page asks for shares one wait. `None` (no request,
    /// as in a test) gives each verb [`Ui::wait`] of its own.
    static REQUEST_DEADLINE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// The error of a verb whose run is still going and has no earlier answer to give.
#[derive(Debug)]
struct Pending;

impl std::fmt::Display for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("still being worked out; ask again in a few seconds")
    }
}

impl std::error::Error for Pending {}

/// How often the watcher looks at the shop. It sends only when what it sees has changed.
const WATCH_EVERY: Duration = Duration::from_secs(2);

/// Where a cached page gets its wip commit and snapshot age put in (those age without the page changing).
const PROVENANCE: &str = "<!--provenance-->";
const MAX_CONNECTIONS: usize = 16;
const MAX_REQUEST_BYTES: u64 = 8192;

/// A `--listen` address must be loopback: the pages are a read of the plans, never for the network.
pub fn check_loopback(addr: &str) -> Result<()> {
    use std::net::ToSocketAddrs;
    let mut any = false;
    for a in addr
        .to_socket_addrs()
        .with_context(|| format!("--listen {addr}"))?
    {
        any = true;
        if !a.ip().is_loopback() {
            bail!("--listen {addr}: not a loopback address; reach it through Caddy or tailscale serve");
        }
    }
    if !any {
        bail!("--listen {addr}: resolves to nothing");
    }
    Ok(())
}

/// Whether a Host header names this machine itself (DNS rebinding sends another name).
fn host_ok(host: &str, allow: &[String]) -> bool {
    let h = host.trim().to_ascii_lowercase();
    let name = match h.strip_prefix('[') {
        Some(rest) => format!("[{}", rest.split(']').next().unwrap_or("")) + "]",
        None => h.split(':').next().unwrap_or("").to_string(),
    };
    name == "localhost"
        || name.ends_with(".localhost")
        || name == "127.0.0.1"
        || name == "[::1]"
        || allow.iter().any(|a| *a == name)
}

pub(crate) fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// What a page says when a cake command fails for a target: one plain sentence naming the part that is
/// missing and, where the cause is one a person can act on, that cause. The command's own output (a git
/// error, a path, a stack of contexts) is never put on the page: it goes to this server's stderr, the
/// service's log, for whoever keeps it.
pub(crate) fn plain_error(what: &str, e: &dyn std::fmt::Display) -> String {
    let why = plain_why(what, e);
    format!(
        "<p class=\"bad\">{} cannot be shown right now: {why}.</p>",
        esc(what)
    )
}

/// The plain sentence `plain_error` and the JSON replies share: the cause a person can act on, never
/// the command's own output (that goes to stderr, the service's log).
fn plain_why(what: &str, e: &dyn std::fmt::Display) -> &'static str {
    let text = format!("{e:#}");
    eprintln!("{what}: {text}");
    if text.contains("bad object") || text.contains("unknown revision") {
        // a commit the clone has not fetched, or a base the plan misnames: both read the same from here
        "the plan names a commit or branch this target's clone does not have"
    } else if text.contains("No such file or directory") {
        "a file, directory or program this target needs is not where it is expected"
    } else {
        "cake could not read this target"
    }
}

/// A ref as a URL path: its slashes stay (Changeling and GitHub read `wip/x` as written), every
/// byte outside the unreserved set is percent-encoded.
fn ref_path(r: &str) -> String {
    r.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A link to the diff of `branch` in Changeling: against `base` when one is known, else against
/// the repository's default branch (Changeling's compare with the base left out). `repo` is
/// `owner/name`. The link text names the repository, so a list of them reads apart. `at` is where
/// Changeling is (the targets file's `changeling`; it serves GitHub's paths under `/gh`): unset,
/// there is no link.
pub(crate) fn changeling_diff(at: Option<&str>, repo: &str, base: Option<&str>, branch: &str) -> Option<String> {
    let spec = match base {
        Some(b) => format!("{}...{}", ref_path(b), ref_path(branch)),
        None => ref_path(branch),
    };
    Some(format!(
        "<a href=\"{}/gh/{}/compare/{spec}\"><span class=\"vh\">{} {} </span>diff in Changeling</a>",
        esc(at?.trim_end_matches('/')),
        ref_path(repo),
        esc(repo),
        esc(branch)
    ))
}

/// One side of a difference, in words: never the raw JSON value.
fn diff_word(v: &Value) -> String {
    match v {
        Value::String(s) if s.is_empty() => "nothing".into(),
        Value::String(s) => s.clone(),
        Value::Null => "nothing".into(),
        Value::Bool(b) => b.to_string(),
        v => v.to_string(),
    }
}

/// The same difference, in full, for the slice page: a `body` difference shows both whole texts
/// (never truncated), anything else states both sides in words.
pub(crate) fn diff_detail(d: &Value) -> String {
    let field = d["field"].as_str().unwrap_or("?");
    if field == "body" {
        return format!(
            "<p>body differs between cake and GitHub.</p><p class=\"muted\">cake's text:</p><pre>{}</pre><p class=\"muted\">GitHub's text:</p><pre>{}</pre>",
            esc(d["cake"].as_str().unwrap_or("")),
            esc(d["github"].as_str().unwrap_or(""))
        );
    }
    format!(
        "<p>{}: cake has {}; GitHub has {}.</p>",
        esc(field),
        esc(&diff_word(&d["cake"])),
        esc(&diff_word(&d["github"]))
    )
}

/// The stylesheet every page serves: the design tokens, then the shop's own rules. The tokens live
/// in `design/tokens.json` (the single source of truth) and are generated to `design/tokens.css`;
/// `ui.css` beside this file holds the layout and the component rules and types in no colour,
/// radius, border, tap size, text size or font of its own: every one is a token (its one
/// `@font-face` only loads the face the `--round` token names, Nunito). Dark mode swaps
/// only ink, icing, page, muted, bad and ok; a layer colour's own fill, and the dark-ink text and
/// outlines on it (`--on-layer`), stay the same in both themes, which keeps them at or above WCAG
/// AA, so text is never white on a layer colour. Sizes are in rem, so the pages follow the
/// reader's own text size.
pub(crate) const CSS: &str = concat!(include_str!("../../../design/tokens.css"), include_str!("ui.css"));

/// The brand images the pages use (assets/, cut from the sticker sheet), served from the binary:
/// the favicon, the mark, and the status marks (lock = pinned, check = iced, snowflake = fridge);
/// and the one font, Nunito (assets/fonts, SIL OFL), for the `--round` token.
const ASSETS: &[(&str, &str, &[u8])] = &[
    ("favicon-32.png", "image/png", include_bytes!("../../../assets/favicon-32.png")),
    ("apple-touch-icon.png", "image/png", include_bytes!("../../../assets/apple-touch-icon.png")),
    ("mark.svg", "image/svg+xml", include_bytes!("../../../assets/mark.svg")),
    ("wordmark-shop.svg", "image/svg+xml", include_bytes!("../../../assets/wordmark-shop.svg")),
    ("wordmark-shop-dark.svg", "image/svg+xml", include_bytes!("../../../assets/wordmark-shop-dark.svg")),
    ("mark-pinned.png", "image/png", include_bytes!("../../../assets/mark-pinned.png")),
    ("mark-iced.png", "image/png", include_bytes!("../../../assets/mark-iced.png")),
    ("mark-fridge.png", "image/png", include_bytes!("../../../assets/mark-fridge.png")),
    // the --round face (ui.css's @font-face): Nunito's Latin subset, every weight in one variable file
    ("fonts/nunito-latin-wght.woff2", "font/woff2", include_bytes!("../../../assets/fonts/nunito-latin-wght.woff2")),
];

/// The bytes and content type at `path` (`/assets/<name>`, or the `/favicon.ico` browsers ask for
/// unprompted).
fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    let name = match path {
        "/favicon.ico" => "favicon-32.png",
        p => p.strip_prefix("/assets/")?,
    };
    ASSETS.iter().find(|(n, _, _)| *n == name).map(|(_, ct, b)| (*ct, *b))
}

/// Alt text for the cake mark where it stands alone (assets/README.md keeps the same text for the
/// README and docs). On the sign it is decoration: the shop's name is beside it.
pub(crate) const MARK_ALT: &str = "cake: a slice of rainbow layer cake with white icing and sprinkles";

/// A brand image at some CSS class (`mark`, inline with text, or `mark-lg`), with its own alt text.
pub(crate) fn mark_img(class: &str, file: &str, alt: &str) -> String {
    format!("<img class=\"{class}\" src=\"/assets/{file}\" alt=\"{alt}\">")
}

/// A status mark with its own alt text (a screen reader says what the picture is; the word beside
/// it says what it means).
pub(crate) fn mark(file: &str, alt: &str) -> String {
    mark_img("mark", file, alt)
}

/// Every page's `<head>`: the Clax page contract (a `<title>`, the tokens on `:root` with a dark
/// mode, an explicit body background, phone width) and the favicons.
fn head(title: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><link rel=\"icon\" type=\"image/svg+xml\" href=\"/assets/mark.svg\"><link rel=\"icon\" type=\"image/png\" href=\"/assets/favicon-32.png\"><link rel=\"apple-touch-icon\" href=\"/assets/apple-touch-icon.png\"><title>{}</title><style>{CSS}</style></head>",
        esc(title)
    )
}

/// How a page is dressed, beyond the layout every page shares.
#[derive(Clone, Copy, Default)]
struct Dress {
    /// the `<h1>` is there for a screen reader and the outline, but not drawn: the screen says the
    /// same thing in pictures (the open door on the sign)
    quiet: bool,
    /// confetti falls once when the page opens (never for a reader who asked for reduced motion)
    party: bool,
}

/// The shop's name on the sign: the README's wordmark with "shop" set in the same lettering
/// (assets/make-wordmark-shop.ts makes both inks from assets/wordmark.svg), a sticker slapped on
/// the upper left corner over the awning, with a pop of sprinkles (Bobby 2026-12-12: "this can be
/// smaller like a sticker that is in ther upper left"). The sticker is cream in either theme, so
/// CSS shows the light ink on it; a screen reader hears "cake shop" once. Nothing in the sticker
/// takes a click: the doors on the awning beside it stay reachable.
fn sign_name() -> String {
    let mut burst = String::from("<span class=\"burst\" aria-hidden=\"true\">");
    for i in 0..12 {
        burst += &format!("<i style=\"--i:{i}\"></i>");
    }
    burst += "</span>";
    format!(
        "<p class=\"name\"><img class=\"wordmark ink-light\" src=\"/assets/wordmark-shop.svg\" alt=\"cake shop\"><img class=\"wordmark ink-dark\" src=\"/assets/wordmark-shop-dark.svg\" alt=\"cake shop\">{burst}</p>"
    )
}

/// The one layout every page is rendered under, an error included: sprinkles behind everything,
/// the sign (the shop's name as a sticker, and `doors`, the navigation, which is the awning),
/// then `<main>` with the page's own `<h1>` and `body`. A page with no doors still has its
/// awning, drawn and silent. `title` names the browser tab.
fn shell(title: &str, h1: &str, doors: &str, body: &str, dress: Dress) -> String {
    let mut confetti = String::new();
    if dress.party {
        confetti += "<div class=\"confetti\" aria-hidden=\"true\">";
        for i in 0..18 {
            confetti += &format!("<i style=\"--i:{i}\"></i>");
        }
        confetti += "</div>";
    }
    format!(
        "{}<body>{}{confetti}<div class=\"shop{}\"><header class=\"sign\">{}{}</header><main><h1{}>{}</h1>{body}</main></div>{WEBMCP_SCRIPT}</body></html>",
        head(title),
        art::sprinkles_svg(),
        if dress.quiet { " quiet" } else { "" },
        sign_name(),
        if doors.is_empty() { "<div class=\"awning\" aria-hidden=\"true\"></div>" } else { doors },
        if dress.quiet { " class=\"vh\"" } else { "" },
        esc(h1)
    )
}

/// A page with no doors on its sign: what a refused request gets, since the doors name the
/// bakers and a request from a foreign Host is told nothing of what is served here.
fn bare(title: &str, h1: &str, body: &str) -> String {
    shell(title, h1, "", body, Dress::default())
}

/// The most links and buttons any one screen holds, the sign's doors included.
pub const TARGET_BUDGET: usize = 12;
/// The most bakers that get a door of their own on the sign; with more, one further door leads to
/// the screen that lists them all. One fewer than before the sign held the door to all his work, so
/// the sign's most is still six doors. A shop with three bakers or fewer never used that sixth
/// door: its sign is one link longer now, and each of its screens holds one item fewer.
const BAKER_DOORS: usize = 3;
/// The pins on one screen: each is three lines.
const PINS: usize = 3;
/// The entries on one screen of a fridge: each is a selector, its state and its reason.
const FRIDGE: usize = 4;
/// The cakes on one screen of the window's shelf.
const WINDOW: usize = 3;
/// Beside the shop snapshots: `stand/<owner>/<name>.json`, the last `cake stand --all` outcome of
/// a repository that is no target of this page, kept there by the host that stands the shop's
/// rows (`stood`).
pub const STAND_DIR: &str = "stand";
/// The pull requests listed on the screen of a cake with no wip; past them, "And more."
const OTHER_PULLS: usize = 5;
/// The slices (his open pull requests) listed on one screen of a cake that is not a configured
/// target: each may be a link, and the sign, the diff and the arrows take the rest of the budget.
const SLICES_LISTED: usize = 4;
/// How many pull requests on the counter a need names in its own sentence.
const COUNTER_NAMED: usize = 3;

/// Which door on the sign a page stands behind.
#[derive(Clone, Copy, PartialEq)]
enum Door<'a> {
    /// a screen behind this baker's door: a cake, a slice, a fridge, the pins
    Baker(&'a str),
    /// this baker's window: the page the door itself leads to
    Window(&'a str),
    Bakers,
    How,
    /// all his work on one screen (`/mine`)
    Mine,
    Nowhere,
}

/// One cake in the window: a repository with the wip branch, or one with none where his pull
/// requests are open.
struct Cake {
    /// `owner/name`
    repo: String,
    name: String,
    /// its own screen
    href: String,
    /// its slices, for the drawing (none: a whole top)
    slices: Vec<SliceState>,
    /// one plain sentence on where its slices stand
    line: String,
}

/// One thing that needs him, about one cake.
pub(crate) struct Need {
    /// which rule found it: the lower, the more urgent
    pub(crate) rule: u8,
    pub(crate) repo: String,
    pub(crate) name: String,
    pub(crate) href: String,
    pub(crate) slices: Vec<SliceState>,
    /// why it needs him, shouted: written in sentence case (`576 commits behind!`) so a screen reader says words, and the cake of the day's CSS shows it in capitals
    pub(crate) loud: String,
    /// a few words for the first screen
    pub(crate) short: String,
    /// the whole of it: what is wrong, and the next step
    pub(crate) what: String,
    /// whether it waits on his own hand (a signature, a word, a review). Everything else is
    /// fleet work: it shows on its cake's own screen, never under what needs him (Bobby
    /// 2026-12-12: "the UI moves what needs you to the right spot but shouldn't say it")
    pub(crate) hand: bool,
    /// the card's next action, when it has a place of its own to go: (its words, where it goes)
    pub(crate) act: Option<(String, String)>,
}

/// Every cake of one baker, what of it needs him, and how the baker was read.
struct Shelf {
    cakes: Vec<Cake>,
    needs: Vec<Need>,
    /// the day the GitHub snapshot was taken, when it records one
    observed: Option<String>,
    /// whether there is a GitHub snapshot of this baker at all
    readable: bool,
}

/// The value of `key` in a query string (`a=1&b=2`), as written. Nothing here needs decoding: a
/// baker is matched against the known names, a page is a number.
fn query_value<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v)
}

/// How a slice's state is written in the JSON the API serves.
fn slice_word(s: SliceState) -> &'static str {
    match s {
        SliceState::Served => "served",
        SliceState::Planned => "planned",
    }
}

/// A short stable digest of a body, the id of the event that carries it.
fn body_digest(body: &str) -> String {
    let mut h = DefaultHasher::new();
    body.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Which screen of a rotary a query asks for: the first when it names none, `None` for a `page`
/// that is not a number from 1 up.
fn page_no(query: &str) -> Option<usize> {
    match query_value(query, "page") {
        None => Some(1),
        Some(v) => v.parse::<usize>().ok().filter(|n| *n >= 1),
    }
}

/// What a cake with a need of this rule has, to follow "N cakes with": the kinds of need in words.
fn need_kind(rule: u8) -> &'static str {
    match rule {
        1 => "other wip branches to fold in",
        2 => "a wip behind its base",
        3 => "a plan to put right",
        4 => "slices on the counter, waiting only for your key",
        5 => "a slice cut and never served",
        _ => "something that needs you",
    }
}

/// `1 slice`, `3 slices`.
fn count(n: u64, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// The read-only WebMCP tools every screen offers an agent in the page, rendered from cake's one
/// table of operations (ops.rs): one per op with an `/api` route, each fetching it.
const WEBMCP_SCRIPT: crate::ops::WebMcpScript = crate::ops::WebMcpScript;

/// Rewrites each `<time data-local>` as the day it is in the viewer's own time zone (`1 December`).
const LOCAL_DAY_SCRIPT: &str ="<script>for(const t of document.querySelectorAll('time[data-local]')){const d=new Date(t.dateTime);if(!isNaN(d))t.textContent=d.toLocaleDateString(undefined,{day:'numeric',month:'long'})}</script>";

/// An ISO day (`2026-12-01`) as `1 December`; anything else as it is.
fn day_words(iso: &str) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let mut it = iso.get(..10).unwrap_or(iso).split('-');
    let _year = it.next();
    let month = it.next().and_then(|m| m.parse::<usize>().ok());
    let day = it.next().and_then(|d| d.parse::<u32>().ok());
    match (month, day) {
        (Some(m), Some(d)) if (1..=12).contains(&m) => format!("{d} {}", MONTHS[m - 1]),
        _ => iso.to_string(),
    }
}

/// A snapshot's time in Unix seconds: `2026-11-22T03:10:00Z` to the second, a bare day
/// (`2026-11-22`) as the last second of that day, so only a record from a later day counts as
/// newer. `None` for anything else.
fn instant(iso: &str) -> Option<u64> {
    let num = |r: std::ops::Range<usize>| iso.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    if iso.get(4..5) != Some("-") || iso.get(7..8) != Some("-") || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // days since 1970-01-01 of a civil date (Howard Hinnant's days_from_civil)
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = match iso.len() {
        10 => 86399,
        20 if iso.get(10..11) == Some("T") && iso.ends_with('Z') => {
            let (h, mi, s) = (num(11..13)?, num(14..16)?, num(17..19)?);
            h * 3600 + mi * 60 + s
        }
        _ => return None,
    };
    u64::try_from(days * 86400 + secs).ok()
}

/// Where a cake's slices stand, in one sentence.
fn slices_line(slices: &[SliceState]) -> String {
    let all = slices.len() as u64;
    let served = slices.iter().filter(|s| **s == SliceState::Served).count() as u64;
    if all == 0 {
        "No slices yet: the whole wip is in the fridge.".to_string()
    } else if served == 0 {
        format!("{} planned, none served yet.", count(all, "slice"))
    } else if served == all && all == 1 {
        "Its one slice is served.".to_string()
    } else if served == all {
        "Every slice is served.".to_string()
    } else {
        format!("{served} of {all} slices served.")
    }
}

/// The address of screen `p` of the rotary at `base` (an address as it goes in an `href`, with
/// or without a query). The first screen is `base` itself.
fn screen(base: &str, p: usize) -> String {
    if p <= 1 {
        base.to_string()
    } else if base.contains('?') {
        format!("{base}&amp;page={p}")
    } else {
        format!("{base}?page={p}")
    }
}

/// A rotary's arrows, like the turning cake display at a diner: one on to the next screen when
/// there is `more`, one back when this is not the first. Always more, never how many. `what`
/// names what turns (`cakes by empathic`): each arrow is a round button with an arrow drawn on it
/// and its whole name for a screen reader (`More cakes by empathic`). The navigation itself is
/// named for what it is (`Other screens`), not with the words of one of its links, so the
/// landmark and the link are not heard as the same thing twice, and the name is as true on a
/// later screen, where the first link leads back. Nothing at all when there is one screen.
pub(crate) fn rotary(base: &str, page_no: usize, more: bool, what: &str) -> String {
    if page_no <= 1 && !more {
        return String::new();
    }
    let what = esc(what);
    let mut s = String::from("<nav class=\"rotary\" aria-label=\"Other screens\">");
    if page_no > 1 {
        s += &format!(
            "<a class=\"arrow\" href=\"{}\">{}<span class=\"vh\">Earlier {what}</span></a>",
            screen(base, page_no - 1),
            art::arrow_svg(false)
        );
    }
    if more {
        s += &format!(
            "<a class=\"arrow next\" href=\"{}\"><span class=\"vh\">More {what}</span>{}</a>",
            screen(base, page_no + 1),
            art::arrow_svg(true)
        );
    }
    s + "</nav>"
}

/// What sets the cake of the day apart, in words, for a screen reader: it matches the drawing.
const DAY_LOOK: &str = "The cake of the day wears a crown, with sparkles all around.";

/// What the name under a shout is the name of. A wip that is behind (rule 2) or whose plan is
/// not right (rule 3) is about the wip of that repository, not about the repository, and the page
/// says so before the name. Other wip branches beside it (rule 1) are about the repository's
/// branches, so there the name stands alone: "Too many wips! the wip of" would contradict itself.
fn day_kind(n: &Need) -> &'static str {
    if n.rule == 2 || n.rule == 3 { "<span class=\"day-kind\">the wip of </span>" } else { "" }
}

/// Who baked a cake: the owner of its repository (`bdelanghe` for `bdelanghe/cake`). Every card
/// of something that needs him names it, since the cards of every baker meet on `/attention`.
fn baker_of(repo: &str) -> &str {
    repo.split('/').next().unwrap_or(repo)
}

/// The cake of the day: the first thing that needs him, its own cake with a crown on and
/// sparkles around it, under why it needs him, shouted, as big as the screen allows, with almost no
/// other words to see: the cake's name and a few words. The whole of it is one link to the screen
/// that says everything. That link's name for a screen reader is one short line: the shout, the
/// name, the few words and where it leads. The full sentence, with the drawing told in words, is
/// a paragraph after the link that describes it (`aria-describedby`), so a list of links stays
/// short and nothing is lost. With nothing that needs him, a cake and three words, and no link.
/// Under the name it says who baked it, and it leads to what needs him from that baker only, so
/// the window of one baker never opens onto another baker's cake.
pub(crate) fn day_html(need: Option<&Need>) -> String {
    let mut s = String::from(
        "<section class=\"day\" aria-labelledby=\"day\"><h2 id=\"day\" class=\"vh\">Cake of the day</h2>",
    );
    s += &match need {
        Some(n) => format!(
            "<a class=\"feature\" href=\"/attention?baker={}\" aria-describedby=\"day-more\">{}<span class=\"words\"><span class=\"day-loud\">{}</span>{kind}<span class=\"day-name\">{}</span><span class=\"day-by\">baked by {}</span><span class=\"vh\">: </span><span class=\"day-short\">{}</span><span class=\"vh\">. Open what needs you.</span></span></a><p id=\"day-more\" class=\"vh\">{} {} {}</p>",
            ref_path(baker_of(&n.repo)),
            art::cake_svg(&n.slices, &Look::epic(&n.repo), "cake-art epic"),
            esc(&n.loud),
            esc(&n.name),
            esc(baker_of(&n.repo)),
            esc(&n.short),
            esc(&n.what),
            DAY_LOOK,
            esc(&art::cake_told(&n.slices, &Look::epic(&n.repo))),
            kind = day_kind(n)
        ),
        None => format!(
            "<div class=\"feature\">{}<span class=\"words\"><span class=\"day-loud\">{}</span><span class=\"day-short\">Nothing needs you.</span><span class=\"vh\"> {} {}</span></span></div>",
            art::cake_svg(&[], &Look::epic("cake shop"), "cake-art epic"),
            "All caught up!",
            DAY_LOOK,
            esc(&art::cake_told(&[], &Look::epic("cake shop")))
        ),
    };
    s + "</section>"
}

/// The foot of a page read from GitHub snapshots, when one of them is old: how old the oldest is,
/// and that a fresh reading has been asked for when one was. Small and muted, in the page's own
/// footer under everything else, so it never lies over a drawing; a polite status for a screen
/// reader. Nothing when no snapshot behind the page is old. `old`: (baker, its snapshot's age,
/// whether a fresh one was asked for), from `ask_fresh`.
fn read_note<'a>(old: impl Iterator<Item = &'a (String, std::time::Duration, bool)>) -> String {
    let (mut oldest, mut asked, mut any) = (0u64, false, false);
    for (_, age, ask) in old {
        oldest = oldest.max(age.as_secs() / 60);
        asked |= *ask;
        any = true;
    }
    if !any {
        return String::new();
    }
    let age = if oldest < 120 { count(oldest, "minute") } else { count(oldest / 60, "hour") };
    let ask = if asked { " A fresh reading has been asked for." } else { "" };
    format!(
        "<footer class=\"read-note\"><p class=\"muted small\" role=\"status\">What GitHub showed here was read {age} ago, so it may be behind.{ask}</p></footer>"
    )
}

/// An age in whole words (`45 seconds`, `15 days`): a screen reader says `15d` as "fifteen d".
fn age(secs: u64) -> String {
    match secs {
        0..=119 => count(secs, "second"),
        120..=7199 => count(secs / 60, "minute"),
        7200..=172799 => count(secs / 3600, "hour"),
        _ => count(secs / 86400, "day"),
    }
}

/// A digest of parts, each length-prefixed so no two lists of parts collide.
fn digest(parts: &[String]) -> String {
    let mut s = String::new();
    for p in parts {
        s += &format!("{}:{p}", p.len());
    }
    cake_core::pins::sha256(&s)
}

/// What the GitHub snapshot (`GET .../pulls?state=open`, written by `cake fetch`) holds of one
/// pull request. It holds the title, draft flag and requested reviewers of every one; a checks
/// verdict and mergeability only when the snapshot's entry carries `mergeable_state` (the
/// single-PR shape), which the list `cake fetch` writes does not. Anything not held is `None`, and
/// the page says "not fetched" rather than guess.
struct Pr {
    number: u64,
    url: String,
    /// GitHub's title with the stack counter (`1/3 `) taken off
    title: String,
    /// the counter, `n` of `m`, when the title carries one
    stack: Option<(usize, usize)>,
    draft: bool,
    merged: bool,
    reviewers: Vec<String>,
    merge_state: Option<String>,
    /// the PR's head commit, as the snapshot recorded it
    head_sha: String,
}

impl Pr {
    fn of(p: &Value) -> Pr {
        let full = p["title"].as_str().unwrap_or("");
        let (stack, title) = match full.split_once(' ') {
            Some((c, rest)) => match c.split_once('/') {
                Some((n, m)) => match (n.parse::<usize>(), m.parse::<usize>()) {
                    (Ok(n), Ok(m)) => (Some((n, m)), rest),
                    _ => (None, full),
                },
                None => (None, full),
            },
            None => (None, full),
        };
        Pr {
            number: p["number"].as_u64().unwrap_or(0),
            url: p["html_url"].as_str().unwrap_or("").to_string(),
            title: title.to_string(),
            stack,
            draft: p["draft"] == true,
            merged: p["merged_at"].as_str().is_some(),
            reviewers: p["requested_reviewers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|u| u["login"].as_str())
                .map(String::from)
                .collect(),
            merge_state: p["mergeable_state"].as_str().map(String::from),
            head_sha: p["head"]["sha"].as_str().unwrap_or("").to_string(),
        }
    }

    fn state(&self) -> PrState {
        if self.merged {
            PrState::Merged
        } else if self.merge_state.as_deref() == Some("unstable") {
            PrState::Failing
        } else if self.draft {
            PrState::Draft
        } else {
            PrState::Open
        }
    }

    /// The checks, in words; "checks not fetched" when the snapshot holds no verdict.
    fn checks(&self) -> &'static str {
        match self.merge_state.as_deref() {
            Some("unstable") => "checks failing",
            Some("clean" | "has_hooks") => "checks passing",
            _ => "checks not fetched",
        }
    }

    /// Whether it merges cleanly, when the snapshot says.
    fn conflicts(&self) -> Option<&'static str> {
        match self.merge_state.as_deref() {
            Some("dirty") => Some("merge conflicts"),
            Some("unknown") | None => None,
            Some(_) => Some("no merge conflicts"),
        }
    }
}

/// `word` with its first letter capitalised.
fn cap(word: &str) -> String {
    let mut c = word.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// Files with their added and removed lines, as a PR's files list: a total, then one row a file.
/// The counts use the real minus sign, and each is read as a sign and a number.
fn file_list<'a>(files: impl Iterator<Item = (&'a str, u64, u64)>) -> String {
    let files: Vec<_> = files.collect();
    if files.is_empty() {
        return "<p class=\"muted\">No changed lines.</p>".to_string();
    }
    let (a, r) = files.iter().fold((0, 0), |(a, r), f| (a + f.1, r + f.2));
    let mut b = format!(
        "<div class=\"card\"><p>{}, <span class=\"plus\">+{a}</span> <span class=\"minus\">\u{2212}{r}</span></p><ul class=\"files\" role=\"list\">",
        count(files.len() as u64, "file")
    );
    for (p, a, r) in files {
        b += &format!(
            "<li><code>{}</code><span><span class=\"plus\">+{a}</span> <span class=\"minus\">\u{2212}{r}</span></span></li>",
            esc(p)
        );
    }
    b + "</ul></div>"
}

/// A link to review pull request `n` of `repo` (`owner/name`) in Changeling, which serves GitHub's
/// paths under `/gh`. `at` is where Changeling is (the targets file's `changeling`): unset, there
/// is no link.
pub(crate) fn changeling_pr(at: Option<&str>, repo: &str, n: u64) -> Option<String> {
    Some(format!(
        "<a class=\"review\" href=\"{}/gh/{}/pull/{n}\">Review in Changeling<span class=\"vh\"> PR {n}</span></a>",
        esc(at?.trim_end_matches('/')),
        ref_path(repo)
    ))
}

/// A pull request card from plain values: the list item `Ui::card` writes for a slice, and what
/// the `slice-card` part shows (`parts.rs`), so a story and the page are the same markup. `href`
/// is the slice's own screen, already escaped; `pr` is the pull request's number and its checks in
/// words, `None` for a slice that is only planned; `review` is the link to review it, or nothing.
pub(crate) fn pr_card(href: &str, state: PrState, pr: Option<(u64, &str)>, title: &str, pinned: bool, review: &str) -> String {
    let mut words = vec![state.word()];
    if let Some((_, checks)) = pr {
        words.push(checks);
    }
    if pinned {
        words.push("pinned");
    }
    let badges: String = words
        .iter()
        .enumerate()
        .map(|(k, x)| {
            format!(
                "<span class=\"badge{}\">{x}<span class=\"vh\">,</span></span>",
                if k == 0 { " state" } else { "" }
            )
        })
        .collect();
    let num = pr.map_or_else(String::new, |(number, _)| {
        format!(
            "<span class=\"pr-num\"><span aria-hidden=\"true\">#</span><span class=\"vh\">PR </span>{number}<span class=\"vh\">,</span></span>"
        )
    });
    format!(
        "<li><a class=\"slice pr st-{}\" href=\"{href}\">{}{num}<span class=\"badges\">{badges}</span><span class=\"slice-name\">{}</span></a>{review}</li>",
        state.word(),
        art::pr_sticker(state),
        esc(title)
    )
}

/// The compare view of `branch` (against `base` when known) on github.com, for [`Links::GitHub`].
fn github_diff(repo: &str, base: Option<&str>, branch: &str) -> String {
    let spec = match base {
        Some(b) => format!("{}...{}", ref_path(b), ref_path(branch)),
        None => ref_path(branch),
    };
    format!(
        "<a href=\"https://github.com/{}/compare/{spec}\"><span class=\"vh\">{} {} </span>diff on GitHub</a>",
        ref_path(repo),
        esc(repo),
        esc(branch)
    )
}

impl Ui {
    /// The diff link for `branch` of `repo`, wherever [`Ui::links`] says they go.
    fn diff_link(&self, repo: &str, base: Option<&str>, branch: &str) -> Option<String> {
        match self.links {
            Links::Changeling => {
                changeling_diff(self.targets.changeling.as_deref(), repo, base, branch)
            }
            Links::None => None,
            Links::GitHub => Some(github_diff(repo, base, branch)),
        }
    }

    /// The review link for pull request `n` of `repo`, wherever [`Ui::links`] says they go.
    fn review_link(&self, repo: &str, n: u64) -> Option<String> {
        match self.links {
            Links::Changeling => changeling_pr(self.targets.changeling.as_deref(), repo, n),
            Links::None => None,
            Links::GitHub => Some(format!(
                "<a class=\"review\" href=\"https://github.com/{}/pull/{n}\">Review on GitHub<span class=\"vh\"> PR {n}</span></a>",
                ref_path(repo)
            )),
        }
    }

    fn wip(&self, i: usize) -> Result<&Wip> {
        self.targets
            .wips
            .get(i)
            .with_context(|| format!("no target {i}"))
    }

    /// The wip's rev in its clone, read locally (no fetch): the local <branch> first (it is what
    /// the plan in `dir`, a working tree, was cut against), else origin/<branch>. Never `HEAD`:
    /// as the sha of the commit, so the pages and the cache say exactly which one.
    fn rev(&self, w: &Wip) -> Result<String> {
        for cand in [w.branch.clone(), format!("origin/{}", w.branch)] {
            let o = Command::new("git")
                .current_dir(&w.clone)
                .args(["rev-parse", "-q", "--verify", &format!("{cand}^{{commit}}")])
                .output()?;
            if o.status.success() {
                return Ok(String::from_utf8_lossy(&o.stdout).trim().to_string());
            }
        }
        bail!("{}: neither {0} nor origin/{0} exists in {}", w.branch, w.clone.display())
    }

    /// One line saying what a page is a view of: the wip commit and the snapshot's age. The dot
    /// between the two is for the eye only; a screen reader hears a full stop there instead.
    fn provenance(&self, w: &Wip) -> String {
        let sha = self.rev(w).unwrap_or_default();
        let snap = match self.snapshot(w).and_then(|(p, _)| std::fs::metadata(p).ok()) {
            Some(m) => match m.modified().ok().and_then(|t| SystemTime::now().duration_since(t).ok()) {
                Some(a) => format!("GitHub snapshot {} old", age(a.as_secs())),
                None => "GitHub snapshot from the future".into(),
            },
            None => "no GitHub snapshot (cake fetch writes it)".into(),
        };
        format!(
            "wip commit <code>{}</code><span class=\"vh\">.</span> <span aria-hidden=\"true\">·</span> {}",
            esc(sha.get(..12).unwrap_or("?")),
            esc(&snap)
        )
    }

    /// A cake verb's `--json` answer for the wip, shared (see [`Runs`]): this run's, or when it is
    /// not done within [`VERB_WAIT`] the last one's, or a [`Pending`] error when there is none.
    fn verb(&self, w: &Wip, verb: &[&str]) -> Result<Value> {
        self.shared(w, verb).map(|(v, _)| v)
    }

    /// As [`Ui::verb`], with whether the answer is a run of what is wanted now (`true`) or an
    /// earlier one's (`false`).
    fn shared(&self, w: &Wip, verb: &[&str]) -> Result<(Value, bool)> {
        let args = self.verb_args(w, verb)?;
        let rd = |p: PathBuf| std::fs::read_to_string(p).unwrap_or_default();
        let d = &w.dir;
        let key = digest(&[
            args.join("\0"),
            rd(d.join("plan.toml")),
            rd(d.join("cake.lock")),
            rd(d.join("cake.pins")),
            rd(d.join("github.pulls.json")),
            rd(d.join("github.stacks.json")),
        ]);
        let slot = (w.dir.clone(), verb.join(" "));
        let (lock, cv) = &*self.runs;
        let mut runs = lock.lock().map_err(|_| anyhow::anyhow!("cake {}: a run panicked", verb.join(" ")))?;
        let own = Instant::now() + self.wait;
        let deadline = REQUEST_DEADLINE.with(|d| d.get()).map_or(own, |d| d.min(own));
        loop {
            let run = runs.entry(slot.clone()).or_default();
            run.wanted = key.clone();
            if let Some((k, v)) = &run.done
                && *k == key
            {
                return Ok((v.clone(), true));
            }
            if let Some((k, e)) = &run.failed
                && *k == key
                && run.going.is_none()
            {
                // said once, to the request that waited for it; the next request runs it again
                let e = e.clone();
                run.failed = None;
                bail!("{e}");
            }
            if run.going.is_none() {
                run.going = Some(key.clone());
                let (all, cake, args, slot, key) = (self.runs.clone(), self.cake.clone(), args.clone(), slot.clone(), key.clone());
                std::thread::spawn(move || {
                    let got = run_json(&cake, &args);
                    let (lock, cv) = &*all;
                    if let Ok(mut runs) = lock.lock() {
                        let run = runs.entry(slot).or_default();
                        run.going = None;
                        run.ended = Some(key.clone());
                        match got {
                            Ok(v) => run.done = Some((key, v)),
                            Err(e) => run.failed = Some((key, e)),
                        }
                    }
                    cv.notify_all();
                });
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return match &run.done {
                    Some((_, v)) => Ok((v.clone(), false)),
                    None => Err(Pending.into()),
                };
            }
            runs = cv
                .wait_timeout(runs, left)
                .map_err(|_| anyhow::anyhow!("cake {}: a run panicked", verb.join(" ")))?
                .0;
        }
    }

    /// Start the wait of the request this thread answers: every verb it asks for from now shares
    /// one [`Ui::wait`].
    fn begin_request(&self) {
        REQUEST_DEADLINE.with(|d| d.set(Some(Instant::now() + self.wait)));
    }

    /// Whether every shared run the wip's pages asked for last answered what was wanted: a page
    /// built while one was still going, or from an earlier answer, is not kept.
    fn settled(&self, w: &Wip) -> bool {
        let Ok(runs) = self.runs.0.lock() else { return false };
        runs.iter()
            .filter(|((dir, _), _)| *dir == w.dir)
            .all(|(_, r)| r.going.is_none() && r.ended.as_ref() == Some(&r.wanted))
    }

    /// The arguments of a cake verb for the wip, `--json` and the wip's own files included.
    fn verb_args(&self, w: &Wip, verb: &[&str]) -> Result<Vec<String>> {
        let d = &w.dir;
        let s = |p: PathBuf| p.to_string_lossy().to_string();
        let mut a: Vec<String> = verb.iter().map(|x| x.to_string()).collect();
        a.extend([
            "--json".into(),
            "--repo".into(),
            s(w.clone.clone()),
            "--wip".into(),
            self.rev(w)?,
            "--plan".into(),
            s(d.join("plan.toml")),
            "--lock".into(),
            s(d.join("cake.lock")),
            "--pins".into(),
            s(d.join("cake.pins")),
        ]);
        Ok(a)
    }

    /// What `cake fetch --out github.pulls.json --stacks github.stacks.json` wrote beside the plan.
    fn snapshot(&self, w: &Wip) -> Option<(PathBuf, Option<PathBuf>)> {
        let (pulls, stacks) = (w.dir.join("github.pulls.json"), w.dir.join("github.stacks.json"));
        pulls
            .is_file()
            .then(|| (pulls, stacks.is_file().then_some(stacks)))
    }

    /// `serve pr --dry-run`: the derived bodies and, with a snapshot, the drift.
    fn served(&self, w: &Wip) -> Result<(Value, bool)> {
        let snap = self.snapshot(w);
        let mut v = vec!["serve", "pr", "--github-repo", &w.repo, "--dry-run"];
        let (p, s);
        if let Some((pulls, stacks)) = &snap {
            p = pulls.to_string_lossy().to_string();
            v.extend(["--update", "--open", &p]);
            if let Some(st) = stacks {
                s = st.to_string_lossy().to_string();
                v.extend(["--stacks", &s]);
            }
        }
        Ok((self.verb(w, &v)?, snap.is_some()))
    }

    fn cut(&self, w: &Wip) -> Result<Cut> {
        Cut::parse(&std::fs::read_to_string(w.dir.join("plan.toml"))?)
    }

    fn pins(&self, w: &Wip) -> Result<Pins> {
        Pins::load(&w.dir.join("cake.pins").to_string_lossy())
    }

    /// The open PR already recorded for `id`, read from the GitHub snapshot (never a live call):
    /// its number and `html_url`, matched by the slice's own branch name. `None` when there is no
    /// snapshot, or no open PR on that branch in it.
    fn open_pr(&self, w: &Wip, cut: &Cut, id: &str) -> Option<(u64, String)> {
        self.pr(w, cut, id).map(|p| (p.number, p.url))
    }

    /// Everything the snapshot holds of the open PR for slice `id` (never a live call).
    fn pr(&self, w: &Wip, cut: &Cut, id: &str) -> Option<Pr> {
        let (pulls, _) = self.snapshot(w)?;
        let v: Value = serde_json::from_str(&std::fs::read_to_string(pulls).ok()?).ok()?;
        let head = cake_gh::head_of(cut, id);
        v.as_array()?
            .iter()
            .find(|p| p["head"]["ref"].as_str() == Some(head.as_str()) && p["state"].as_str() == Some("open"))
            .map(Pr::of)
    }

    /// How long ago the GitHub snapshot was written, in words ("15 days"); `None` without one.
    fn snapshot_age(&self, w: &Wip) -> Option<String> {
        let (pulls, _) = self.snapshot(w)?;
        let t = std::fs::metadata(pulls).ok()?.modified().ok()?;
        Some(age(SystemTime::now().duration_since(t).ok()?.as_secs()))
    }

    /// A page built from the verbs (seconds): kept until something it is made from changes (the
    /// wip commit, the plan, lock, pins or GitHub snapshot). The snapshot's age is not cached.
    fn cached(
        &self,
        i: usize,
        name: &str,
        build: impl FnOnce() -> Result<Option<String>>,
    ) -> Result<Option<String>> {
        let w = self.wip(i)?;
        let rd = |p: PathBuf| std::fs::read_to_string(p).unwrap_or_default();
        let (pulls, stacks) = (w.dir.join("github.pulls.json"), w.dir.join("github.stacks.json"));
        let key = digest(&[
            w.repo.clone(),
            self.rev(w).unwrap_or_default(),
            rd(w.dir.join("plan.toml")),
            rd(w.dir.join("cake.lock")),
            rd(w.dir.join("cake.pins")),
            rd(pulls),
            rd(stacks),
            // the doors are on every page, and a baker comes and goes with its snapshot file
            self.shop_owners().join("\n"),
        ]);
        let slot = (i, name.to_string());
        let hit = self
            .cache
            .lock()
            .ok()
            .and_then(|c| c.get(&slot).filter(|(k, _)| *k == key).map(|(_, h)| h.clone()));
        let (html, settled) = match hit {
            Some(h) => (h, true),
            None => {
                let Some(h) = build()? else { return Ok(None) };
                // a page built while a verb's run was going is a stopgap: served, never kept
                let settled = self.settled(w);
                if settled && let Ok(mut c) = self.cache.lock() {
                    c.insert(slot, (key, h.clone()));
                }
                (h, settled)
            }
        };
        let mut said = self.provenance(w);
        if !settled {
            said += "<span class=\"vh\">.</span> <span aria-hidden=\"true\">·</span> <strong>still being worked out: parts of this page are from an earlier run, or missing; reload in a little while</strong>";
        }
        Ok(Some(html.replace(PROVENANCE, &said)))
    }

    /// The page at `path`, with `query` (`baker=`, `page=`); `None` is a 404. A `page` that is not
    /// a number from 1 up is a 404 on every route.
    fn route(&self, path: &str, query: &str) -> Result<Option<String>> {
        let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
        let Some(page_no) = page_no(query) else {
            return Ok(None);
        };
        Ok(match parts.as_slice() {
            [""] => {
                self.ask_fresh();
                self.window(query, page_no)
            }
            ["attention"] => {
                let old = self.ask_fresh();
                self.attention(query, page_no, &old)
            }
            ["mine"] if page_no == 1 => {
                let old = self.ask_fresh();
                Some(self.mine(&old))
            }
            ["how"] => self.how(page_no),
            ["bakers"] => self.bakers_page(page_no),
            ["c", owner, name] => self.repo_page(owner, name, page_no),
            ["t", n] => {
                let i = self.idx(n)?;
                self.cached(i, &format!("p{page_no}"), || self.target(i, page_no))?
            }
            // a slice id may hold slashes (`pr/02-goldens-core`, as every plan served to GitHub has):
            // everything after `s/` is the id. Matching one segment only made each such link a 404.
            ["t", n, "s", id @ ..] if !id.is_empty() => {
                let i = self.idx(n)?;
                let id = id.join("/");
                self.cached(i, &format!("s/{id}"), || self.slice(i, &id))?
            }
            ["t", n, "fridge"] => self.fridge(self.idx(n)?, page_no)?,
            ["t", n, "pins"] => self.pins_page(self.idx(n)?, page_no)?,
            _ => None,
        })
    }

    /// A page that reads the shop snapshots asks for fresh ones when they are older than five minutes (shop_refresh::FLOOR)
    /// (shop_refresh.rs): it leaves a marker for the host loop, and reads nothing from GitHub
    /// itself. Every baker whose snapshot is older than five minutes (shop_refresh::FLOOR): its age, and whether a fresh
    /// reading has been asked for.
    fn ask_fresh(&self) -> Vec<(String, std::time::Duration, bool)> {
        let Some(dir) = &self.shop_dir else { return vec![] };
        let now = std::time::SystemTime::now();
        self.shop_owners()
            .into_iter()
            .filter_map(|o| crate::shop_refresh::ask_if_old(dir, &o, now).map(|(age, asked)| (o, age, asked)))
            .collect()
    }

    fn idx(&self, n: &str) -> Result<usize> {
        let i: usize = n.parse().context("target number")?;
        self.wip(i)?;
        Ok(i)
    }

    /// The owners of the configured targets (e.g. `bdelanghe`, `empathic`), each repo's `owner`
    /// before the `/`, deduplicated: the shop window shows every repo of each one with the wip
    /// branch, not only the targets already set up. After them, every other owner `cake shop` has
    /// written a snapshot for (`<shop_dir>/shop-<owner>.json`, a `[[bakehouse]]` with no target):
    /// an owner whose work is read from GitHub is a baker too. The owners of targets come first,
    /// so the baker the window opens on does not change when a snapshot appears.
    fn shop_owners(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .targets
            .wips
            .iter()
            .filter_map(|w| w.repo.split('/').next().map(str::to_string))
            .collect();
        v.sort();
        v.dedup();
        let mut read: Vec<String> = self
            .shop_dir
            .as_ref()
            .and_then(|dir| std::fs::read_dir(dir).ok())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| crate::shop_refresh::snapshot_owner(&e.file_name().to_string_lossy()))
            // GitHub logins are not case-sensitive: a target's owner is not a second baker
            .filter(|o| !v.iter().any(|t| t.eq_ignore_ascii_case(o)))
            .collect();
        read.sort();
        read.dedup();
        v.extend(read);
        v
    }

    /// `<shop_dir>/shop-<owner>.json`: exactly what `cake shop --owner <owner> --out
    /// shop-<owner>.json` writes, never read over the network here. `Err` in words, covering a
    /// missing `shop_dir`, a missing or unreadable file (no run has written one yet — the same
    /// shape as `self.snapshot` for a target's GitHub snapshot) and a malformed one.
    ///
    /// With the rows comes the snapshot's `observed` day (`None` for a file an older `cake shop`
    /// wrote, which did not record one) and the `branch` the snapshot looked for in every repo.
    #[allow(clippy::type_complexity)]
    fn shop_rows(&self, owner: &str) -> Result<(Vec<Value>, Option<String>, Option<String>), String> {
        let dir = self
            .shop_dir
            .as_ref()
            .ok_or_else(|| "no GitHub shop snapshot (cake shop --out writes one)".to_string())?;
        let path = dir.join(format!("shop-{owner}.json"));
        let text = std::fs::read_to_string(&path)
            .map_err(|_| "no GitHub shop snapshot (cake shop --out writes one)".to_string())?;
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("{path:?}: {e}"))?;
        let rows = v["repos"]
            .as_array()
            .cloned()
            .ok_or_else(|| format!("{path:?}: no repos field"))?;
        Ok((
            rows,
            v["observed_at"].as_str().or(v["observed"].as_str()).map(str::to_string),
            v["branch"].as_str().map(str::to_string),
        ))
    }

    /// The doors on the sign, the one navigation every page carries, drawn as the shop's awning
    /// (Bobby 2026-12-12: "the barkieries are the awning"): a striped panel per baker (an owner
    /// of a configured target, drawn as a face under a chef's hat beside the name, and named
    /// `Cakes by <baker>` for a screen reader, so the link says where it leads on its own) up to
    /// [`BAKER_DOORS`], one door to all the bakers when there are more, and at the awning's ends
    /// all his work (a star) and how cake works (a question mark), each named in full for a
    /// screen reader. Every baker is on the awning on every screen; `here` marks the panel the
    /// page stands behind: `aria-current="page"` when the page is the one the door leads to,
    /// `"true"` when it is a screen further in behind that door. Behind a door the page shows
    /// that baker's cakes alone; the other panels are the way to the others. The navigation is
    /// named for the shop, since it holds how cake works as well as the bakers.
    fn doors(&self, here: Door) -> String {
        let bakers = self.shop_owners();
        let mut s = String::from("<nav class=\"awning\" aria-label=\"Shop\"><ul class=\"doors\" role=\"list\">");
        // first on the sign, so it is the first link a screen reader reaches on every screen
        let at = if here == Door::Mine { " aria-current=\"page\"" } else { "" };
        s += &format!("<li><a class=\"how\" href=\"/mine\"{at}><span aria-hidden=\"true\">★</span><span class=\"vh\">All my work</span></a></li>");
        for baker in bakers.iter().take(BAKER_DOORS) {
            let at = if here == Door::Window(baker.as_str()) {
                " aria-current=\"page\""
            } else if here == Door::Baker(baker.as_str()) {
                " aria-current=\"true\""
            } else {
                ""
            };
            // a name with a drawn sign shows the sign, and keeps its real text for a screen reader
            let name = match art::lettering_svg(baker) {
                Some(sign) => format!("{sign}<span class=\"vh\">{}</span>", esc(baker)),
                None => esc(baker),
            };
            s += &format!(
                "<li><a href=\"/?baker={}\"{at}>{}<span class=\"vh\">Cakes by </span>{name}</a></li>",
                ref_path(baker),
                art::baker_svg(baker)
            );
        }
        if bakers.len() > BAKER_DOORS {
            let beyond = matches!(here, Door::Baker(b) | Door::Window(b) if !bakers.iter().take(BAKER_DOORS).any(|x| x.as_str() == b));
            let at = if here == Door::Bakers {
                " aria-current=\"page\""
            } else if beyond {
                " aria-current=\"true\""
            } else {
                ""
            };
            s += &format!("<li><a class=\"how\" href=\"/bakers\"{at}><span class=\"vh\">More bakers</span><span aria-hidden=\"true\">…</span></a></li>");
        }
        let at = if here == Door::How { " aria-current=\"page\"" } else { "" };
        s + &format!("<li><a class=\"how\" href=\"/how\"{at}><span aria-hidden=\"true\">?</span><span class=\"vh\">How it works</span></a></li></ul></nav>")
    }

    /// A page under the shared layout, with the doors on its sign.
    fn page(&self, title: &str, h1: &str, here: Door, body: &str) -> String {
        self.dressed(title, h1, here, body, Dress::default())
    }

    /// A page under the shared layout, dressed (a quiet heading, confetti).
    fn dressed(&self, title: &str, h1: &str, here: Door, body: &str, dress: Dress) -> String {
        shell(title, h1, &self.doors(here), body, dress)
    }

    /// One screen of a rotary, under the shared layout. The first screen is named as given; every
    /// later one says which screen it is after its name, in the tab's title and in the `<h1>`
    /// alike (`Cakes by empathic, screen 2`), so no two screens of a rotary are named the same to
    /// a screen reader or in a list of tabs. Which screen, never how many.
    fn paged(&self, page_no: usize, title: &str, h1: &str, here: Door, body: &str, dress: Dress) -> String {
        if page_no <= 1 {
            return self.dressed(title, h1, here, body, dress);
        }
        self.dressed(
            &format!("{title}, screen {page_no}"),
            &format!("{h1}, screen {page_no}"),
            here,
            body,
            dress,
        )
    }

    /// How many links the sign holds: never more than `BAKER_DOORS + 3` (all his work, the
    /// bakers, more bakers, how it works).
    fn door_count(&self) -> usize {
        let bakers = self.shop_owners().len();
        bakers.min(BAKER_DOORS) + usize::from(bakers > BAKER_DOORS) + 2
    }

    /// How many links of its own kind (cakes, slices, pins, bakers) one screen may list: what
    /// [`TARGET_BUDGET`] leaves after the sign's doors, the screen's `fixed` links and a rotary's
    /// two arrows. At least 1: the doors, three fixed links and two arrows are at most 11.
    fn room(&self, fixed: usize) -> usize {
        TARGET_BUDGET.saturating_sub(self.door_count() + fixed + 2).max(1)
    }

    /// The slice states of a configured target's own plan (`plan.toml` beside it): served when
    /// its GitHub snapshot holds an open pull request for the slice, else planned. `None` when
    /// the plan cannot be read.
    fn target_slices(&self, w: &Wip) -> Option<Vec<SliceState>> {
        let cut = self.cut(w).ok()?;
        Some(
            cut.slices
                .iter()
                .map(|s| {
                    if self.open_pr(w, &cut, &s.id).is_some() {
                        SliceState::Served
                    } else {
                        SliceState::Planned
                    }
                })
                .collect(),
        )
    }

    /// The cake for one row of a baker's shop snapshot; `None` for a row with no name. A
    /// configured target's slices come from its own plan here; any other repository's from the
    /// snapshot's count of the plan committed on its wip (`plan_slices`, absent from a snapshot an
    /// older `cake shop` wrote).
    fn row_cake(&self, owner: &str, r: &Value) -> Option<Cake> {
        let name = r["repo"].as_str().filter(|n| !n.is_empty())?;
        let repo = format!("{owner}/{name}");
        let target = self.targets.wips.iter().position(|w| w.repo == repo);
        let planned = target.and_then(|i| self.target_slices(&self.targets.wips[i]));
        let (slices, line) = match (planned, r["plan_slices"].as_u64()) {
            (Some(s), _) => {
                let line = slices_line(&s);
                (s, line)
            }
            (None, Some(n)) if n > 0 => (
                vec![SliceState::Planned; (n as usize).min(art::SCORES_MAX)],
                format!("{} planned in its own tree.", count(n, "slice")),
            ),
            // no plan committed on the wip: a whole cake, nothing scored
            _ if r.get("plan_slices").is_some() => (vec![], slices_line(&[])),
            // an older snapshot says nothing of a plan: a whole cake too, and no guess in the words
            _ => (vec![], "No cake plan is set up here yet.".to_string()),
        };
        let href = match target {
            Some(i) => format!("/t/{i}"),
            None => format!("/c/{}/{}", ref_path(owner), ref_path(name)),
        };
        Some(Cake {
            repo,
            name: name.to_string(),
            href,
            slices,
            line,
        })
    }

    /// The cake for configured target `i` when its baker's snapshot does not list it: only what
    /// the target itself says (its plan), nothing about where its wip stands.
    fn target_cake(&self, i: usize, w: &Wip) -> Cake {
        let slices = self.target_slices(w);
        let line = match &slices {
            Some(s) => slices_line(s),
            None => "Its plan cannot be read right now.".to_string(),
        };
        Cake {
            repo: w.repo.clone(),
            name: w.repo.split_once('/').map_or(w.repo.as_str(), |(_, n)| n).to_string(),
            href: format!("/t/{i}"),
            slices: slices.unwrap_or_default(),
            line,
        }
    }

    /// The snapshot's `no_wip` for one baker: the repositories without the wip branch where he
    /// has open pull requests (`cake shop` writes them beside `repos`). Empty for a snapshot that
    /// is missing, does not parse, or was written by an older `cake shop`, which has no such field.
    ///
    /// After them, a row made here for each repository that is in neither list, is not a configured
    /// target (whose own screen, `/t/N`, already says what it holds), and whose only work
    /// is a slice cut and never served (a named branch in the snapshot's `loose`): its name, no
    /// pull requests, and `cut`, how many such branches. Without it that work is on no shelf at all.
    fn shop_others(&self, owner: &str) -> Vec<Value> {
        let Some(snap) = self.shop_snapshot(owner) else {
            return vec![];
        };
        let mut out = snap["no_wip"].as_array().cloned().unwrap_or_default();
        let wips = snap["repos"].as_array().cloned().unwrap_or_default();
        for l in snap["loose"].as_array().into_iter().flatten() {
            let Some(name) = l["repo"].as_str().filter(|n| !n.is_empty()) else {
                continue;
            };
            let cut = l["branches"].as_array().map_or(0, Vec::len);
            let has = |rows: &[Value]| rows.iter().any(|r| r["repo"].as_str() == Some(name));
            let target = self.targets.wips.iter().any(|w| w.repo == format!("{owner}/{name}"));
            if cut == 0 || target || has(&out[..]) || has(&wips[..]) {
                continue;
            }
            out.push(serde_json::json!({ "repo": name, "pulls": [], "cut": cut }));
        }
        out
    }

    /// A baker's whole snapshot, as `cake shop` wrote it; `None` when it is missing or is not JSON.
    fn shop_snapshot(&self, owner: &str) -> Option<Value> {
        let dir = self.shop_dir.as_ref()?;
        let text = std::fs::read_to_string(dir.join(format!("shop-{owner}.json"))).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// One of the lists `cake shop` writes beside `repos` in a baker's snapshot (`no_wip`,
    /// `loose`, `eaten`). Empty for a snapshot that is missing, does not parse, or has no such list.
    fn shop_list(&self, owner: &str, key: &str) -> Vec<Value> {
        self.shop_snapshot(owner).and_then(|v| v[key].as_array().cloned()).unwrap_or_default()
    }

    /// What a baker's snapshot says of repository `name` beyond its open slices, in words: the
    /// slices on the counter (its `counter`: pull requests that wait only on his key), the
    /// slices cut and never served (its `loose` branches: pushed, ahead, no pull request) and the
    /// slices eaten lately (its `eaten`: his merged pull requests). A few of each, then "And
    /// more."; where the snapshot itself could not read everything, that there may be more.
    /// Empty when the snapshot has neither for this repository. `listed` says the screen has
    /// already listed his open pull requests one by one (a repository with no wip, which marks
    /// the ones on the counter there), so the counter is a sentence here and not a second list.
    fn cut_and_eaten(&self, owner: &str, name: &str, listed: bool) -> String {
        let Some(snap) = self.shop_snapshot(owner) else {
            return String::new();
        };
        let here = |v: &&Value| v["repo"].as_str() == Some(name);
        let mut b = String::new();
        // on the counter first: of everything here it is the one thing only he can move
        if let Some(c) = snap["counter"].as_array().into_iter().flatten().find(here) {
            let numbers: Vec<u64> = c["numbers"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
            if !numbers.is_empty() {
                let each = if numbers.len() == 1 {
                    "It is ready, with every check passed, and waits only for your key."
                } else {
                    "Each is ready, with every check passed, and waits only for your key."
                };
                b += &format!("<p>{} on the counter. {each}</p>", count(numbers.len() as u64, "slice"));
                if !listed {
                    // the wip's row holds his open pull requests: a number gets its title from there
                    let row = snap["repos"].as_array().into_iter().flatten().find(here);
                    let pulls: Vec<&Value> = row.and_then(|r| r["pulls"].as_array()).into_iter().flatten().collect();
                    b += "<ul>";
                    for n in numbers.iter().take(OTHER_PULLS) {
                        let title = pulls.iter().find(|p| p["number"].as_u64() == Some(*n)).and_then(|p| p["title"].as_str());
                        b += &match title.filter(|t| !t.is_empty()) {
                            Some(t) => format!("<li>Pull request {n}: {}.</li>", esc(t)),
                            None => format!("<li>Pull request {n}.</li>"),
                        };
                    }
                    b += "</ul>";
                }
                if !listed && numbers.len() > OTHER_PULLS {
                    b += "<p>And more.</p>";
                } else if c["more"] == true {
                    b += "<p>There may be more.</p>";
                }
            }
        }
        if let Some(l) = snap["loose"].as_array().into_iter().flatten().find(here) {
            let named: Vec<&Value> = l["branches"].as_array().into_iter().flatten().collect();
            if !named.is_empty() {
                b += &format!(
                    "<p>{} cut and never served. Each is a branch that is pushed and ahead of the default branch, with no pull request.</p><ul>",
                    count(named.len() as u64, "slice")
                );
                for br in named.iter().take(OTHER_PULLS) {
                    b += &format!(
                        "<li>Branch {}: {} ahead, last commit {}.</li>",
                        esc(br["name"].as_str().unwrap_or("")),
                        count(br["ahead_by"].as_u64().unwrap_or(0), "commit"),
                        esc(&day_words(br["last_commit"].as_str().unwrap_or("")))
                    );
                }
                b += "</ul>";
                if named.len() > OTHER_PULLS {
                    b += "<p>And more.</p>";
                } else if l["more"] == true {
                    b += "<p>There may be more: this repository has more branches than were read.</p>";
                }
            }
            let older = l["older"].as_u64().unwrap_or(0);
            if older > 0 {
                let and = if named.is_empty() { "" } else { "And " };
                b += &format!("<p>{and}{} cut longer ago and never served.</p>", count(older, "slice"));
            }
        }
        let eaten: Vec<&Value> = snap["eaten"].as_array().into_iter().flatten().filter(here).collect();
        if !eaten.is_empty() {
            b += &format!(
                "<p>{} eaten lately. Each is a pull request of yours that was merged in the last few days.</p><ul>",
                count(eaten.len() as u64, "slice")
            );
            for e in eaten.iter().take(OTHER_PULLS) {
                b += &format!(
                    "<li>Pull request {}: {}, merged {}.</li>",
                    e["number"].as_u64().unwrap_or(0),
                    esc(e["title"].as_str().unwrap_or("")),
                    esc(&day_words(e["merged"].as_str().unwrap_or("")))
                );
            }
            b += "</ul>";
            if eaten.len() > OTHER_PULLS {
                b += "<p>And more.</p>";
            } else if snap["eaten_more"] == true {
                b += "<p>There may be more: not every merged pull request was read.</p>";
            }
        }
        b
    }

    /// The cake for a repository with no wip: its slices are his open pull requests there, each
    /// one served (a pull request is a slice out of the cake, whether or not a plan cut it).
    /// A row with no pull request but with `cut` (see [`Self::shop_others`]) is a whole cake: nothing
    /// is out of it yet, and its line says what was cut and never served.
    /// `None` for a row with no name, or with neither.
    fn other_cake(owner: &str, r: &Value) -> Option<Cake> {
        let name = r["repo"].as_str().filter(|n| !n.is_empty())?;
        let open = r["pulls"].as_array().map_or(0, Vec::len);
        let cut = r["cut"].as_u64().unwrap_or(0);
        if open == 0 && cut == 0 {
            return None;
        }
        let line = if open > 0 {
            format!("{} open, and no wip here.", count(open as u64, "pull request"))
        } else {
            format!("{} cut and never served, no pull request open, and no wip here.", count(cut, "slice"))
        };
        Some(Cake {
            repo: format!("{owner}/{name}"),
            name: name.to_string(),
            href: format!("/c/{}/{}", ref_path(owner), ref_path(name)),
            slices: vec![SliceState::Served; open.min(art::SCORES_MAX)],
            line,
        })
    }

    /// `/c/<owner>/<name>` for a repository with no wip: the cake drawn, and his open pull
    /// requests there in words, the first [`OTHER_PULLS`] of them. Read from the snapshot's
    /// `no_wip`, and its `loose` for a repository that has neither; `None` (a 404) when neither
    /// holds the repository.
    fn other_page(&self, owner: &str, name: &str) -> Option<String> {
        let others = self.shop_others(owner);
        let r = others.iter().find(|r| r["repo"].as_str() == Some(name))?;
        let c = Self::other_cake(owner, r)?;
        let mut b = format!(
            "<div class=\"stand\">{}<div>",
            art::cake_svg(&c.slices, &Look::of(&c.repo), "cake-art big")
        );
        if let Some(d) = r["description"].as_str().filter(|d| !d.is_empty()) {
            b += &format!("<p>{}</p>", esc(d));
        }
        b += &format!("<p>{}</p>", esc(&c.line));
        let mut pulls: Vec<&Value> = r["pulls"].as_array().into_iter().flatten().collect();
        // a cake whose only work was cut and never served has no pull request to list
        if !pulls.is_empty() {
            b += "<p>Its slices are your open pull requests:</p><ul>";
        }
        // the ones that wait only on his key say so, where they are listed
        let counter = self.shop_list(owner, "counter");
        let plated: Vec<u64> = counter
            .iter()
            .find(|c| c["repo"].as_str() == Some(name))
            .and_then(|c| c["numbers"].as_array())
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect();
        // and come first, so the few that are listed are the ones only he can move
        pulls.sort_by_key(|p| !p["number"].as_u64().is_some_and(|n| plated.contains(&n)));
        for p in pulls.iter().take(OTHER_PULLS) {
            let state = if p["draft"] == true {
                "still in draft"
            } else if p["number"].as_u64().is_some_and(|n| plated.contains(&n)) {
                "ready for review, on the counter"
            } else {
                "ready for review"
            };
            b += &format!(
                "<li>Pull request {}: {}, {state}.</li>",
                p["number"].as_u64().unwrap_or(0),
                esc(p["title"].as_str().unwrap_or(""))
            );
        }
        if !pulls.is_empty() {
            b += "</ul>";
        }
        if pulls.len() > OTHER_PULLS {
            b += "<p>And more.</p>";
        }
        b += &self.cut_and_eaten(owner, name, true);
        b += "</div></div>";
        Some(self.page(
            &format!("cake shop: {}", c.repo),
            &format!("The {} cake", c.repo),
            Door::Baker(owner),
            &b,
        ))
    }

    /// The last stand of a configured target whose record is kept (`stand = true` or a
    /// `stand_record`), for the snapshot's wip branch (any branch when the snapshot names none):
    /// the record `cake watch` overwrites each pass, at the entry's `stand_record` or beside the
    /// plan. `None` when no such entry exists, or its record is missing, does not parse, or carries
    /// no time.
    ///
    /// A repository with no such entry may still have been stood: a host that runs `cake stand
    /// --all` over the shop's own rows (no target of this page) keeps each outcome at
    /// `<shop_dir>/stand/<owner>/<name>.json` ([`STAND_DIR`]). That record is read the same way,
    /// and only for the wip branch it names.
    fn stood(&self, repo: &str, branch: Option<&str>) -> Option<Value> {
        let w = self.targets.wips.iter().find(|w| {
            w.repo == repo && (w.stand || w.stand_record.is_some()) && branch.is_none_or(|b| w.branch == b)
        });
        let rec = match w {
            Some(w) => crate::standing::read_record(w)?,
            None => {
                let (owner, name) = repo.split_once('/')?;
                let ok = |s: &str| !s.is_empty() && s != "." && s != ".." && !s.contains(['/', '\\']);
                if !ok(owner) || !ok(name) {
                    return None;
                }
                let at = self.shop_dir.as_ref()?.join(STAND_DIR).join(owner).join(format!("{name}.json"));
                let rec: Value = serde_json::from_str(&std::fs::read_to_string(at).ok()?).ok()?;
                if rec["repo"].as_str() != Some(repo) || branch.is_some_and(|b| rec["branch"].as_str() != Some(b)) {
                    return None;
                }
                rec
            }
        };
        rec["at"].as_u64().filter(|&t| t > 0)?;
        Some(rec)
    }

    /// What of one snapshot row needs him, each with its rule: (1) the repository has other wip
    /// branches where one belongs, (2) its wip is behind its default branch, so nothing can be
    /// served, (3) pull requests are open but the plan is not committed on the wip. (Rules 4 and 5, slices
    /// on the counter and slices cut and never served, are raised by `shelf`, from the snapshot's
    /// `counter` and `loose`, not from a row.) Rules 1 and 3
    /// read fields only a newer `cake shop` writes; an older snapshot simply raises neither.
    ///
    /// Rule 2 comes from the wip's last stand (`stood`) only when that record is newer than the
    /// snapshot (`observed`, read as the end of its day when it names only a day): then a stand cake
    /// tried and could not finish raises it, with the reason, and a stood wip raises nothing.
    /// Otherwise (no record, an unreadable one, an older one, one whose stand was only skipped
    /// because another run held the clone or the fetch failed, or a snapshot with no time) the
    /// snapshot's own rule holds: the item is raised only when the snapshot counts commits behind.
    fn row_needs(
        c: &Cake,
        branch: Option<&str>,
        observed: Option<&str>,
        r: &Value,
        stood: Option<Value>,
    ) -> Vec<Need> {
        let need = |rule: u8, loud: String, short: &str, what: String| Need {
            rule,
            repo: c.repo.clone(),
            name: c.name.clone(),
            href: c.href.clone(),
            slices: c.slices.clone(),
            loud,
            short: short.to_string(),
            what,
            hand: false,
            act: None,
        };
        let mut v = vec![];
        let base = r["default_branch"]
            .as_str()
            .filter(|d| !d.is_empty())
            .unwrap_or("its default branch");
        if r["other_wips"].as_array().is_some_and(|a| !a.is_empty()) || r["other_wips_more"] == true {
            v.push(need(
                1,
                "Too many wips!".to_string(),
                "other wip branches",
                format!(
                    "{} has other wip branches where one belongs. Next: fold them into {}.",
                    c.repo,
                    branch.unwrap_or("the one wip")
                ),
            ));
        }
        let behind = r["behind_by"].as_u64().unwrap_or(0);
        let snapshot_at = observed.and_then(instant);
        // a stand skipped because another run held the clone or the fetch failed says nothing
        // about the wip: the snapshot's own rule holds
        // A stand that could not finish also still speaks for a newer snapshot that counts exactly
        // the lag the stand saw: neither main nor origin's wip has moved since. (`cake stand --apply`
        // asks for a fresh snapshot when it ends, so a stand waiting for his signature would
        // otherwise turn back into "pending" at the next snapshot.)
        let fresh = stood.filter(|rec| {
            let newer = snapshot_at.is_some_and(|s| rec["at"].as_u64().is_some_and(|at| at > s));
            let same_lag = crate::standing::STUCK.contains(&rec["state"].as_str().unwrap_or(""))
                && behind > 0
                && rec["behind"].as_u64() == Some(behind)
                && rec["at"].as_u64().is_some_and(|at| at > 0);
            (newer || same_lag) && rec["transient"].as_str().is_none_or(str::is_empty)
        });
        if let Some(rec) = fresh {
            use crate::standing as st;
            let state = rec["state"].as_str().unwrap_or("");
            if st::STUCK.contains(&state) {
                // a stand whose fetch failed counts 0: the snapshot's count is the better word
                let n = rec["behind"].as_u64().filter(|&n| n > 0).unwrap_or(behind);
                let reason = rec["reason"].as_str().unwrap_or("no reason was recorded");
                let lag = if n > 0 {
                    format!("The wip of {} is {} behind {base}.", c.repo, count(n, "commit"))
                } else {
                    format!("The wip of {} is behind {base}.", c.repo)
                };
                let what = if state == st::WAITS_SIGNATURE {
                    format!("{lag} cake stood it in its clone, and the push waits for your signed order: {reason}. Next: sign the order to push it.")
                } else if state == st::PUSH_REFUSED {
                    format!("{lag} cake stood it in its clone, but the push was refused: {reason}. Next: read what git said, then let the next pass push it again.")
                } else if state == st::UNTOUCHED {
                    format!("{lag} cake tried to stand it and would not, so the wip is as it was: {reason}. Standing it is fleet work, not yours: a session makes the decision cake would not, in its clone.")
                } else {
                    format!("{lag} cake stood it in its clone and could not finish: {reason}. Next: look at the wip in its clone before the next pass.")
                };
                let loud = if n > 0 {
                    format!("{} BEHIND!", count(n, "commit").to_uppercase())
                } else {
                    "BEHIND!".to_string()
                };
                let mut n = need(2, loud, &format!("behind {base}"), what);
                // only a push that waits for his signed order needs his hand; the rest is fleet work
                n.hand = state == st::WAITS_SIGNATURE;
                v.push(n);
            }
        } else if behind > 0 {
            v.push(need(
                2,
                format!("{} behind!", count(behind, "commit")),
                &format!("behind {base}"),
                format!(
                    "The wip of {} is {} behind {base}, so no slice can be served. Standing it on {base} is fleet work, not yours, and it is pending.",
                    c.repo,
                    count(behind, "commit")
                ),
            ));
        }
        let prs = r["prs_ready"].as_u64().unwrap_or(0) + r["prs_draft"].as_u64().unwrap_or(0);
        // `plan_slices`: null when the wip has no cake/live/pr.toml, 0 when it has one with no slices
        match r.get("plan_slices") {
            Some(Value::Null) if prs > 0 => v.push(need(
                3,
                "Where is the plan?!".to_string(),
                "plan not in the repository",
                format!(
                    "{} has pull requests open but its plan is not in the repository. Next: commit the plan as cake/live/pr.toml on the wip.",
                    c.repo
                ),
            )),
            Some(p) if prs > 0 && p.as_u64() == Some(0) => v.push(need(
                3,
                "A plan with no slices!".to_string(),
                "plan has no slices",
                format!(
                    "{} has {} open, but the plan on its wip (cake/live/pr.toml) has no slices: the whole wip is in the fridge, so no open pull request is one of its slices. Next: when the fridge's paths are ready to serve, cut them into slices in the plan; until then cake serves nothing here.",
                    c.repo,
                    count(prs, "pull request")
                ),
            )),
            _ => {}
        }
        v
    }

    /// Every cake of one baker: one per repository the shop snapshot lists, then one per
    /// configured target the snapshot does not list (so `/t/N` is reachable whatever the snapshot
    /// holds). A missing or unreadable snapshot is not an error here: the shelf says so
    /// (`readable`) and still holds the configured targets.
    fn shelf(&self, owner: &str) -> Shelf {
        let prefix = format!("{owner}/");
        let (rows, observed, branch, readable) = match self.shop_rows(owner) {
            Ok((rows, observed, branch)) => (rows, observed, branch, true),
            Err(_) => (vec![], None, None, false),
        };
        let mut cakes: Vec<Cake> = vec![];
        let mut needs: Vec<Need> = vec![];
        for r in &rows {
            if let Some(c) = self.row_cake(owner, r) {
                let stood = self.stood(&c.repo, branch.as_deref());
                needs.extend(Self::row_needs(&c, branch.as_deref(), observed.as_deref(), r, stood));
                cakes.push(c);
            }
        }
        for (i, w) in self.targets.wips.iter().enumerate() {
            if w.repo.starts_with(&prefix) && !cakes.iter().any(|c| c.repo == w.repo) {
                cakes.push(self.target_cake(i, w));
            }
        }
        // last, the repositories with no wip where his pull requests are open, or where a slice
        // was cut and never served
        for o in self.shop_others(owner) {
            if let Some(c) = Self::other_cake(owner, &o)
                && !cakes.iter().any(|k| k.repo == c.repo)
            {
                cakes.push(c);
            }
        }
        // rule 4, after everything a wip itself needs: slices on the counter (the snapshot's
        // `counter`: his pull requests that are ready, with every check passed, and wait only on his
        // key). Only numbers count: the screens name numbers, so the count must match them
        let counter = self.shop_list(owner, "counter");
        for c in &cakes {
            let Some(row) = counter.iter().find(|r| r["repo"].as_str() == Some(c.name.as_str())) else {
                continue;
            };
            let numbers: Vec<u64> = row["numbers"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
            let n = numbers.len() as u64;
            if n == 0 {
                continue;
            }
            // the need names the first few itself: a cake that is a configured target opens on its
            // slices' screen, which does not list pull requests on the counter
            let named = numbers.iter().take(COUNTER_NAMED).map(u64::to_string).collect::<Vec<_>>().join(", ");
            let more = if numbers.len() > COUNTER_NAMED { " and more" } else { "" };
            let (loud, what) = if n == 1 {
                (
                    "1 slice on the counter!".to_string(),
                    format!("1 slice of {} is on the counter: pull request {named}, which is ready, with every check passed, and waits only for your key. Next: land it with your key.", c.repo),
                )
            } else {
                (
                    format!("{n} slices on the counter!"),
                    format!("{n} slices of {} are on the counter: pull requests {named}{more}, which are ready, with every check passed, and wait only for your key. Next: land them with your key.", c.repo),
                )
            };
            needs.push(Need {
                rule: 4,
                repo: c.repo.clone(),
                name: c.name.clone(),
                href: c.href.clone(),
                slices: c.slices.clone(),
                loud,
                short: "waiting only for your key".to_string(),
                what,
                hand: true,
                // landing is done on GitHub, so the action goes there; a shop with no links (the demo) has none
                act: (!matches!(self.links, Links::None)).then(|| {
                    (format!("Land pull request {}", numbers[0]), format!("https://github.com/{}/pull/{}", ref_path(&c.repo), numbers[0]))
                }),
            });
        }
        // rule 5, after everything a wip itself needs: a slice that was cut and never served (the
        // snapshot's `loose` branches of a cake on this shelf; only those it names, not the old ones)
        let loose = self.shop_list(owner, "loose");
        for c in &cakes {
            let Some(l) = loose.iter().find(|l| l["repo"].as_str() == Some(c.name.as_str())) else {
                continue;
            };
            let Some(first) = l["branches"][0]["name"].as_str() else {
                continue;
            };
            let n = l["branches"].as_array().map_or(0, Vec::len) as u64;
            // the slice is the subject, not the repository: this says what happened to some work
            let what = if n == 1 {
                format!(
                    "1 slice of {} was cut and never served: {first}, a branch that is pushed and ahead with no pull request. Next: serve it as a pull request, or delete the branch if it is done with.",
                    c.repo
                )
            } else {
                format!(
                    "{n} slices of {} were cut and never served: each is a branch that is pushed and ahead with no pull request, such as {first}. Next: serve one as a pull request, or delete its branch if it is done with.",
                    c.repo
                )
            };
            needs.push(Need {
                rule: 5,
                repo: c.repo.clone(),
                name: c.name.clone(),
                href: c.href.clone(),
                slices: c.slices.clone(),
                loud: "Cut and never served!".to_string(),
                short: "a slice cut and never served".to_string(),
                what,
                hand: false,
                act: None,
            });
        }
        Shelf {
            cakes,
            needs,
            observed,
            readable,
        }
    }

    /// Everything that needs him, most urgent first, from the same data as the window. Within a
    /// rule, in the order of the bakers and of each baker's shelf.
    fn needs(&self) -> Vec<Need> {
        Self::ordered(self.shelves().into_iter().flat_map(|(_, s)| s.needs))
    }

    /// What waits on his own hand (`Need::hand`), most urgent first: what `/attention`, `/mine`
    /// and the cake of the day show. Fleet work stays on its cake's own screen.
    fn hand_needs(&self) -> Vec<Need> {
        self.needs().into_iter().filter(|n| n.hand).collect()
    }

    /// Every baker with its shelf, in the order of the bakers.
    fn shelves(&self) -> Vec<(String, Shelf)> {
        self.shop_owners()
            .into_iter()
            .map(|owner| {
                let shelf = self.shelf(&owner);
                (owner, shelf)
            })
            .collect()
    }

    /// `GET /api/shop`: the cakes the shop window draws, by baker, as the screens read them
    /// (`?baker=<owner>` for one). It is built from the same `shelf` the window uses, so the two
    /// cannot disagree; the snapshot `cake shop --owner <owner> --json` prints is the file behind
    /// it. `None` for an unknown baker.
    fn api_shop(&self, query: &str) -> Option<Value> {
        let want = query_value(query, "baker");
        let mut bakers = Vec::new();
        for (owner, shelf) in self.shelves() {
            if want.is_some_and(|v| owner != v && ref_path(&owner) != v) {
                continue;
            }
            let cakes: Vec<Value> = shelf
                .cakes
                .iter()
                .map(|c| {
                    serde_json::json!({
                        "repo": c.repo,
                        "name": c.name,
                        "href": c.href,
                        "slices": c.slices.iter().map(|s| slice_word(*s)).collect::<Vec<_>>(),
                        "line": c.line,
                    })
                })
                .collect();
            let mut baker = serde_json::json!({
                "owner": owner,
                "observed": shelf.observed,
                "readable": shelf.readable,
                "cakes": cakes,
            });
            // the next step of each of his open pull requests in the repos where one is ready, as
            // his last `cake shop` read it, or why that read failed; neither when no snapshot has
            // one, so a missing read never looks like nothing to do
            let snap = self.shop_snapshot(&owner).unwrap_or_default();
            for key in ["next", "next_error"] {
                if let Some(v) = snap.get(key) {
                    baker[key] = v.clone();
                }
            }
            bakers.push(baker);
        }
        if want.is_some() && bakers.is_empty() {
            return None;
        }
        Some(serde_json::json!({ "bakers": bakers }))
    }

    /// `GET /api/attention`: what needs him, in the order every screen shows it.
    fn api_attention(&self) -> Value {
        let needs: Vec<Value> = self
            .needs()
            .iter()
            .map(|n| {
                serde_json::json!({
                    "rule": n.rule,
                    "repo": n.repo,
                    "name": n.name,
                    "href": n.href,
                    "slices": n.slices.iter().map(|s| slice_word(*s)).collect::<Vec<_>>(),
                    "loud": n.loud,
                    "short": n.short,
                    "what": n.what,
                    "hand": n.hand,
                })
            })
            .collect();
        serde_json::json!({ "needs": needs })
    }

    /// Read every target's `cake show --pipeline` (a shared run, so never longer than the wait),
    /// number each record that changed and send it to the `/events` subscribers. A target whose
    /// run is still going, or failed, keeps its last records and is named in what this returns; a
    /// slice gone from its plan leaves the pipeline. Each record's `plan` is `<repo>@<wip branch>`,
    /// never a path on this machine.
    fn pipeline_refresh(&self) -> Vec<String> {
        let mut unsettled = Vec::new();
        let mut changed = Vec::new();
        for (i, w) in self.targets.wips.iter().enumerate() {
            let open = self.snapshot(w).map(|(p, _)| p.to_string_lossy().to_string());
            let mut verb = vec!["show", "--pipeline", "--github-repo", w.repo.as_str()];
            if let Some(o) = &open {
                verb.extend(["--open", o.as_str()]);
            }
            let got = match self.shared(w, &verb) {
                Ok((v, fresh)) => {
                    if !fresh {
                        unsettled.push(w.repo.clone());
                    }
                    v
                }
                Err(e) => {
                    if !e.is::<Pending>() {
                        eprintln!("cake serve ui: {}: show --pipeline: {e:#}", w.repo);
                    }
                    unsettled.push(w.repo.clone());
                    continue;
                }
            };
            let mut p = self.pipeline.lock().unwrap_or_else(|p| p.into_inner());
            let mut seen = std::collections::HashSet::new();
            for mut r in got["records"].as_array().cloned().unwrap_or_default() {
                r["plan"] = Value::String(format!("{}@{}", w.repo, w.branch));
                let Some(k) = r["key"].as_str().map(str::to_string) else { continue };
                seen.insert(k.clone());
                if p.by_key.get(&k).is_some_and(|(_, _, old)| *old == r) {
                    continue;
                }
                p.seq += 1;
                let q = p.seq;
                changed.push(Ev::Pipeline(q, r.to_string()));
                p.by_key.insert(k, (i, q, r));
            }
            p.by_key.retain(|k, (t, _, _)| *t != i || seen.contains(k));
        }
        if !changed.is_empty() {
            let mut ev = self.events.lock().unwrap_or_else(|p| p.into_inner());
            ev.subscribers.retain(|t| changed.iter().all(|c| t.send(c.clone()).is_ok()));
        }
        unsettled
    }

    /// Needs in the one order every screen shows them: most urgent rule first, and within a rule
    /// as they came. `/attention` lists this order, and `/mine` links into it by card.
    fn ordered(needs: impl Iterator<Item = Need>) -> Vec<Need> {
        let mut found: Vec<Need> = needs.collect();
        found.sort_by_key(|n| n.rule);
        found
    }

    /// `/`, `/?baker=<owner>` and `&page=<n>`: one screen of the shop window. Attention first: the
    /// cake of the day (the first thing that needs him, whoever baked it), then at most
    /// [`WINDOW`] of the baker's cakes, each drawn and each one link to its own screen, in a
    /// rotary. `None` (a 404) for an unknown baker or a screen past the end.
    fn window(&self, query: &str, page_no: usize) -> Option<String> {
        let bakers = self.shop_owners();
        let owner = match query_value(query, "baker") {
            Some(v) => Some(bakers.iter().find(|b| b.as_str() == v || ref_path(b.as_str()) == v)?.clone()),
            None => bakers.first().cloned(),
        };
        // the cake of the day is what waits on his hand, never fleet work such as a wip behind
        let mut needs = self.hand_needs();
        let Some(owner) = owner else {
            let day = day_html(needs.first());
            if page_no > 1 {
                return None;
            }
            return Some(self.dressed(
                "cake shop",
                "Cakes",
                Door::Nowhere,
                &format!("<div class=\"window\">{day}<p>No target is configured yet, so there is no baker to show.</p></div>"),
                Dress { quiet: true, party: false },
            ));
        };
        // the cake of the day is this baker's own: another baker's cake never shows in this window
        needs.retain(|n| n.repo.split('/').next().is_some_and(|o| o.eq_ignore_ascii_case(&owner)));
        let day = day_html(needs.first());
        let shelf = self.shelf(&owner);
        // the cake of the day is not on the shelf too: each repository shows once
        let day_repo = needs.first().map(|n| n.repo.as_str());
        let cakes: Vec<&Cake> = shelf.cakes.iter().filter(|c| Some(c.repo.as_str()) != day_repo).collect();
        let start = (page_no - 1).saturating_mul(WINDOW);
        if page_no > 1 && start >= cakes.len() {
            return None;
        }
        let who = esc(&owner);
        let mut b = format!("<div class=\"window\">{day}");
        if shelf.cakes.is_empty() {
            b += &format!("<p>No repository of {who} has your wip branch yet.</p>");
        } else if !cakes.is_empty() {
            // a heading of its own, for a screen reader: without one the shelf's cakes are heard
            // as part of the cake of the day, the only heading before them
            b += "<h2 class=\"vh\">On the shelf</h2><ul class=\"shelf\" role=\"list\">";
            for c in cakes.iter().skip(start).take(WINDOW) {
                b += &format!(
                    "<li><a class=\"cake\" href=\"{}\">{}<span class=\"cake-name\">{}</span><span class=\"vh\">: {}</span><span class=\"vh\"> {}</span></a></li>",
                    c.href,
                    art::cake_svg(&c.slices, &Look::of(&c.repo), "cake-art"),
                    esc(&c.name),
                    esc(&c.line),
                    esc(&art::cake_told(&c.slices, &Look::of(&c.repo)))
                );
            }
            b += "</ul>";
        }
        // the foot: the rotary's arrows at its two ends, and between them the day the shelf was
        // read (only the day to see; the sentence around it is for a screen reader)
        b += "<div class=\"foot\">";
        b += &rotary(
            &format!("/?baker={}", ref_path(&owner)),
            page_no,
            start.saturating_add(WINDOW) < cakes.len(),
            &format!("cakes by {owner}"),
        );
        b += &match (&shelf.observed, shelf.readable) {
            // an instant (a newer snapshot's `observed_at`) is shown as the viewer's own local day,
            // by a line of script; the UTC day stays as the words without it
            (Some(day), _) if day.contains('T') => format!(
                "<p class=\"muted small read\"><span class=\"vh\">Read from GitHub on </span><time datetime=\"{}\" data-local>{}</time><span class=\"vh\">.</span></p>{LOCAL_DAY_SCRIPT}",
                esc(day),
                esc(&day_words(day))
            ),
            (Some(day), _) => format!(
                "<p class=\"muted small read\"><span class=\"vh\">Read from GitHub on </span><time datetime=\"{}\">{}</time><span class=\"vh\">.</span></p>",
                esc(day),
                esc(&day_words(day))
            ),
            (None, true) => {
                "<p class=\"muted small read\"><span class=\"vh\">Read from GitHub on a day its snapshot does not record.</span></p>".to_string()
            }
            (None, false) => format!(
                "<p class=\"muted small read\"><span class=\"vh\">No reading of {who} from GitHub yet: these are the cakes set up here.</span><span aria-hidden=\"true\">not read yet</span></p>"
            ),
        };
        // the hub answered part of the last read with a kept copy in place of a rate-limit
        // refusal (`stale_since`, Unix seconds): say how old it may be rather than pass it as fresh
        if let Some(s) = self.shop_snapshot(&owner).and_then(|v| v["stale_since"].as_u64()) {
            b += &format!(
                "<p class=\"muted small read\">stale since {:02}:{:02}Z (rate-limited)</p>",
                s % 86400 / 3600,
                s % 3600 / 60
            );
        }
        b += "</div></div>";
        Some(self.paged(
            page_no,
            &format!("cake shop: cakes by {owner}"),
            &format!("Cakes by {owner}"),
            Door::Window(&owner),
            &b,
            Dress { quiet: true, party: true },
        ))
    }

    /// `/attention` and `/attention?baker=<owner>`: everything that waits on his hand, on one
    /// screen (Bobby 2026-12-12: one a screen through six screens was too slow). Each is a card:
    /// its cake, its name, who baked it, every word of it, its next action when that has a place
    /// to go, and a button to open its cake. Where it sits says what it is, so no heading is drawn:
    /// the `<h1>` is for a screen reader. Fleet work (a wip behind, other wip branches, a plan to
    /// put right, a slice never served) is not here: it is on its cake's own screen. With nothing,
    /// one line says so. With a baker, only that baker's cakes, behind its door on the sign.
    /// `None` (a 404) for an unknown baker or any screen after the first.
    ///
    /// `old`: the bakers whose snapshot is older than five minutes (shop_refresh::FLOOR) (from `ask_fresh`). The page's
    /// foot says how old the oldest reading behind it is, and that a fresh one was asked for when it
    /// was; it never promises when one comes, since only the host loop reads GitHub.
    fn attention(&self, query: &str, page_no: usize, old: &[(String, std::time::Duration, bool)]) -> Option<String> {
        let owner = match query_value(query, "baker") {
            // GitHub logins are not case-sensitive, and a cake of the day names its baker as its repository does
            Some(v) => Some(self.shop_owners().into_iter().find(|b| b.eq_ignore_ascii_case(v) || ref_path(b.as_str()) == v)?),
            None => None,
        };
        if page_no > 1 {
            return None;
        }
        let mut needs = self.hand_needs();
        if let Some(o) = &owner {
            // another baker's cake never shows behind this baker's door
            needs.retain(|n| baker_of(&n.repo).eq_ignore_ascii_case(o));
        }
        let mut b = String::new();
        if needs.is_empty() {
            b += "<p>Nothing needs you.</p>";
        } else {
            b += "<ul class=\"needs\" role=\"list\">";
            for (i, n) in needs.iter().enumerate() {
                let act = n.act.as_ref().map_or(String::new(), |(words, href)| {
                    format!("<a class=\"button\" href=\"{}\">{}</a>", esc(href), esc(words))
                });
                b += &format!(
                    "<li id=\"need-{}\"><div class=\"feature told\">{}<div><h2 class=\"day-name\">{kind}{}</h2><p class=\"day-by\">baked by {}</p><span class=\"vh\">{}</span><p>{}</p><p class=\"acts\">{act}<a class=\"button\" href=\"{}\">Open {}</a></p></div></div></li>",
                    i + 1,
                    art::cake_svg(&n.slices, &Look::epic(&n.repo), "cake-art"),
                    esc(&n.name),
                    esc(baker_of(&n.repo)),
                    esc(&art::cake_told(&n.slices, &Look::epic(&n.repo))),
                    esc(&n.what),
                    n.href,
                    esc(&n.name),
                    kind = day_kind(n)
                );
            }
            b += "</ul>";
        }
        // what GitHub showed may be behind it already: say so in the foot, and never reload the page
        b += &read_note(old.iter().filter(|(o, _, _)| owner.as_ref().is_none_or(|w| w.eq_ignore_ascii_case(o))));
        let dress = Dress { quiet: true, party: !needs.is_empty() };
        let here = match &owner {
            Some(o) => Door::Baker(o.as_str()),
            None => Door::Nowhere,
        };
        Some(self.dressed("cake shop: what needs you", "What needs you", here, &b, dress))
    }

    /// `/mine`: all of his work on one screen, in words. The heading says how many things need
    /// his hand; under it one link per kind of need, most urgent first, each to the first card of
    /// that kind in `/attention`; then the bakers, each a
    /// link to its window with how many cakes it has and how many of them need him. A baker not
    /// read from GitHub yet is said to be so, never counted as nothing. No drawing carries a
    /// fact here: it is the list to hear first.
    ///
    /// `old`: the bakers whose snapshot is older than five minutes (shop_refresh::FLOOR) (from `ask_fresh`).
    fn mine(&self, old: &[(String, std::time::Duration, bool)]) -> String {
        let shelves = self.shelves();
        // (baker, its cakes, how many of them need him, whether GitHub has been read for it)
        let bakers: Vec<(String, usize, usize, bool)> = shelves
            .iter()
            .map(|(owner, shelf)| {
                let mut waiting: Vec<&str> = shelf.needs.iter().filter(|n| n.hand).map(|n| n.repo.as_str()).collect();
                waiting.sort_unstable();
                waiting.dedup();
                (owner.clone(), shelf.cakes.len(), waiting.len(), shelf.readable)
            })
            .collect();
        let needs = Self::ordered(shelves.into_iter().flat_map(|(_, s)| s.needs).filter(|n| n.hand));
        // (rule, its first card in `/attention`, how many)
        let mut kinds: Vec<(u8, usize, u64)> = vec![];
        for (i, n) in needs.iter().enumerate() {
            match kinds.last_mut() {
                Some(k) if k.0 == n.rule => k.2 += 1,
                _ => kinds.push((n.rule, i + 1, 1)),
            }
        }
        let unread = bakers.iter().any(|b| !b.3);
        let h1 = match needs.len() {
            0 if unread => "Not every baker has been read yet".to_string(),
            0 => "Nothing needs you".to_string(),
            1 => "1 thing needs you".to_string(),
            n => format!("{n} things need you"),
        };
        let mut b = String::new();
        if kinds.is_empty() {
            b += if unread { "<p>Nothing is known to need you so far.</p>" } else { "<p>All caught up.</p>" };
        } else {
            // where the list sits says what it is: its heading is for a screen reader only
            b += "<h2 id=\"mine-needs\" class=\"vh\">What needs you</h2><ul role=\"list\" aria-labelledby=\"mine-needs\">";
            for (rule, first, n) in &kinds {
                b += &format!(
                    "<li><a href=\"/attention#need-{first}\">{} with {}</a></li>",
                    count(*n, "cake"),
                    need_kind(*rule)
                );
            }
            b += "</ul>";
        }
        if !bakers.is_empty() {
            b += "<h2 id=\"mine-bakers\">Bakers</h2><ul role=\"list\" aria-labelledby=\"mine-bakers\">";
            // what the budget leaves after the sign and the kinds of need above
            let room = self.room(kinds.len());
            for (owner, cakes, waiting, readable) in bakers.iter().take(room) {
                let says = if !*readable {
                    "not read from GitHub yet".to_string()
                } else {
                    let waiting = match waiting {
                        0 => "none needs you".to_string(),
                        1 => "1 needs you".to_string(),
                        n => format!("{n} need you"),
                    };
                    format!("{}, {waiting}", count(*cakes as u64, "cake"))
                };
                b += &format!(
                    "<li><a href=\"/?baker={}\">Cakes by {}</a>: {says}.</li>",
                    ref_path(owner),
                    esc(owner)
                );
            }
            b += "</ul>";
            if bakers.len() > room {
                b += "<p>And more.</p>";
            }
        }
        // what GitHub showed may be behind it already: say so in the foot, as `/attention` does
        b += &read_note(old.iter());
        self.page("cake shop: all my work", &h1, Door::Mine, &b)
    }

    /// `/bakers` and `/bakers?page=<n>`: every baker, as many a screen as the budget leaves, in a
    /// rotary. The sign links here only when it has more bakers than doors. `None` (a 404) past
    /// the end.
    fn bakers_page(&self, page_no: usize) -> Option<String> {
        let bakers = self.shop_owners();
        let per = self.room(0);
        let start = (page_no - 1).saturating_mul(per);
        if page_no > 1 && start >= bakers.len() {
            return None;
        }
        let mut b = String::new();
        if bakers.is_empty() {
            b += "<p>No target is configured yet, so there is no baker to show.</p>";
        } else {
            b += "<ul class=\"doors\" role=\"list\">";
            for baker in bakers.iter().skip(start).take(per) {
                b += &format!(
                    "<li><a href=\"/?baker={}\">Cakes by {}</a></li>",
                    ref_path(baker),
                    esc(baker)
                );
            }
            b += "</ul>";
        }
        b += &rotary("/bakers", page_no, start.saturating_add(per) < bakers.len(), "bakers");
        Some(self.paged(page_no, "cake shop: bakers", "Bakers", Door::Bakers, &b, Dress::default()))
    }

    /// `/how` and `/how?page=<n>`: how cake works, from `how.toml` and the cake makers
    /// ([`mascots::how_html`]): the steps three a screen, each acted out by a drawn cake maker,
    /// the handoff to Changeling after the last step, then who the cake makers are. No prices,
    /// carts or sales anywhere: this is a window to look through, not a storefront to buy from.
    fn how(&self, page_no: usize) -> Option<String> {
        let mut b = mascots::how_html(page_no)?;
        if page_no == mascots::how_step_screens() {
            let into = match (self.links, self.targets.changeling.as_deref()) {
                (Links::Changeling, Some(at)) => format!("into <a href=\"{}\">Changeling</a>", esc(at.trim_end_matches('/'))),
                (Links::Changeling, None) => "into Changeling".to_string(),
                _ => "to its pull request on GitHub".to_string(),
            };
            b += &format!("<p class=\"how-then\">Then review and land: follow a served slice {into}. cake does not grow its own review screen.</p>");
        }
        b += &rotary("/how", page_no, page_no < mascots::how_screens(), "of how cake works");
        Some(self.paged(page_no, "cake shop: how cake works", "How cake works", Door::How, &b, Dress::default()))
    }

    /// `/c/<owner>/<name>`: the screen of a cake that is not a configured target, so a
    /// repository in the window is rendered here like any other cake instead of being a link out.
    /// Everything on it is read from the baker's shop snapshot: the cake drawn, where its slices
    /// and its wip stand, your pull requests there, what of it needs you, and one link to the
    /// wip's diff in Changeling. `None` (a 404) for a baker or a repository the snapshot does
    /// not hold.
    fn repo_page(&self, owner: &str, name: &str, page_no: usize) -> Option<String> {
        if !self.shop_owners().iter().any(|o| o.as_str() == owner) {
            return None;
        }
        let (rows, observed, branch) = self.shop_rows(owner).ok()?;
        let Some(r) = rows.iter().find(|r| r["repo"].as_str() == Some(name)) else {
            // not a wip: a repository where only his pull requests are open
            return if page_no == 1 { self.other_page(owner, name) } else { None };
        };
        let pulls: Vec<&Value> = r["pulls"].as_array().into_iter().flatten().collect();
        let start = (page_no - 1).saturating_mul(SLICES_LISTED);
        if page_no > 1 && start >= pulls.len() {
            return None;
        }
        let c = self.row_cake(owner, r)?;
        let base = r["default_branch"].as_str().filter(|d| !d.is_empty());
        let base_name = base.unwrap_or("its default branch");
        let (ahead, behind) = (r["ahead_by"].as_u64().unwrap_or(0), r["behind_by"].as_u64().unwrap_or(0));
        let (ready, draft) = (r["prs_ready"].as_u64().unwrap_or(0), r["prs_draft"].as_u64().unwrap_or(0));
        let mut b = format!(
            "<div class=\"stand\">{}<div><span class=\"vh\">{}</span>",
            art::cake_svg(&c.slices, &Look::of(&c.repo), "cake-art big"),
            esc(&art::cake_told(&c.slices, &Look::of(&c.repo)))
        );
        let stood = self.stood(&c.repo, branch.as_deref());
        for n in Self::row_needs(&c, branch.as_deref(), observed.as_deref(), r, stood) {
            b += &format!("<p><strong>{}</strong></p>", esc(&n.what));
        }
        if let Some(d) = r["description"].as_str().filter(|d| !d.is_empty()) {
            b += &format!("<p>{}</p>", esc(d));
        }
        b += &format!("<p>{}</p>", esc(&c.line));
        let stands = match (ahead, behind) {
            (0, 0) => format!("The wip is level with {base_name}."),
            (a, 0) => format!("The wip is {} ahead of {base_name}.", count(a, "commit")),
            (0, n) => format!("The wip is {} behind {base_name}.", count(n, "commit")),
            (a, n) => format!(
                "The wip is {} ahead of {base_name} and {} behind it.",
                count(a, "commit"),
                count(n, "commit")
            ),
        };
        b += &format!("<p>{}</p>", esc(&stands));
        b += &match (ready, draft) {
            (0, 0) => "<p>No pull request of yours is open here.</p>".to_string(),
            _ => format!(
                "<p>{} ready for review, {draft} still in draft.</p>",
                count(ready, "open pull request")
            ),
        };
        if !pulls.is_empty() {
            b += &self.slices_list(owner, name, &pulls, start);
            b += &rotary(
                &format!("/c/{}/{}", ref_path(owner), ref_path(name)),
                page_no,
                start.saturating_add(SLICES_LISTED) < pulls.len(),
                &format!("slices of {name}"),
            );
        }
        let wips: Vec<&str> = r["other_wips"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !wips.is_empty() {
            let more = if r["other_wips_more"] == true { ", and more" } else { "" };
            b += &format!("<p>Other wip branches: {}{more}.</p>", esc(&wips.join(", ")));
        }
        // the counter's slices are named in the list above when there is one
        b += &self.cut_and_eaten(owner, name, !pulls.is_empty());
        b += "</div></div>";
        if let Some(branch) = branch.as_deref()
            && let Some(link) = self.diff_link(&c.repo, base, branch)
        {
            b += &format!("<p class=\"acts\">{link}</p>");
        }
        Some(self.paged(
            page_no,
            &format!("cake shop: {}", c.repo),
            &format!("The {} cake", c.repo),
            Door::Baker(owner),
            &b,
            Dress::default(),
        ))
    }

    /// The slices of a cake that is not a configured target, one screen of them from `start`: his
    /// open pull requests there, each its number (a link to review it in Changeling, when there
    /// is one), its title, whether it is a draft, ready, or on the counter, and how its checks
    /// stand. The ones that wait only on his key come first.
    fn slices_list(&self, owner: &str, name: &str, pulls: &[&Value], start: usize) -> String {
        let plated: Vec<u64> = self
            .shop_list(owner, "counter")
            .iter()
            .find(|c| c["repo"].as_str() == Some(name))
            .and_then(|c| c["numbers"].as_array())
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect();
        let mut pulls = pulls.to_vec();
        pulls.sort_by_key(|p| !p["number"].as_u64().is_some_and(|n| plated.contains(&n)));
        let repo = format!("{owner}/{name}");
        let mut b = String::from("<ul class=\"pulls\">");
        for p in pulls.iter().skip(start).take(SLICES_LISTED) {
            let n = p["number"].as_u64().unwrap_or(0);
            let number = match self.targets.changeling.as_deref() {
                Some(at) => format!(
                    "<a href=\"{}/gh/{}/pull/{n}\">Pull request {n}</a>",
                    esc(at.trim_end_matches('/')),
                    ref_path(&repo)
                ),
                None => format!("Pull request {n}"),
            };
            let title = match p["title"].as_str().filter(|t| !t.is_empty()) {
                Some(t) => format!(": {}", esc(t)),
                None => String::new(),
            };
            let state = if p["draft"] == true {
                "still in draft"
            } else if plated.contains(&n) {
                "ready for review, on the counter"
            } else {
                "ready for review"
            };
            let checks = match p["checks"].as_str() {
                Some("success") => ", checks passed",
                Some("failure" | "error") => ", checks failing",
                Some("pending" | "expected") => ", checks running",
                _ => "",
            };
            b += &format!("<li>{number}{title}, {state}{checks}.</li>");
        }
        b + "</ul>"
    }

    /// `/t/N` and `/t/N?page=<n>`: one configured cake's own screen. Whether it is iced, the cake
    /// drawn with every slice a wedge, then the slices of this screen: each a drawn slice and one
    /// link to that slice, named by what it does and where it stands. As many slices a screen as
    /// the budget leaves ([`Ui::room`]), in a rotary. Then drift in one sentence and one link each
    /// to the wip's diff, the fridge and the pins. `None` (a 404) past the end. No command's
    /// output is ever printed here: a verb that fails is one plain sentence.
    fn target(&self, i: usize, page_no: usize) -> Result<Option<String>> {
        let w = self.wip(i)?;
        let (owner, name) = w.repo.split_once('/').unwrap_or(("", w.repo.as_str()));
        let look = Look::of(&w.repo);
        // a cake whose plan is not there yet (a target set up before its directory) still has its
        // screen, so the window's link to it is never a dead one: the cake, and one plain sentence
        let cut = match self.cut(w) {
            Ok(cut) => cut,
            Err(e) if page_no == 1 => {
                return Ok(Some(self.page(
                    &format!("cake shop: {} {}", w.repo, w.branch),
                    &format!("The {} cake", w.repo),
                    Door::Baker(owner),
                    &format!(
                        "<div class=\"stand\">{}<div>{}</div></div>",
                        art::cake_svg(&[], &look, "cake-art big"),
                        plain_error("The plan", &e)
                    ),
                )));
            }
            Err(_) => return Ok(None),
        };
        let pins = self.pins(w)?;
        // a card is two links: the slice and its review in Changeling
        let per = (self.room(3) / 2).max(1);
        let start = (page_no - 1).saturating_mul(per);
        if page_no > 1 && start >= cut.slices.len() {
            return Ok(None);
        }
        // iced is small print at the foot; not iced, or unreadable, is said first and in full
        let (mut b, iced) = match self.verb(w, &["show"]) {
            Ok(v) if v["iced"] == true => (
                String::new(),
                format!(
                    "<span class=\"ok\">{} Iced<span class=\"vh\">: every hunk has a home.</span></span> <span aria-hidden=\"true\">·</span> ",
                    mark("mark-iced.png", "check mark icon")
                ),
            ),
            Ok(_) => (
                "<p><strong>This cake is not iced: a hunk of the wip has no home in the plan. Next: run cake show, which names it.</strong></p>".to_string(),
                String::new(),
            ),
            Err(e) => (plain_error("The slices", &e), String::new()),
        };
        let prs: Vec<Option<Pr>> = cut.slices.iter().map(|s| self.pr(w, &cut, &s.id)).collect();
        let states: Vec<SliceState> = prs
            .iter()
            .map(|pr| if pr.is_some() { SliceState::Served } else { SliceState::Planned })
            .collect();
        b += &format!(
            "<div class=\"stand\">{}<span class=\"vh\">{}</span>",
            art::cake_svg(&states, &look, "cake-art big"),
            esc(&art::cake_told(&states, &look))
        );
        if cut.slices.is_empty() {
            b += "<p>No slices yet: the whole wip is in the fridge.</p>";
        } else {
            // the stack's order, the bottom of the stack first: the plan's own, as Changeling shows it
            b += "<ul class=\"slices\" role=\"list\">";
            for (n, sl) in cut.slices.iter().enumerate().skip(start).take(per) {
                b += &self.card(i, w, sl, prs[n].as_ref(), pins.get(&sl.id).is_some());
            }
            b += "</ul>";
        }
        b += "</div>";
        b += &rotary(
            &format!("/t/{i}"),
            page_no,
            start.saturating_add(per) < cut.slices.len(),
            &format!("slices of {name}"),
        );
        // drift in one sentence, never the raw JSON: each slice's own screen has its differences
        let ago = self.snapshot_age(w).map_or_else(String::new, |a| format!(" (GitHub last read {a} ago)"));
        b += &match self.served(w) {
            Ok((v, true)) => match v["differences"].as_array().map_or(0, Vec::len) {
                0 => format!("<p class=\"vh\">GitHub matches cake{ago}.</p>"),
                1 => format!("<p><strong>GitHub differs from cake on 1 thing{ago}; the slice's own screen says what.</strong></p>"),
                d => format!("<p><strong>GitHub differs from cake on {d} things{ago}; each slice's own screen says what.</strong></p>"),
            },
            Ok((_, false)) => "<p class=\"vh\">No GitHub snapshot, so drift is unknown.</p>".to_string(),
            Err(e) => plain_error("The differences from GitHub", &e),
        };
        b += &format!(
            "<p class=\"acts\">{} <a href=\"/t/{i}/fridge\">Held back (fridge)<span class=\"vh\"> on {}</span>: hunks in no PR</a> <a href=\"/t/{i}/pins\">Pinned PR bodies<span class=\"vh\"> on {}</span></a></p><p class=\"muted small facts\">{iced}{PROVENANCE}</p>",
            self.diff_link(&w.repo, cut.meta.trunk.as_deref(), &w.branch).unwrap_or_default(),
            esc(name),
            esc(name)
        );
        Ok(Some(self.paged(
            page_no,
            &format!("cake shop: {} {}", w.repo, w.branch),
            &format!("The {} cake", w.repo),
            Door::Baker(owner),
            &b,
            Dress::default(),
        )))
    }

    /// One slice of a cake screen as a pull request card: a sticker whose icing is the state, the
    /// number and the title, badges for state, checks and who it waits on, and a link to review it
    /// in Changeling. A screen reader reads the link as "PR 151, open, checks passing, <title>":
    /// the words are in the page in that order, and the picture is skipped.
    fn card(&self, i: usize, w: &Wip, sl: &cake_core::cut::Slice, pr: Option<&Pr>, pinned: bool) -> String {
        let review = pr
            .and_then(|p| self.review_link(&w.repo, p.number))
            .unwrap_or_default();
        pr_card(
            &format!("/t/{i}/s/{}", esc(&sl.id)),
            pr.map_or(PrState::Planned, Pr::state),
            pr.map(|p| (p.number, p.checks())),
            pr.map_or_else(|| sl.outcome.as_deref().unwrap_or(&sl.title), |p| p.title.as_str()),
            pinned,
            &review,
        )
    }

    /// The files of `git diff <from> <to>` in the wip's clone, with their added and removed lines
    /// and hunks: `(path, added, removed, hunks)`. `None` when git cannot compare them (a commit
    /// the clone does not hold).
    fn diff_files(&self, w: &Wip, from: &str, to: &str) -> Option<Vec<(String, u64, u64, u64)>> {
        let o = Command::new("git")
            .current_dir(&w.clone)
            .args(["diff", "--no-renames", "--no-color", "--no-ext-diff", from, to])
            .output()
            .ok()?;
        if !o.status.success() {
            return None;
        }
        let mut files: Vec<(String, u64, u64, u64)> = vec![];
        for l in String::from_utf8_lossy(&o.stdout).lines() {
            if let Some(rest) = l.strip_prefix("diff --git a/") {
                files.push((rest.split_once(" b/").map_or(rest, |(a, _)| a).to_string(), 0, 0, 0));
            } else if let Some(f) = files.last_mut() {
                if l.starts_with("@@") {
                    f.3 += 1;
                } else if l.starts_with('+') && !l.starts_with("+++") {
                    f.1 += 1;
                } else if l.starts_with('-') && !l.starts_with("---") {
                    f.2 += 1;
                }
            }
        }
        Some(files)
    }

    /// `/t/N/s/ID`: one slice, as a pull request. The title, number and stack position lead, then
    /// where it stands (state, checks, who it waits on). Then the chain a slice is: its qualifier
    /// (the claim, from which the title and body are rendered), its selector (the rules that pick
    /// its hunks from the wip), and the diff they derive, as files with `+`/`-` counts. Then its
    /// differences from GitHub in full. This is the one page that is a document, not a screen: a
    /// pull request's text is as long as it is, so the page scrolls.
    fn slice(&self, i: usize, id: &str) -> Result<Option<String>> {
        let w = self.wip(i)?;
        let cut = self.cut(w)?;
        let Some(pos) = cut.slices.iter().position(|s| s.id == id) else {
            return Ok(None);
        };
        let sl = &cut.slices[pos];
        let pins = self.pins(w)?;
        let pinned = pins.get(id).is_some();
        let (owner, name) = w.repo.split_once('/').unwrap_or(("", w.repo.as_str()));
        let pr = self.pr(w, &cut, id);
        let title = pr
            .as_ref()
            .map_or_else(|| sl.outcome.as_deref().unwrap_or(&sl.title), |p| p.title.as_str());
        let h1 = match &pr {
            Some(p) => format!("{title} #{}", p.number),
            None => title.to_string(),
        };
        // where it stands, in this order: state, checks, mergeability, who it waits on
        let (at, of) = pr.as_ref().and_then(|p| p.stack).unwrap_or((pos + 1, cut.slices.len()));
        let mut stands = vec![format!("Stack {at}/{of}")];
        match &pr {
            Some(p) => {
                let state = p.state().word();
                stands.push(cap(state));
                let checks = p.checks();
                stands.push(cap(checks));
                stands.extend(p.conflicts().map(cap));
                if !p.reviewers.is_empty() {
                    stands.push(format!("waiting on {}", p.reviewers.join(", ")));
                }
            }
            None => stands.push("Planned, not yet a pull request".to_string()),
        }
        if pinned {
            stands.push("Pinned".to_string());
        }
        let dot = "<span aria-hidden=\"true\"> · </span><span class=\"vh\">. </span>";
        let mut b = format!(
            "<p class=\"pr-state\">{}</p>",
            stands.iter().map(|x| esc(x)).collect::<Vec<_>>().join(dot)
        );
        if title != sl.title {
            b += &format!("<p class=\"muted small\">Commit subject: {}</p>", esc(&sl.title));
        }
        b += "<p class=\"acts\">";
        if let Some(p) = &pr {
            // the GitHub link just after is the review link when the pages are not for the tailnet
            if self.links == Links::Changeling {
                b += &changeling_pr(self.targets.changeling.as_deref(), &w.repo, p.number).unwrap_or_default();
            }
            b += &format!(" <a href=\"{}\">pull request {} on GitHub</a>", esc(&p.url), p.number);
        }
        b += &format!(" <a href=\"/t/{i}\">Back to the {} cake</a></p><p class=\"muted small\">{PROVENANCE}</p>", esc(name));
        b += "<div class=\"chain\">";
        // 1. the qualifier: the claim, and what is rendered from it
        let served = self.served(w);
        b += "<h2>Qualifier</h2><div class=\"card qualifier\">";
        match &served {
            Ok((v, _)) if v["held"].as_array().is_some_and(|h| h.iter().any(|x| x == id)) => {
                b += "<p>No claim yet: no intent record on this slice's files, so no pull request is rendered or sent. Record one: <code>qualifier record intent &lt;file&gt; \"&lt;why&gt;\"</code></p>";
            }
            Ok((v, _)) => match v["bodies"].as_array().into_iter().flatten().find(|x| x["slice"] == id) {
                Some(x) => {
                    b += &format!(
                        "<p><b>{}</b></p><pre>{}</pre><p class=\"small\">The title and body are rendered from this claim and the selector below.</p>",
                        esc(x["title"].as_str().unwrap_or("")),
                        // the page shows the body as text, so the marker GitHub hides comes off here
                        esc(cake_core::derive::unsign(x["body"].as_str().unwrap_or("")))
                    );
                }
                None => b += "<p>No pull request text for this slice.</p>",
            },
            Err(e) => b += &plain_error("This slice's pull request text", e),
        }
        // the tags its pull request carries, one for each kind of open claim on the slice: what is
        // there is flagged, never what is not (Bobby 2026-12-12)
        if let Ok(records) = cake_core::qual::read(&w.clone, &self.rev(w)?) {
            let (_, claims) = cake_core::qual::for_slice(id, &[], &records);
            let tags: Vec<String> = cake_core::qual::labels(&claims)
                .into_iter()
                .filter(|l| l.starts_with("qual:"))
                .map(|l| format!("<span class=\"badge\">{}<span class=\"vh\">,</span></span>", esc(&l)))
                .collect();
            if !tags.is_empty() {
                b += &format!("<p class=\"small\">Tags: {}</p>", tags.join(" "));
            }
        }
        b += "</div>";
        // 2. the selector: the rules, not the hunks
        b += "<h2>Selector</h2><div class=\"card\">";
        let codes = |l: &[String]| l.iter().map(|x| format!("<code>{}</code>", esc(x))).collect::<Vec<_>>().join(", ");
        if sl.take.is_empty() && sl.selects.is_empty() {
            b += "<p>No rule: this slice takes nothing.</p>";
        }
        if !sl.take.is_empty() {
            b += &format!("<p>Takes {}.</p>", codes(&sl.take));
        }
        if !sl.selects.is_empty() {
            b += &format!("<p>Named selectors: {}.</p>", codes(&sl.selects));
        }
        // the kinds of rule it is cut by; one cut by named selectors alone carries the tag its pull
        // request does (sel:semantic), and any other kind is just named, never marked as lacking
        let kinds = cake_core::resolve::selector_kinds(&sl.take, &sl.selects);
        if !kinds.is_empty() {
            let flag = if kinds == ["semantic"] {
                " <span class=\"badge\">sel:semantic</span>"
            } else {
                ""
            };
            b += &format!("<p class=\"small\">Selector kind: {}.{flag}</p>", kinds.join(", "));
        }
        if !cut.fridge.never.is_empty() {
            b += &format!("<p class=\"muted\">No slice takes {}.</p>", codes(&cut.fridge.never));
        }
        b += "</div>";
        // 3. the diff the selector derives: files with +/-, never hunk ids
        b += "<h2>Diff</h2>";
        match self.verb(w, &["show"]) {
            Ok(v) => {
                let mut files: Vec<(String, u64, u64)> = vec![];
                for h in v["owners"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|o| o["owner"] == id)
                    .flat_map(|o| o["hunks"].as_array().into_iter().flatten())
                {
                    let path = h["path"].as_str().unwrap_or("").to_string();
                    let (a, r) = (h["added"].as_u64().unwrap_or(0), h["removed"].as_u64().unwrap_or(0));
                    match files.iter_mut().find(|f| f.0 == path) {
                        Some(f) => {
                            f.1 += a;
                            f.2 += r;
                        }
                        None => files.push((path, a, r)),
                    }
                }
                b += &file_list(files.iter().map(|(p, a, r)| (p.as_str(), *a, *r)));
            }
            Err(e) => b += &plain_error("This slice's diff", &e),
        }
        // what the wip holds that the served PR does not (local git only, no GitHub call)
        if let Some(p) = pr.as_ref().filter(|p| !p.head_sha.is_empty()) {
            let head = p.head_sha.clone();
            let step = std::fs::read_to_string(w.dir.join("cake.lock"))
                .ok()
                .and_then(|t| cake_core::lock::Lock::parse(&t).ok())
                .and_then(|l| l.steps.into_iter().find(|s| s.owner == id));
            match step.and_then(|s| self.diff_files(w, &head, &s.tree)) {
                Some(f) if f.is_empty() => b += &format!("<p class=\"ok\">PR #{} holds exactly this diff.</p>", p.number),
                Some(f) => {
                    let hunks: u64 = f.iter().map(|x| x.3).sum();
                    b += &format!(
                        "<p><strong>The wip has {} not yet in PR #{} ({}). Re-serve to update it.</strong></p>",
                        count(hunks, "hunk"),
                        p.number,
                        count(f.len() as u64, "file")
                    );
                    b += &file_list(f.iter().map(|x| (x.0.as_str(), x.1, x.2)));
                }
                None => b += &format!("<p class=\"muted\">Not compared with PR #{}: the slice is not iced, or the PR's commit is not in the clone.</p>", p.number),
            }
        }
        // derived differences from GitHub
        b += "<h2>Differences from GitHub</h2>";
        match &served {
            Ok((v, snap)) => {
                if !snap {
                    b += "<p class=\"muted\">No GitHub snapshot, so drift is unknown.</p>";
                } else {
                    let d: Vec<&Value> = v["differences"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|d| d["slice"] == id)
                        .collect();
                    if d.is_empty() {
                        b += "<p class=\"ok\">Matches the GitHub snapshot.</p>";
                    } else {
                        for x in d {
                            b += &diff_detail(x);
                        }
                    }
                }
            }
            Err(e) => b += &plain_error("The differences from GitHub", e),
        }
        b += "</div>";
        Ok(Some(self.page(
            &format!("cake shop: {id}: {}", sl.title),
            &h1,
            Door::Baker(owner),
            &b,
        )))
    }

    /// `/t/N/fridge` and `/t/N/fridge?page=<n>`: what the plan holds back on purpose, and why,
    /// [`FRIDGE`] selectors a screen, in a rotary. `None` (a 404) past the end.
    fn fridge(&self, i: usize, page_no: usize) -> Result<Option<String>> {
        let w = self.wip(i)?;
        let cut = self.cut(w)?;
        let start = (page_no - 1).saturating_mul(FRIDGE);
        if page_no > 1 && start >= cut.fridge.take.len() {
            return Ok(None);
        }
        let (owner, name) = w.repo.split_once('/').unwrap_or(("", w.repo.as_str()));
        let mut b = format!(
            "<p>{} Hunks held back on purpose, nothing lost. Why: {}</p>",
            mark("mark-fridge.png", "snowflake icon"),
            esc(cut.fridge.why.as_deref().unwrap_or("no reason given"))
        );
        b += "<div class=\"card\">";
        // why each is held, its state and its age, from the wip's records: oldest first
        let records = cake_core::qual::read(&w.clone, &self.rev(w)?)?;
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let entries = cake_core::fridge::entries(&cut, &records, now);
        for e in entries.iter().skip(start).take(FRIDGE) {
            let line = e.line();
            let said = line.strip_prefix(e.take.as_str()).unwrap_or(&line);
            b += &format!("<div><code>{}</code>{}</div>", esc(&e.take), esc(said));
        }
        b += "</div>";
        b += &rotary(
            &format!("/t/{i}/fridge"),
            page_no,
            start.saturating_add(FRIDGE) < cut.fridge.take.len(),
            &format!("of the {name} fridge"),
        );
        if let Some(s) = &cut.fridge.since {
            b += &format!("<p class=\"muted\">Since {}.</p>", esc(s));
        }
        b += &format!(
            "<p class=\"acts\"><a href=\"/t/{i}\">Back to the {} cake</a></p>",
            esc(name)
        );
        Ok(Some(self.paged(
            page_no,
            &format!("cake shop: the {} fridge", w.repo),
            &format!("The {} fridge", w.repo),
            Door::Baker(owner),
            &b,
            Dress::default(),
        )))
    }

    /// `/t/N/pins` and `/t/N/pins?page=<n>`: the slices whose tree and body are locked in, each a
    /// link to its slice, as many a screen as the budget leaves, in a rotary. `None` (a 404) past
    /// the end.
    fn pins_page(&self, i: usize, page_no: usize) -> Result<Option<String>> {
        let w = self.wip(i)?;
        let pins = self.pins(w)?;
        // a pin is three lines (the slice, then the first twelve characters of its tree and of its
        // body's hash, as the provenance line shortens a commit): three fit a screen
        let per = self.room(1).min(PINS);
        let start = (page_no - 1).saturating_mul(per);
        if page_no > 1 && start >= pins.pins.len() {
            return Ok(None);
        }
        let (owner, name) = w.repo.split_once('/').unwrap_or(("", w.repo.as_str()));
        let mut b = format!(
            "<p>{} Slices whose tree and body are locked in and will not move.</p>",
            mark("mark-pinned.png", "lock icon")
        );
        if pins.pins.is_empty() {
            b += "<p class=\"muted\">Nothing is pinned.</p>";
        }
        for p in pins.pins.iter().skip(start).take(per) {
            b += &format!(
                "<div class=\"card\"><a href=\"/t/{i}/s/{}\">{}</a><br><span class=\"muted\">tree <code>{}</code><br>body sha256 <code>{}</code></span></div>",
                esc(&p.slice),
                esc(&p.slice),
                esc(p.tree.get(..12).unwrap_or(p.tree.as_str())),
                esc(p.body_sha256.get(..12).unwrap_or(p.body_sha256.as_str()))
            );
        }
        b += &rotary(
            &format!("/t/{i}/pins"),
            page_no,
            start.saturating_add(per) < pins.pins.len(),
            &format!("pins on {name}"),
        );
        b += &format!(
            "<p class=\"acts\"><a href=\"/t/{i}\">Back to the {} cake</a></p>",
            esc(name)
        );
        Ok(Some(self.paged(
            page_no,
            &format!("cake shop: pinned on {}", w.repo),
            &format!("Pinned on {}", w.repo),
            Door::Baker(owner),
            &b,
            Dress::default(),
        )))
    }

    /// The request line and the Host header, read within MAX_REQUEST_BYTES; `Err(status)` for a
    /// request that is too long or has no end to its head.
    fn read_head(s: &TcpStream) -> Result<(String, String, Option<String>), &'static str> {
        let mut r = BufReader::new(s.take(MAX_REQUEST_BYTES));
        let mut line = String::new();
        let n = r.read_line(&mut line).map_err(|_| "400 Bad Request")?;
        if n == 0 || !line.ends_with('\n') {
            return Err(if n as u64 >= MAX_REQUEST_BYTES {
                "414 URI Too Long"
            } else {
                "400 Bad Request"
            });
        }
        let mut host = String::new();
        let mut last_event = None;
        loop {
            let mut h = String::new();
            let n = r.read_line(&mut h).map_err(|_| "400 Bad Request")?;
            if n == 0 || !h.ends_with('\n') {
                return Err("431 Request Header Fields Too Large");
            }
            if h.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                if k.trim().eq_ignore_ascii_case("host") {
                    host = v.trim().to_string();
                } else if k.trim().eq_ignore_ascii_case("last-event-id") {
                    last_event = Some(v.trim().to_string());
                }
            }
        }
        Ok((line, host, last_event))
    }

    /// `/api/*` and `/events`: the same data as the screens, as JSON, for agents and scripts.
    /// Read-only (GET and HEAD, like everything here); an error body is `{"error": <plain sentence>}`,
    /// never the raw error, which goes to the log.
    fn api(self: &Arc<Self>, s: &mut TcpStream, method: &str, path: &str, query: &str) -> Result<()> {
        let err = |m: &str| serde_json::json!({ "error": m }).to_string();
        if method != "GET" && method != "HEAD" {
            return json_reply(
                s,
                method,
                "405 Method Not Allowed",
                &err("read only: this answers GET and HEAD only"),
            );
        }
        if path == "/events" {
            return self.events_stream(s, method, query);
        }
        // a route is answered only when cake's table of operations (ops.rs) declares it, so /api/
        // lists exactly what answers; a declared route with no arm here is a 404 its test catches
        let found = if path == "/api" || path == "/api/" { None } else { crate::ops::route(path) };
        let cap = |k: &str| found.as_ref().and_then(|(_, c)| c.iter().find(|(n, _)| *n == k)).map(|(_, v)| v.as_str());
        let mut headers = "";
        let (status, body) = match found.as_ref().map(|(op, _)| op.name) {
            None if path == "/api" || path == "/api/" => ("200 OK", crate::ops::api_index().to_string()),
            Some("cake_shop") => match self.api_shop(query) {
                Some(v) => ("200 OK", v.to_string()),
                None => ("404 Not Found", err("no such baker")),
            },
            Some("cake_attention") => ("200 OK", self.api_attention().to_string()),
            // never waits past VERB_WAIT for a target: one still being worked out keeps its last
            // records and is named in `unsettled`
            Some("cake_pipeline") => {
                let unsettled = self.pipeline_refresh();
                let repo = query_value(query, "github_repo").map(|v| v.replace("%2F", "/").replace("%2f", "/").to_ascii_lowercase());
                let p = self.pipeline.lock().unwrap_or_else(|p| p.into_inner());
                let records: Vec<Value> =
                    p.after(p.since(query_value(query, "since")), repo.as_deref()).into_iter().map(|(_, r)| r).collect();
                ("200 OK", serde_json::json!({ "seq": p.seq, "records": records, "unsettled": unsettled }).to_string())
            }
            // exactly what `cake show --json` prints for the target: this wip's, or within VERB_WAIT
            // an earlier run's (and a header says so), or a 503 to ask again; never a hung request
            Some("cake_show") => match self.idx(cap("n").unwrap_or("")).and_then(|i| self.wip(i)) {
                Err(_) => ("404 Not Found", err("no such target")),
                Ok(w) => match self.shared(w, &["show"]) {
                    Ok((v, fresh)) => {
                        if !fresh {
                            headers = "X-Cake-Earlier: an earlier run's answer; this wip's is still being worked out\r\n";
                        }
                        ("200 OK", v.to_string())
                    }
                    Err(e) if e.is::<Pending>() => {
                        headers = "Retry-After: 5\r\n";
                        ("503 Service Unavailable", err(&format!("this target is {e}")))
                    }
                    Err(e) => (
                        "500 Internal Server Error",
                        err(&format!("this target cannot be shown right now: {}", plain_why("This target", &e))),
                    ),
                },
            },
            _ => ("404 Not Found", err("no such endpoint: GET /api/ lists them")),
        };
        reply_with(s, method, status, "application/json", headers, &body)
    }

    /// `GET /events`: server-sent events. One `shop` event with the `/api/shop` body when the
    /// subscriber connects (unless `?since=<id>` is already the current one), then another only when
    /// the body changes. The `id` of an event is the digest of its body. Between events the stream
    /// carries only a comment line so a closed client is noticed; that never resends a body.
    fn events_stream(self: &Arc<Self>, s: &mut TcpStream, method: &str, query: &str) -> Result<()> {
        s.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nX-Accel-Buffering: no\r\nConnection: close\r\nAllow: GET, HEAD\r\n\r\n",
        )?;
        if method == "HEAD" {
            drain(s);
            return Ok(());
        }
        // `serve` gives every connection a 5 s timeout; a stream is open for as long as the client is
        let _ = s.set_read_timeout(None);
        let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
        let (tx, rx) = mpsc::channel();
        let first = {
            let mut ev = self.events.lock().unwrap_or_else(|p| p.into_inner());
            ev.subscribers.push(tx);
            ev.last.clone()
        };
        self.start_watcher();
        // the id the subscriber already holds: a pipeline seq of this run, else a shop digest,
        // whose event is not sent again
        let since = query_value(query, "since");
        let mut sent = self.pipeline.lock().unwrap_or_else(|p| p.into_inner()).since(since);
        let mut held = since.filter(|_| sent == 0).map(str::to_string);
        if let Some((d, b)) = &first {
            if held.as_deref() == Some(d.as_str()) {
                held = None;
            } else {
                send_event(s, "shop", d, b)?;
            }
        }
        // the records revised since then; one revised meanwhile comes again on the channel, and
        // a seq already sent is never sent twice
        let behind = self.pipeline.lock().unwrap_or_else(|p| p.into_inner()).after(sent, None);
        for (q, r) in behind {
            send_event(s, "pipeline", &q.to_string(), &r.to_string())?;
            sent = q;
        }
        loop {
            match rx.recv_timeout(Duration::from_secs(15)) {
                Ok(Ev::Shop(d, b)) => {
                    if held.take().as_deref() != Some(d.as_str()) {
                        send_event(s, "shop", &d, &b)?;
                    }
                }
                Ok(Ev::Pipeline(q, b)) => {
                    if q > sent {
                        send_event(s, "pipeline", &q.to_string(), &b)?;
                        sent = q;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => s.write_all(b": ping\n\n")?,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            }
        }
    }

    /// The one watcher for all `/events` subscribers: it starts with the first of them and reads the
    /// `/api/shop` body every WATCH_EVERY; only a body that differs from the last is sent on.
    fn start_watcher(self: &Arc<Self>) {
        if self
            .watching
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let me = Arc::clone(self);
        std::thread::spawn(move || {
            loop {
                if let Some(v) = me.api_shop("") {
                    let body = v.to_string();
                    let d = body_digest(&body);
                    let mut ev = me.events.lock().unwrap_or_else(|p| p.into_inner());
                    if ev.last.as_ref().is_none_or(|(l, _)| *l != d) {
                        ev.last = Some((d.clone(), body.clone()));
                        // a subscriber that went away has dropped its end: forget it
                        ev.subscribers.retain(|t| t.send(Ev::Shop(d.clone(), body.clone())).is_ok());
                    }
                }
                me.pipeline_refresh();
                std::thread::sleep(WATCH_EVERY);
            }
        });
    }

    fn handle(self: &Arc<Self>, mut s: TcpStream) -> Result<()> {
        let refuse = |s: &mut TcpStream, status: &str| -> Result<()> {
            let body = bare(status, status, "<p>Refused.</p>");
            write!(
                s,
                "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )?;
            drain(s);
            Ok(())
        };
        let (line, host, last_event) = match Self::read_head(&s) {
            Ok(x) => x,
            Err(status) => return refuse(&mut s, status),
        };
        self.begin_request();
        let mut it = line.split_whitespace();
        let (method, target) = (it.next().unwrap_or(""), it.next().unwrap_or("/"));
        let target = target.split('#').next().unwrap_or("/");
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        // DNS rebinding: a page on another name that resolves to 127.0.0.1 sends its own Host
        if !host_ok(&host, &self.allow_hosts) {
            return refuse(&mut s, "403 Forbidden");
        }
        // the brand images: bytes from the binary, GET and HEAD like everything else here
        if (method == "GET" || method == "HEAD")
            && let Some((content_type, bytes)) = asset(path)
        {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: public, max-age=86400\r\nConnection: close\r\nAllow: GET, HEAD\r\n\r\n",
                bytes.len()
            );
            s.write_all(head.as_bytes())?;
            if method != "HEAD" {
                s.write_all(bytes)?;
            }
            drain(&mut s);
            return Ok(());
        }
        if path == "/healthz" && (method == "GET" || method == "HEAD") {
            return json_reply(&mut s, method, "200 OK", &healthz());
        }
        if path == "/api" || path.starts_with("/api/") || path == "/events" {
            // an EventSource that reconnects says where it was in Last-Event-ID, not the query
            let resumed;
            let query = match last_event.filter(|_| path == "/events" && query_value(query, "since").is_none()) {
                Some(id) if id.bytes().all(|b| b.is_ascii_alphanumeric()) => {
                    resumed = format!("since={id}");
                    resumed.as_str()
                }
                _ => query,
            };
            return self.api(&mut s, method, path, query);
        }
        if path == "/sitemap.xml" && (method == "GET" || method == "HEAD") {
            return reply(&mut s, method, "200 OK", "application/xml", &sitemap(&host));
        }
        let (status, body) = if method != "GET" && method != "HEAD" {
            (
                "405 Method Not Allowed",
                self.page(
                    "cake shop: read only",
                    "Read only",
                    Door::Nowhere,
                    "<p>The cake shop is for reading: it answers GET only.</p>",
                ),
            )
        } else {
            match self.route(path, query) {
                Ok(Some(b)) => ("200 OK", b),
                Ok(None) => (
                    "404 Not Found",
                    self.page(
                        "cake shop: not on the shelf",
                        "Not on the shelf",
                        Door::Nowhere,
                        "<p>There is no such screen in the cake shop. <a href=\"/\">Back to the cakes</a></p>",
                    ),
                ),
                Err(e) => (
                    "500 Internal Server Error",
                    self.page(
                        "cake shop: cannot be shown",
                        "Cannot be shown",
                        Door::Nowhere,
                        &plain_error("This page", &e),
                    ),
                ),
            }
        };
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nAllow: GET, HEAD\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes())?;
        if method != "HEAD" {
            s.write_all(body.as_bytes())?;
        }
        drain(&mut s);
        Ok(())
    }

    /// One thread per connection (a slow page must not hold the others), at most MAX_CONNECTIONS
    /// at once; past that a connection is answered 503 on the spot.
    pub fn serve(self: Arc<Self>, l: TcpListener) -> Result<()> {
        for conn in l.incoming() {
            let Ok(mut c) = conn else { continue };
            let _ = c.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let _ = c.set_write_timeout(Some(std::time::Duration::from_secs(5)));
            if self.active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                self.active.fetch_sub(1, Ordering::SeqCst);
                let _ = c.write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                continue;
            }
            let me = Arc::clone(&self);
            std::thread::spawn(move || {
                // a client that went away mid-reply is not worth a log line
                if let Err(e) = me.handle(c) {
                    let gone = e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                        matches!(
                            e.kind(),
                            std::io::ErrorKind::BrokenPipe
                                | std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                        )
                    });
                    if !gone {
                        eprintln!("cake serve ui: {e:#}");
                    }
                }
                me.active.fetch_sub(1, Ordering::SeqCst);
            });
        }
        Ok(())
    }

    pub fn new(cake: String, targets: Targets, allow_hosts: Vec<String>, shop_dir: Option<PathBuf>) -> Ui {
        Ui {
            cake,
            targets,
            allow_hosts: allow_hosts.into_iter().map(|h| h.to_ascii_lowercase()).collect(),
            shop_dir,
            links: Links::Changeling,
            cache: Mutex::new(HashMap::new()),
            runs: Runs::default(),
            wait: VERB_WAIT,
            active: AtomicUsize::new(0),
            events: Mutex::new(Events::default()),
            watching: AtomicBool::new(false),
            pipeline: Mutex::new(Pipeline::new()),
        }
    }
}

/// The pages with a fixed address (`route`'s one- and two-segment screens; the per-target and
/// per-repo pages hang off these). `/sitemap.xml` lists them, and a test asks each to answer 200.
const TOP_PAGES: &[&str] = &["/", "/attention", "/mine", "/how", "/bakers"];

/// `GET /healthz`: what runs here, for the fleet's Sites page (bdelanghe/home sites.ts): the crate version and the
/// commit the build was stamped with (`CAKE_BUILD_COMMIT`, which flake.nix sets from `self.rev`), `null` when it was not.
fn healthz() -> String {
    serde_json::json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "commit": build_commit(option_env!("CAKE_BUILD_COMMIT")),
    })
    .to_string()
}

/// `raw` when it is a full commit (40 lowercase hex digits), else `None`: never other text a build environment held.
fn build_commit(raw: Option<&str>) -> Option<&str> {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    raw.filter(|c| c.len() == 40 && c.bytes().all(hex))
}

/// `/sitemap.xml`: a sitemaps.org urlset of the top-level pages, absolute https on the Host the
/// request came in on (the host check has already passed, so it is localhost or an --allow-host name).
fn sitemap(host: &str) -> String {
    let mut x = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    for p in TOP_PAGES {
        x.push_str(&format!("<url><loc>{}</loc></url>\n", esc(&format!("https://{host}{p}"))));
    }
    x.push_str("</urlset>\n");
    x
}

/// Run `cake <args>` (a verb with `--json`); its stdout as a JSON value, else what it said.
fn run_json(cake: &str, args: &[String]) -> std::result::Result<Value, String> {
    let verb = args.iter().take_while(|a| *a != "--json").cloned().collect::<Vec<_>>().join(" ");
    let o = Command::new(cake).args(args).output().map_err(|e| format!("cake {verb}: {e}"))?;
    serde_json::from_str(String::from_utf8_lossy(&o.stdout).trim())
        .map_err(|_| format!("cake {verb}: {}", String::from_utf8_lossy(&o.stderr).trim()))
}

/// A JSON reply: no caching (it is live state), GET and HEAD only; HEAD gets the head alone.
fn json_reply(s: &mut TcpStream, method: &str, status: &str, body: &str) -> Result<()> {
    reply_with(s, method, status, "application/json", "", body)
}

/// A no-cache reply of `content_type`, GET and HEAD only; HEAD gets the head alone.
fn reply(
    s: &mut TcpStream,
    method: &str,
    status: &str,
    content_type: &str,
    body: &str,
) -> Result<()> {
    reply_with(s, method, status, content_type, "", body)
}

/// As [`reply`], with `headers`: further header lines, each ending in CRLF.
fn reply_with(
    s: &mut TcpStream,
    method: &str,
    status: &str,
    content_type: &str,
    headers: &str,
    body: &str,
) -> Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nAllow: GET, HEAD\r\n{headers}\r\n",
        body.len()
    );
    s.write_all(head.as_bytes())?;
    if method != "HEAD" {
        s.write_all(body.as_bytes())?;
    }
    drain(s);
    Ok(())
}

/// One server-sent event: the body is one line of JSON, the id its digest.
fn send_event(s: &mut TcpStream, event: &str, id: &str, body: &str) -> Result<()> {
    s.write_all(format!("event: {event}\nid: {id}\ndata: {body}\n\n").as_bytes())?;
    s.flush()?;
    Ok(())
}

/// End a reply without losing it: closing a socket with unread request bytes in its buffer makes
/// the kernel send a reset, and a reset discards the reply the client has not read yet (macOS and
/// Linux differ on when). So send our FIN first, then read and drop what the client still sends
/// (bounded in bytes and time) until it closes.
fn drain(s: &mut TcpStream) {
    let _ = s.flush();
    let _ = s.shutdown(std::net::Shutdown::Write);
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let mut left: u64 = 4 << 20;
    let mut buf = [0u8; 8192];
    while left > 0 {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => left = left.saturating_sub(n as u64),
        }
    }
}

pub fn load_targets(path: &Path) -> Result<Targets> {
    let t: Targets = toml::from_str(&std::fs::read_to_string(path)?)?;
    if let Some(at) = &t.changeling
        && !at.starts_with("https://")
    {
        bail!("{}: changeling is an https:// address", path.display());
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wip in a fresh repo, and a stand-in `cake` that counts its runs and takes a second each.
    fn world() -> (tempfile::TempDir, Ui) {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        let git = |a: &[&str]| assert!(Command::new("git").current_dir(p).args(a).status().unwrap().success());
        git(&["init", "-q", "-b", "wip"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "w"]);
        std::fs::write(p.join("plan.toml"), "").unwrap();
        let cake = p.join("cake.sh");
        std::fs::write(
            &cake,
            format!("#!/bin/sh\necho x >> '{0}/runs'\nsleep 1\necho \"{{\\\"run\\\":$(wc -l < '{0}/runs' | tr -d ' ')}}\"\n", p.display()),
        )
        .unwrap();
        assert!(Command::new("chmod").args(["+x", &cake.to_string_lossy()]).status().unwrap().success());
        let targets: Targets = toml::from_str(&format!(
            "[[wip]]\nrepo = \"o/r\"\nclone = \"{0}\"\nbranch = \"wip\"\ndir = \"{0}\"\n",
            p.display()
        ))
        .unwrap();
        let mut ui = Ui::new(cake.to_string_lossy().to_string(), targets, vec![], None);
        ui.wait = Duration::from_millis(200);
        (t, ui)
    }

    fn runs(t: &tempfile::TempDir) -> usize {
        std::fs::read_to_string(t.path().join("runs")).unwrap_or_default().lines().count()
    }

    #[test]
    fn healthz_says_the_version_and_only_a_full_commit() {
        let h: serde_json::Value = serde_json::from_str(&healthz()).unwrap();
        assert_eq!(h["ok"], true);
        assert_eq!(h["version"], env!("CARGO_PKG_VERSION"));
        assert!(h["commit"].is_null() || h["commit"].as_str().is_some_and(|c| c.len() == 40));
        let full = "f020cb6a1b2c3d4e5f60718293a4b5c6d7e8f901";
        assert_eq!(build_commit(Some(full)), Some(full));
        assert_eq!(build_commit(Some("")), None);
        assert_eq!(build_commit(Some("f020cb6")), None);
        assert_eq!(build_commit(Some("unknown")), None);
        assert_eq!(build_commit(None), None);
    }

    #[test]
    fn a_slow_verb_runs_once_and_a_request_never_waits_for_it_past_the_wait() {
        let (t, ui) = world();
        let w = ui.wip(0).unwrap();
        let started = Instant::now();
        // nothing earlier to give: a Pending, within the wait, and a second ask joins the same run
        assert!(ui.shared(w, &["show"]).unwrap_err().is::<Pending>());
        assert!(ui.shared(w, &["show"]).unwrap_err().is::<Pending>());
        assert!(started.elapsed() < Duration::from_millis(900), "{:?}", started.elapsed());
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(runs(&t), 1, "two asks, one run");
        assert_eq!(ui.shared(w, &["show"]).unwrap(), (serde_json::json!({"run": 1}), true));
        assert!(ui.settled(w));
        // the plan changes: the earlier answer is served, said to be earlier, while the new run goes
        std::fs::write(t.path().join("plan.toml"), "# moved\n").unwrap();
        assert_eq!(ui.shared(w, &["show"]).unwrap(), (serde_json::json!({"run": 1}), false));
        assert!(!ui.settled(w), "a page built now is not kept");
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(ui.shared(w, &["show"]).unwrap(), (serde_json::json!({"run": 2}), true));
        assert_eq!(runs(&t), 2);
        assert!(ui.settled(w));
    }

    #[test]
    fn two_verbs_in_one_request_share_one_wait() {
        let (_t, ui) = world();
        let w = ui.wip(0).unwrap();
        ui.begin_request();
        let started = Instant::now();
        // the /t/N page asks for `show` and then `serve pr --dry-run`: both wait 200ms together
        assert!(ui.shared(w, &["show"]).unwrap_err().is::<Pending>());
        assert!(ui.shared(w, &["serve", "pr"]).unwrap_err().is::<Pending>());
        assert!(started.elapsed() < Duration::from_millis(350), "{:?}", started.elapsed());
    }
}
