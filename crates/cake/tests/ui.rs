//! `cake serve ui` against a fixture plan: every page, the Clax page contract, GET only, and drift
//! read from a snapshot file (no GitHub calls).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

fn git(d: &Path, a: &[&str]) {
    let o = Command::new("git").arg("-C").arg(d).args(a).output().unwrap();
    assert!(o.status.success(), "{a:?}: {}", String::from_utf8_lossy(&o.stderr));
}

const PLAN: &str = "[meta]\nbase='main'\ntrunk='main'\nbranch='stack/{n}-{id}'\n[[slice]]\nid='one'\ntitle='feat: one'\noutcome='Adds A'\ntake=['a.txt']\n[[slice]]\nid='two'\ntitle='feat: two'\ntake=['b.txt']\n[fridge]\nwhy='not ready'\ntake=['c.txt']\n";

struct Server {
    child: Child,
    addr: String,
    _d: tempfile::TempDir,
    /// the plan dir (plan.toml, cake.pins, and the snapshot `cake fetch` writes)
    dir: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Sets up the fixture plan (repo `o/r`, wip `wip/x`, two slices) and calls `before` with the
/// targets file's own directory, so a test can write a `shop-<owner>.json` there before the
/// server starts; `start()` is this with nothing extra.
fn start_with(before: impl FnOnce(&Path)) -> Server {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_path_buf();
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["config", "user.email", "t@t"]);
    git(&work, &["config", "user.name", "t"]);
    std::fs::write(work.join("a.txt"), "a\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "base"]);
    git(&work, &["checkout", "-qb", "wip/x"]);
    std::fs::write(work.join("a.txt"), "a\nA\n").unwrap();
    std::fs::write(work.join("b.txt"), "b\n").unwrap();
    std::fs::write(work.join("c.txt"), "c\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "wip: all"]);
    let dir = root.join("cake-x");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plan.toml"), PLAN).unwrap();
    std::fs::write(
        dir.join("cake.pins"),
        "[[pin]]\nslice = 'one'\ntree = 'abc123'\nbody_sha256 = 'def456'\n",
    )
    .unwrap();
    let t = root.join("targets.toml");
    std::fs::write(
        &t,
        format!(
            "[[wip]]\nrepo = 'o/r'\nclone = '{}'\nbranch = 'wip/x'\ndir = '{}'\n",
            work.display(),
            dir.display()
        ),
    )
    .unwrap();
    before(&root);
    let mut child = Command::new(env!("CARGO_BIN_EXE_cake"))
        .args(["serve", "ui", "--targets"])
        .arg(&t)
        .args(["--listen", "127.0.0.1:0", "--allow-host", "cake.tailnet.example"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let addr = line
        .trim()
        .strip_prefix("listening on http://")
        .unwrap_or_else(|| panic!("unexpected first line {line:?}"))
        .to_string();
    Server {
        child,
        addr,
        _d: d,
        dir,
    }
}

fn start() -> Server {
    start_with(|_| {})
}

fn request(s: &Server, method: &str, path: &str) -> (u16, String) {
    raw(s, &format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n\r\n"))
}

fn raw(s: &Server, text: &str) -> (u16, String) {
    let mut c = TcpStream::connect(&s.addr).unwrap();
    let _ = c.write_all(text.as_bytes());
    let mut out = String::new();
    let _ = c.read_to_string(&mut out);
    let status = out
        .split_whitespace()
        .nth(1)
        .unwrap_or_else(|| panic!("no reply (the server reset the connection?): {out:?}"))
        .parse()
        .unwrap();
    (status, out)
}

fn get(s: &Server, path: &str) -> String {
    let (st, body) = request(s, "GET", path);
    assert_eq!(st, 200, "{path}: {body}");
    body
}

/// Every internal address (`href` or `src` starting with `/`) reachable from the front page, with
/// its status and the page that links to it. The one place that says a cake page may not link to
/// an address the server does not answer.
fn crawl(s: &Server) -> Vec<(String, u16, String)> {
    let mut seen: Vec<(String, u16, String)> = vec![];
    let mut queue: Vec<(String, String)> = vec![("/".to_string(), "(start)".to_string())];
    while let Some((path, from)) = queue.pop() {
        if seen.iter().any(|(p, _, _)| *p == path) {
            continue;
        }
        assert!(seen.len() < 200, "the crawl does not end: {seen:?}");
        // bytes, not text: the pages link to images, and a PNG is not UTF-8 (`raw` would read it as no reply)
        let mut c = TcpStream::connect(&s.addr).unwrap();
        c.write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
            .unwrap();
        let mut bytes = vec![];
        let _ = c.read_to_end(&mut bytes);
        let body = String::from_utf8_lossy(&bytes).into_owned();
        let status: u16 = body
            .split_whitespace()
            .nth(1)
            .and_then(|w| w.parse().ok())
            .unwrap_or_else(|| panic!("no reply for {path} (linked from {from})"));
        seen.push((path.clone(), status, from));
        for attr in ["href=\"", "src=\""] {
            for piece in body.split(attr).skip(1) {
                let link = piece.split('"').next().unwrap_or("").replace("&amp;", "&");
                if link.starts_with('/') && !link.starts_with("//") {
                    queue.push((link, path.clone()));
                }
            }
        }
    }
    seen
}

fn dead(seen: &[(String, u16, String)]) -> Vec<String> {
    seen.iter()
        .filter(|(_, st, _)| *st != 200)
        .map(|(p, st, from)| format!("{st} {p} (linked from {from})"))
        .collect()
}

#[test]
fn no_page_links_to_an_address_the_server_does_not_answer() {
    let s = start();
    let seen = crawl(&s);
    assert_eq!(dead(&seen), Vec::<String>::new());
    // the crawl really went through the site: the target, both slices, the fridge and the pins
    for p in ["/t/0", "/t/0/s/one", "/t/0/s/two", "/t/0/fridge", "/t/0/pins"] {
        assert!(seen.iter().any(|(q, _, _)| q == p), "{p} was not reached: {seen:?}");
    }
}

#[test]
fn a_slice_whose_id_holds_a_slash_has_a_page_and_every_link_to_it_works() {
    let s = start();
    // ids as every plan served to GitHub has them: `pr/<name>`
    std::fs::write(
        s.dir.join("plan.toml"),
        PLAN.replace("id='one'", "id='pr/one'").replace("id='two'", "id='pr/two'"),
    )
    .unwrap();
    std::fs::write(
        s.dir.join("cake.pins"),
        "[[pin]]\nslice = 'pr/one'\ntree = 'abc123'\nbody_sha256 = 'def456'\n",
    )
    .unwrap();
    let b = get(&s, "/t/0/s/pr/one");
    assert!(b.contains("feat: one"), "{b}");
    let seen = crawl(&s);
    assert_eq!(dead(&seen), Vec::<String>::new());
    for p in ["/t/0/s/pr/one", "/t/0/s/pr/two"] {
        assert!(seen.iter().any(|(q, _, _)| q == p), "{p} was not reached: {seen:?}");
    }
    // an id that is not a slice of the plan is still not found
    let (st, _) = request(&s, "GET", "/t/0/s/pr/none");
    assert_eq!(st, 404);
    let (st, _) = request(&s, "GET", "/t/0/s/");
    assert_eq!(st, 404);
}

#[test]
fn the_shop_page_is_titled_cake_shop_and_lists_each_wip() {
    let s = start();
    let b = get(&s, "/");
    assert!(b.contains("<title>cake shop</title>"));
    assert!(b.contains("<h1>cake shop</h1>"));
    // no GitHub shop snapshot for owner "o": the configured target still shows, in words
    assert!(b.contains("href=\"/t/0\"") && b.contains("o/r") && b.contains("wip/x"));
}

#[test]
fn a_target_that_cannot_be_read_says_so_in_a_sentence_not_in_command_output() {
    let s = start();
    // the plan's base becomes a ref the clone does not have, so `cake show` fails with a git error
    std::fs::write(
        s.dir.join("plan.toml"),
        PLAN.replace("base='main'", "base='no-such-ref'"),
    )
    .unwrap();
    let b = get(&s, "/t/0");
    assert!(b.contains("The slices cannot be shown right now"), "{b}");
    for raw in ["fatal:", "Error:", "unknown revision", "bad object", "no-such-ref^"] {
        assert!(!b.contains(raw), "raw command output {raw:?} on the page: {b}");
    }
}

#[test]
fn the_shop_page_explains_how_cake_works_with_no_commerce_words() {
    let s = start();
    let b = get(&s, "/");
    assert!(b.contains("<h2>How cake works</h2>"));
    for step in ["wip", "plan", "ice", "bake", "serve", "Changeling"] {
        assert!(b.contains(step), "how-it-works step {step:?} missing: {b}");
    }
    // a shop window, never a storefront
    let lower = b.to_ascii_lowercase();
    for word in ["buy", "price", "cart", "checkout", "sale"] {
        assert!(!lower.contains(word), "commerce word {word:?} on the shop page");
    }
}

#[test]
fn the_shop_window_reads_its_github_snapshot_file_never_the_network() {
    let snapshot = serde_json::json!({
        "owner": "o",
        "branch": "wip/x",
        "observed": "2026-11-22",
        "repos": [{
            "repo": "other",
            "default_branch": "main",
            "ahead_by": 2,
            "behind_by": 1,
            "status": "diverged",
            "last_commit": "2026-11-20T00:00:00Z",
            "prs_ready": 1,
            "prs_draft": 2,
            "private": true,
            "description": "another repo of o",
            "language": "Rust",
            "pushed_at": "2026-11-21T00:00:00Z",
        }]
    });
    let s = start_with(|root| {
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    let b = get(&s, "/");
    assert!(b.contains("other"), "{b}");
    assert!(b.contains("another repo of o"));
    assert!(b.contains("Rust"));
    assert!(b.contains("private"));
    assert!(b.contains("no cake plan yet"), "other has no target configured: {b}");
    assert!(!b.contains("unavailable"), "a present snapshot is not an outage: {b}");
    assert!(
        b.contains("href=\"/t/0\"") && b.contains("o/r"),
        "the configured target o/r is not in the snapshot and still gets its link: {b}"
    );
    assert!(b.contains("GitHub data observed 2026-11-22."), "the snapshot's age is shown: {b}");
    // each wip links to its diff in Changeling, in Changeling's own address shape
    // (empathic/changeling docs/remote-relay.md: `<host>/gh/o/r/compare/base...head`, slashes kept)
    assert!(
        b.contains("<a href=\"https://changeling.tail556f5b.ts.net/gh/o/other/compare/main...wip/x\">o/other wip/x diff in Changeling</a>"),
        "a snapshot repo's wip against its default branch: {b}"
    );
    assert!(
        b.contains("<a href=\"https://changeling.tail556f5b.ts.net/gh/o/r/compare/wip/x\">o/r wip/x diff in Changeling</a>"),
        "a target the snapshot does not list: base left out, so Changeling uses the default branch: {b}"
    );
    assert!(b.contains(".chip a{color:inherit}"), "a link in a coloured chip takes the chip's text colour");
}

#[test]
fn every_page_follows_the_clax_page_contract() {
    let s = start();
    for p in ["/", "/t/0", "/t/0/s/one", "/t/0/fridge", "/t/0/pins"] {
        let b = get(&s, p);
        assert!(b.contains("<title>") && b.contains("</title>"), "{p}: title");
        assert!(b.contains(":root{--ink:"), "{p}: tokens on :root");
        assert!(b.contains("prefers-color-scheme:dark"), "{p}: dark mode");
        assert!(b.contains("body{background:var(--page)"), "{p}: explicit body background");
        assert!(b.contains("width=device-width"), "{p}: phone width");
    }
}

#[test]
fn the_target_page_has_its_sections_and_no_raw_json_dump() {
    let s = start();
    let b = get(&s, "/t/0");
    assert!(b.contains("<h1>o/r</h1>"), "h1 is the repo, not repo+branch: {b}");
    for h2 in ["<h2>Slices</h2>", "<h2>Differences from GitHub</h2>", "<h2>Fridge</h2>", "<h2>Pins</h2>"] {
        assert!(b.contains(h2), "{h2} missing: {b}");
    }
    assert!(!b.contains("<pre"), "no raw dump on the target page: {b}");
    // the stack heading names what it stands on, not the bare word "stack"
    assert!(b.contains("On main, starting with"), "{b}");
    // the wip's diff against the plan's trunk, in Changeling
    assert!(
        b.contains("<a href=\"https://changeling.tail556f5b.ts.net/gh/o/r/compare/main...wip/x\">o/r wip/x diff in Changeling</a>"),
        "{b}"
    );
}

#[test]
fn the_target_page_shows_the_stack_in_order_and_whether_it_is_iced() {
    let s = start();
    let b = get(&s, "/t/0");
    assert!(b.contains("iced"), "{b}");
    let one = b.find("1/2 Adds A").expect("slice one in the stack");
    let two = b.find("2/2 feat: two").expect("slice two in the stack");
    assert!(one < two);
    assert!(b.contains("href=\"/t/0/s/one\""));
    assert!(b.contains("pinned"));
    assert!(b.contains("no GitHub snapshot"));
}

#[test]
fn a_slice_page_shows_its_hunks_and_its_derived_pr_body() {
    let s = start();
    let b = get(&s, "/t/0/s/one");
    assert!(b.contains("a.txt#"), "hunks: {b}");
    assert!(!b.contains("b.txt#"), "only its own hunks");
    assert!(b.contains("<h2>derived PR</h2>"));
    assert!(b.contains("1/2 Adds A"), "the derived title: {b}");
    assert!(b.contains("pinned"));
}

#[test]
fn drift_is_read_from_the_snapshot_not_from_github() {
    let s = start();
    // a recorded PR for slice one, with a title the plan does not derive
    let golden = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../cake-gh/tests/golden/github/cake/pulls-create-2.json"),
    )
    .unwrap();
    let mut pr: serde_json::Value = serde_json::from_str(&golden).unwrap();
    pr["head"]["ref"] = "stack/1-one".into();
    pr["base"]["ref"] = "main".into();
    pr["title"] = "a stale title".into();
    pr["number"] = 7.into();
    std::fs::write(s.dir.join("github.pulls.json"), serde_json::json!([pr]).to_string()).unwrap();
    let b = get(&s, "/t/0/s/one");
    assert!(b.contains("<h2>drift</h2>"));
    assert!(b.contains("a stale title"), "the difference names GitHub's title: {b}");
    let t = get(&s, "/t/0");
    assert!(t.contains("difference(s) from the GitHub snapshot"), "{t}");
}

#[test]
fn the_fridge_and_pins_pages() {
    let s = start();
    let f = get(&s, "/t/0/fridge");
    assert!(f.contains("not ready") && f.contains("c.txt"));
    let p = get(&s, "/t/0/pins");
    assert!(p.contains("abc123") && p.contains("def456") && p.contains("/t/0/s/one"));
}

#[test]
fn there_are_no_write_endpoints() {
    let s = start();
    for m in ["POST", "PUT", "PATCH", "DELETE"] {
        assert_eq!(request(&s, m, "/t/0/pins").0, 405, "{m}");
    }
    assert_eq!(request(&s, "GET", "/nope").0, 404);
    assert_eq!(request(&s, "GET", "/t/9").0, 500);
    assert_eq!(request(&s, "HEAD", "/").0, 200);
}

#[test]
fn page_text_is_escaped() {
    let s = start();
    let (st, b) = request(&s, "GET", "/t/0/s/%3Cscript%3E");
    assert_eq!(st, 404);
    assert!(!b.contains("<script>"));
    // an error page carries the text of the failure, escaped
    let (st, b) = request(&s, "GET", "/t/<script>");
    assert_eq!(st, 500);
    assert!(!b.contains("<script>"));
}

#[test]
fn a_foreign_host_header_is_refused_so_dns_rebinding_reads_nothing() {
    let s = start();
    for host in ["evil.example", "127.0.0.1.evil.example", "localhost.evil.example", ""] {
        let (st, b) = raw(&s, &format!("GET /t/0 HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        assert_eq!(st, 403, "Host {host:?}");
        assert!(!b.contains("wip/x"), "nothing of the plan leaks to Host {host:?}");
    }
    // no Host at all
    assert_eq!(raw(&s, "GET /t/0 HTTP/1.0\r\n\r\n").0, 403);
    // what is accepted: loopback names, any .localhost, a port, and an --allow-host
    for host in ["localhost:8791", "127.0.0.1", "[::1]:80", "cake.localhost", "CAKE.tailnet.example"] {
        let (st, _) = raw(&s, &format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        assert_eq!(st, 200, "Host {host:?}");
    }
}

#[test]
fn a_non_loopback_listen_address_is_refused() {
    for addr in ["0.0.0.0:0", "192.168.1.5:0", "[::]:0"] {
        let o = Command::new(env!("CARGO_BIN_EXE_cake"))
            .args(["serve", "ui", "--targets", "/nonexistent", "--listen", addr])
            .output()
            .unwrap();
        assert!(!o.status.success(), "{addr}");
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("not a loopback address"),
            "{addr}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
}

#[test]
fn an_oversized_request_is_cut_off_not_buffered() {
    let s = start();
    let long = "a".repeat(100_000);
    let (st, _) = raw(&s, &format!("GET /{long} HTTP/1.1\r\nHost: localhost\r\n\r\n"));
    assert_eq!(st, 414);
    let (st, _) = raw(&s, &format!("GET / HTTP/1.1\r\nHost: localhost\r\nX-Pad: {long}\r\n\r\n"));
    assert_eq!(st, 431);
    // and the server still answers
    assert_eq!(request(&s, "GET", "/").0, 200);
}

#[test]
fn a_stalled_connection_does_not_block_the_others() {
    let s = start();
    let _held: Vec<TcpStream> = (0..4).map(|_| TcpStream::connect(&s.addr).unwrap()).collect();
    let t = std::time::Instant::now();
    // the index runs no verb, so only blocking (a stalled read waits 5s) can make it slow
    assert_eq!(request(&s, "GET", "/").0, 200);
    assert!(t.elapsed() < std::time::Duration::from_secs(4), "{:?}", t.elapsed());
}

#[test]
fn a_page_is_cached_until_its_plan_changes() {
    let s = start();
    let first = get(&s, "/t/0/s/one");
    let t = std::time::Instant::now();
    let again = get(&s, "/t/0/s/one");
    let cached = t.elapsed();
    assert_eq!(first, again);
    // a cached page is file reads and one `git rev-parse`; a fresh one (another slice, never
    // cached) also runs two cake verbs. Compared with each other, so no absolute time matters.
    let t = std::time::Instant::now();
    let _ = get(&s, "/t/0/s/two");
    let fresh = t.elapsed();
    assert!(cached < fresh, "cached {cached:?}, fresh {fresh:?}");
    // the plan changes: the title of slice one is now different, and the page follows
    std::fs::write(
        s.dir.join("plan.toml"),
        PLAN.replace("outcome='Adds A'", "outcome='Adds Alpha'"),
    )
    .unwrap();
    assert!(get(&s, "/t/0/s/one").contains("1/2 Adds Alpha"));
}

#[test]
fn the_pages_say_which_wip_commit_and_how_old_the_snapshot_is() {
    let s = start();
    let b = get(&s, "/t/0");
    assert!(b.contains("no GitHub snapshot (cake fetch writes it)"), "{b}");
    assert!(b.contains("wip <code>"), "{b}");
    std::fs::write(s.dir.join("github.pulls.json"), "[]").unwrap();
    let b = get(&s, "/t/0/s/one");
    // fresh: seconds old (never a fixed number; a loaded machine takes its time)
    let at = b.find("GitHub snapshot ").unwrap_or_else(|| panic!("{b}")) + "GitHub snapshot ".len();
    let age = b[at..].split(" old").next().unwrap();
    assert!(age.ends_with('s') && age[..age.len() - 1].parse::<u32>().is_ok(), "{age:?}");
}

/// The reply to `method path` as raw bytes (the images are not text).
fn bytes(s: &Server, method: &str, path: &str) -> Vec<u8> {
    let mut c = TcpStream::connect(&s.addr).unwrap();
    let _ = c.write_all(format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes());
    let mut out = Vec::new();
    let _ = c.read_to_end(&mut out);
    out
}

#[test]
fn the_favicon_and_status_marks_are_served_and_every_image_has_alt_text() {
    let s = start();
    // every page links the favicon, and every <img> on every page has non-empty alt text
    for p in ["/", "/t/0", "/t/0/s/one", "/t/0/fridge", "/t/0/pins"] {
        let b = get(&s, p);
        assert!(b.contains("rel=\"icon\"") && b.contains("/assets/favicon-32.png"), "{p}");
        assert!(
            b.contains("<link rel=\"icon\" type=\"image/svg+xml\" href=\"/assets/mark.svg\">"),
            "{p}: svg favicon"
        );
        for img in b.split("<img ").skip(1) {
            let tag = img.split('>').next().unwrap();
            let alt = tag.split("alt=\"").nth(1).and_then(|a| a.split('"').next());
            assert!(alt.is_some_and(|a| !a.trim().is_empty()), "{p}: <img {tag}> has no alt text");
        }
    }
    // the three marks: iced (check) and the fridge link (snowflake) on the target page, pinned (lock)
    let t = get(&s, "/t/0");
    assert!(t.contains("mark-iced.png") && t.contains("check mark icon"), "{t}");
    assert!(t.contains("mark-fridge.png") && t.contains("snowflake icon"), "{t}");
    assert!(t.contains("mark-pinned.png") && t.contains("lock icon"), "{t}");
    // each image is a PNG with its length, GET and HEAD alike; /favicon.ico is the favicon
    for path in [
        "/assets/favicon-32.png",
        "/assets/apple-touch-icon.png",
        "/assets/mark-iced.png",
        "/assets/mark-pinned.png",
        "/assets/mark-fridge.png",
        "/favicon.ico",
    ] {
        let r = bytes(&s, "GET", path);
        let at = r.windows(4).position(|w| w == b"\r\n\r\n").expect("a header") + 4;
        let head = String::from_utf8_lossy(&r[..at]).to_ascii_lowercase();
        assert!(head.starts_with("http/1.1 200") && head.contains("content-type: image/png"), "{path}: {head}");
        assert_eq!(&r[at..at + 8], b"\x89PNG\r\n\x1a\n", "{path}: not a PNG");
        assert!(head.contains(&format!("content-length: {}", r.len() - at)), "{path}: {head}");
        let h = bytes(&s, "HEAD", path);
        assert_eq!(h.len(), at, "{path}: HEAD sends no body");
    }
    // anything else under /assets is a 404, and a foreign Host still reads nothing
    let (st, _) = request(&s, "GET", "/assets/nothing.png");
    assert_eq!(st, 404);
    let (st, _) = raw(&s, "GET /assets/mark-iced.png HTTP/1.1\r\nHost: evil.example\r\n\r\n");
    assert_eq!(st, 403);
}

#[test]
fn the_mark_is_served_as_svg_with_the_right_content_type() {
    let s = start();
    let r = bytes(&s, "GET", "/assets/mark.svg");
    let at = r.windows(4).position(|w| w == b"\r\n\r\n").expect("a header") + 4;
    let head = String::from_utf8_lossy(&r[..at]).to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("content-type: image/svg+xml"), "{head}");
    assert!(String::from_utf8_lossy(&r[at..]).trim_start().starts_with("<svg"), "not an svg body");
}
