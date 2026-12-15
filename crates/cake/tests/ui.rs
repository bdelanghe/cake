//! `cake serve ui` against a fixture plan: every page, the rules every page keeps (one layout, a
//! budget of links, a name for everything, no dead link), the Clax page contract, GET only, and
//! drift read from a snapshot file (no GitHub calls).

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
    start_with_args(before, &[])
}

/// `start_with`, and `extra` flags (e.g. `--demo`) on the `cake serve ui` command line.
fn start_with_args(before: impl FnOnce(&Path), extra: &[&str]) -> Server {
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
            "changeling = 'https://changeling.example/'\n[[wip]]\nrepo = 'o/r'\nclone = '{}'\nbranch = 'wip/x'\ndir = '{}'\n",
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
        .args(extra)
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
                // a browser never sends the part after `#`: it is a place on the page it got
                let link = link.split('#').next().unwrap_or("").to_string();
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

/// The links and the text of a page, tags dropped: what is left for a reader of the words.
fn text_of(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// The most links one screen may hold, the sign's doors included (ui.rs `TARGET_BUDGET`).
const TARGET_BUDGET: usize = 12;

/// The rules every page keeps, whatever its route and whatever its status: what `body` (the page
/// at `path`) breaks, one sentence each. One shared layout; at most [`TARGET_BUDGET`] links and no
/// other control; a name for every link, image, drawing and navigation; nothing behind a toggle
/// and no table.
fn rules(path: &str, body: &str) -> Vec<String> {
    let mut broken = vec![];
    let mut say = |what: String| broken.push(format!("{path}: {what}"));
    // one shared layout
    for (part, times) in [
        // one awning: the doors (the shop's navigation), or on a page with no doors a drawn one
        ("class=\"awning\"", 1),
        ("<header class=\"sign\">", 1),
        // the shop's name is the README's wordmark with "shop" in the same lettering, one image
        // per ink, each named "cake shop" (CSS shows the light ink on the cream sticker); its
        // burst takes no click
        ("<p class=\"name\"><img class=\"wordmark ink-light\" src=\"/assets/wordmark-shop.svg\" alt=\"cake shop\"><img class=\"wordmark ink-dark\" src=\"/assets/wordmark-shop-dark.svg\" alt=\"cake shop\"><span class=\"burst\" aria-hidden=\"true\">", 1),
        ("<main>", 1),
        ("<h1", 1),
        ("<title>", 1),
    ] {
        let found = body.matches(part).count();
        if found != times {
            say(format!("{part} is there {found} time(s), not {times}"));
        }
    }
    // the click budget
    let links = body.matches("<a ").count();
    if links > TARGET_BUDGET {
        say(format!("{links} links, over the budget of {TARGET_BUDGET}"));
    }
    for control in ["<button", "<input", "<select", "<textarea", "<details", "<summary", "<table", "onclick"] {
        if body.contains(control) {
            say(format!("{control} on the page"));
        }
    }
    // accessible names
    for piece in body.split("<a ").skip(1) {
        let tag = piece.split('>').next().unwrap_or("");
        let inner = piece[tag.len()..].split("</a>").next().unwrap_or("");
        if !tag.contains("href=\"") {
            say(format!("a link with no address: <a {tag}>"));
        }
        if text_of(inner).trim().is_empty() {
            say(format!("a link with no words: <a {tag}>"));
        }
    }
    for piece in body.split("<img ").skip(1) {
        let tag = piece.split('>').next().unwrap_or("");
        // the mark on the sign is decoration (the shop's name is beside it); every other image says what it is
        let alt = tag.split("alt=\"").nth(1).and_then(|a| a.split('"').next());
        let named = alt.is_some_and(|a| !a.trim().is_empty());
        if alt.is_none() || (!named && !tag.contains("src=\"/assets/mark.svg\"")) {
            say(format!("an image with no alt text: <img {tag}>"));
        }
    }
    for piece in body.split("<svg ").skip(1) {
        let tag = piece.split('>').next().unwrap_or("");
        if !tag.contains("aria-hidden=\"true\"") {
            say(format!("a drawing a screen reader is not told to skip: <svg {tag}>"));
        }
    }
    for piece in body.split("<nav").skip(1) {
        let tag = piece.split('>').next().unwrap_or("");
        if !tag.contains("aria-label=\"") {
            say(format!("a navigation with no name: <nav{tag}>"));
        }
    }
    broken
}

/// The fixture with more of everything than one screen holds: baker `o` with a snapshot of five
/// repositories (one behind its default branch, one with pull requests and no plan, one with
/// another wip branch: fleet work, each on its cake's own screen; and a slice of that last one on
/// the counter, the one thing that waits on his hand), a second baker `p` with no snapshot, and a
/// plan of nine slices, every one pinned.
fn start_full() -> Server {
    start_with(|root| {
        let repos: Vec<serde_json::Value> = ["alpha", "beta", "gamma", "delta", "r"]
            .iter()
            .enumerate()
            .map(|(n, name)| {
                let behind = if n == 0 { 3 } else { 0 };
                // beta: no plan file; delta: a plan with no slices (all in the fridge)
                let plan = match n {
                    1 => serde_json::Value::Null,
                    3 => serde_json::json!(0),
                    _ => serde_json::json!(3),
                };
                let wips: Vec<&str> = if n == 2 { vec!["wip/old"] } else { vec![] };
                serde_json::json!({
                    "repo": name,
                    "default_branch": "main",
                    "ahead_by": 2,
                    "behind_by": behind,
                    "status": "ahead",
                    "last_commit": "2026-11-20T00:00:00Z",
                    "prs_ready": 1,
                    "prs_draft": 0,
                    "private": false,
                    "description": "a repo of o",
                    "language": "Rust",
                    "pushed_at": "2026-11-21T00:00:00Z",
                    "plan_slices": plan,
                    "other_wips": wips,
                    "other_wips_more": false,
                })
            })
            .collect();
        // and one thing that waits on his hand: a slice of gamma on the counter
        let counter = serde_json::json!([{ "repo": "gamma", "numbers": [7], "more": false }]);
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed": "2026-11-22", "observed_at": "2026-11-22T03:10:00Z", "repos": repos, "counter": counter });
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
        // nine slices, each pinned
        let (head, fridge) = PLAN.split_once("[fridge]").unwrap();
        let mut plan = head.to_string();
        let mut pins = String::from("[[pin]]\nslice = 'one'\ntree = 'abc123'\nbody_sha256 = 'def456'\n[[pin]]\nslice = 'two'\ntree = 'abc123'\nbody_sha256 = 'def456'\n");
        for n in 3..=9 {
            plan += &format!("[[slice]]\nid='s{n}'\ntitle='feat: s{n}'\n");
            pins += &format!("[[pin]]\nslice = 's{n}'\ntree = 'abc123'\nbody_sha256 = 'def456'\n");
        }
        plan += "[fridge]";
        plan += fridge;
        std::fs::write(root.join("cake-x").join("plan.toml"), plan).unwrap();
        std::fs::write(root.join("cake-x").join("cake.pins"), pins).unwrap();
        // a second baker: the same clone served as p/q, with the two-slice plan
        let q = root.join("cake-q");
        std::fs::create_dir_all(&q).unwrap();
        std::fs::write(q.join("plan.toml"), PLAN).unwrap();
        let targets = root.join("targets.toml");
        let mut t = std::fs::read_to_string(&targets).unwrap();
        t += &format!(
            "[[wip]]\nrepo = 'p/q'\nclone = '{}'\nbranch = 'wip/x'\ndir = '{}'\n",
            root.join("work").display(),
            q.display()
        );
        std::fs::write(&targets, t).unwrap();
    })
}

#[test]
fn every_route_keeps_the_same_rules() {
    let s = start_full();
    let seen = crawl(&s);
    assert_eq!(dead(&seen), Vec::<String>::new());
    let mut pages: Vec<String> = seen
        .iter()
        .map(|(p, _, _)| p.clone())
        .filter(|p| !p.starts_with("/assets/"))
        .collect();
    // the pages no link leads to: what is not there, what cannot be shown, a screen past the end
    // (`/attention` with no baker: the cards of every baker, reached from `/mine` as `?page=1`)
    for p in ["/nope", "/t/9", "/?page=0", "/?baker=nobody", "/attention?page=99", "/attention?baker=nobody", "/t/0?page=99", "/bakers", "/attention"] {
        pages.push(p.to_string());
    }
    let mut broken: Vec<String> = vec![];
    for p in &pages {
        let (_, body) = request(&s, "GET", p);
        broken.extend(rules(p, &body));
    }
    // a method that is not allowed, and a request from a foreign Host
    let (status, body) = request(&s, "POST", "/");
    assert_eq!(status, 405);
    broken.extend(rules("POST /", &body));
    let (status, body) = raw(&s, "GET / HTTP/1.1\r\nHost: evil.example\r\n\r\n");
    assert_eq!(status, 403);
    broken.extend(rules("a foreign Host", &body));
    assert_eq!(broken, Vec::<String>::new());
    // the crawl went through every kind of screen, and past the first screen of every rotary
    for p in [
        "/?baker=o",
        "/?baker=p",
        "/?baker=o&page=2",
        // a baker's cake of the day leads to what needs him from that baker
        "/attention?baker=o",
        "/how",
        "/c/o/alpha",
        "/t/0",
        "/t/0?page=2",
        "/t/0?page=3",
        "/t/0/s/one",
        "/t/0/s/s9",
        "/t/0/fridge",
        "/t/0/pins",
        "/t/0/pins?page=2",
        "/t/0/pins?page=3",
        "/t/1",
        "/how?page=2",
        "/how?page=6",
        // the sign's first door: all his work, held to the same rules as every screen
        "/mine",
    ] {
        assert!(seen.iter().any(|(q, _, _)| q == p), "{p} was not reached: {seen:?}");
    }
}

#[test]
fn a_screen_past_the_end_of_a_rotary_is_not_found() {
    let s = start_full();
    for p in ["/?baker=o&page=3", "/?page=0", "/?page=x", "/?baker=nobody", "/attention?page=5", "/attention?baker=nobody", "/attention?baker=o&page=5","/t/0?page=10", "/t/0/pins?page=4", "/t/0/fridge?page=2", "/bakers?page=2", "/c/o/nothing", "/c/p/q", "/how?page=7", "/how?page=0"] {
        assert_eq!(request(&s, "GET", p).0, 404, "{p}");
    }
}

#[test]
fn every_repository_shows_once_across_the_window() {
    let s = start_full();
    // the cake of the day heads every screen of the window; the shelf runs on across the screens
    let first = get(&s, "/?baker=o");
    let mut all = String::new();
    for page in 1..=5 {
        let (st, b) = request(&s, "GET", &format!("/?baker=o&page={page}"));
        if st != 200 {
            break;
        }
        all += &b;
    }
    for name in ["alpha", "beta", "gamma", "delta"] {
        let shown = all.matches(&format!("class=\"cake-name\">{name}<")).count()
            + first.matches(&format!("class=\"day-name\">{name}<")).count();
        assert_eq!(shown, 1, "{name} shows {shown} times: {all}");
    }
}

#[test]
fn the_window_shows_the_cake_of_the_day_first_and_three_drawn_cakes_a_screen() {
    let s = start_full();
    let b = get(&s, "/");
    assert!(b.contains("<title>cake shop: cakes by o</title>"), "{b}");
    // the heading is there for a screen reader; to the eye the open door on the sign says it
    assert!(b.contains("<h1 class=\"vh\">Cakes by o</h1>"), "{b}");
    // attention first: the cake of the day comes before the shelf, and is one link to what needs him
    let day = b.find("Cake of the day").expect("the cake of the day");
    let shelf = b.find("<ul class=\"shelf\"").expect("the shelf");
    assert!(day < shelf, "{b}");
    assert!(b.contains("<a class=\"feature\" href=\"/attention?baker=o\" aria-describedby=\"day-more\">"), "{b}");
    // the link's own name is one short line that ends with where it leads; the whole sentence and
    // the drawing in words are the paragraph that describes it, outside the link
    assert!(
        b.contains("<span class=\"vh\">. Open what needs you.</span></span></a><p id=\"day-more\" class=\"vh\">1 slice of o/gamma is on the counter"),
        "{b}"
    );
    assert_eq!(b.matches("id=\"day-more\"").count(), 1, "{b}");
    // what waits on his hand, never fleet work: the slice on the counter, not the other wip
    // branch, the wip behind or the plan to put right
    assert!(b.contains("<span class=\"day-loud\">1 slice on the counter!</span><span class=\"day-name\">gamma</span>"), "{b}");
    assert!(!b.contains("Too many wips!") && !b.contains("behind!") && !b.contains("fleet work"), "{b}");
    // the cake of the day is the grand one: a crown and sparkles, and confetti when the page opens
    assert_eq!(b.matches("class=\"sparkle\"").count(), 4, "{b}");
    assert!(b.contains("<div class=\"confetti\" aria-hidden=\"true\">"), "{b}");
    // three cakes, each drawn and each one link to its own screen; only its name to see, the
    // sentence about it in the link's name
    assert_eq!(b.matches("<a class=\"cake\" ").count(), 3, "{b}");
    // the shelf has a heading of its own, so its cakes are not heard under "Cake of the day"
    assert!(b.contains("</section><h2 class=\"vh\">On the shelf</h2><ul class=\"shelf\" role=\"list\">"), "{b}");
    assert!(b.contains("<span class=\"cake-name\">alpha</span><span class=\"vh\">: 3 slices planned in its own tree.</span>"), "{b}");
    assert!(b.contains("<a class=\"cake\" href=\"/c/o/alpha\"><svg class=\"cake-art\""), "{b}");
    assert!(b.contains("<a class=\"cake\" href=\"/c/o/beta\"><svg class=\"cake-art\""), "{b}");
    // always more, never how many; the navigation is named for what it is, not after its one link
    assert!(b.contains("<nav class=\"rotary\" aria-label=\"Other screens\"><a class=\"arrow next\" href=\"/?baker=o&amp;page=2\"><span class=\"vh\">More cakes by o</span><svg "), "{b}");
    assert!(!b.contains("Earlier"), "the first screen has nothing before it: {b}");
    assert!(
        b.contains("<span class=\"vh\">Read from GitHub on </span><time datetime=\"2026-11-22T03:10:00Z\" data-local>22 November</time>"),
        "{b}"
    );
    // the instant is shown as the viewer's own local day, by the browser
    assert!(b.contains("querySelectorAll('time[data-local]')") && b.contains("toLocaleDateString"), "{b}");
    // the cake of the day is not on the shelf too
    assert!(!b.contains("<span class=\"cake-name\">gamma</span>"), "{b}");
    // it shouts why it needs him, from what was found, not a name made up from the cake's own,
    // and a screen reader hears the drawing in words
    assert!(b.contains("<span class=\"day-loud\">1 slice on the counter!</span>"), "{b}");
    assert!(b.contains("The cake of the day wears a crown, with sparkles all around."), "{b}");
    // the bakers are the awning: every baker's panel, a drawn baker and the name, on every
    // screen, and the panel of the baker whose door the page is behind is the one marked; the
    // cakes on it are that baker's alone. No way back is needed: the other panels are it.
    // the window is the very page its baker's door leads to; a cake's screen is further in behind it
    assert!(b.contains("<nav class=\"awning\" aria-label=\"Shop\"><ul class=\"doors\" role=\"list\">"), "{b}");
    assert!(b.contains("<a href=\"/?baker=o\" aria-current=\"page\"><svg class=\"baker-art\""), "{b}");
    assert!(b.contains("<a href=\"/?baker=p\"><svg class=\"baker-art\""), "{b}");
    assert!(!b.contains("Back to all bakers"), "{b}");
    assert!(get(&s, "/bakers").contains("<a href=\"/?baker=p\">Cakes by p</a>"));
    // only the name to see; the link's whole name says where it leads, as the list of bakers does
    assert_eq!(b.matches("<span class=\"vh\">Cakes by </span>").count(), 2, "{b}");
    let inside = get(&s, "/t/0/pins");
    assert!(inside.contains("<a href=\"/?baker=o\" aria-current=\"true\"><svg class=\"baker-art\""), "{inside}");
    // the name is drawn as a sign, over its real text
    assert!(b.contains("<svg class=\"lettering\""), "{b}");
    assert!(b.contains("</svg><span class=\"vh\">o</span></a>"), "{b}");
    // and the mascot is told in words
    assert!(b.contains("The drawing: a ") && b.contains("-tier cake with a face, a crown"), "{b}");
    // the last screen holds the configured target, and only a way back
    let last = get(&s, "/?baker=o&page=2");
    // a later screen says which one it is, in the tab's title and the heading alike
    assert!(last.contains("<title>cake shop: cakes by o, screen 2</title>"), "{last}");
    assert!(last.contains("<h1 class=\"vh\">Cakes by o, screen 2</h1>"), "{last}");
    assert!(last.contains("<a class=\"cake\" href=\"/t/0\">"), "{last}");
    assert!(last.contains("9 slices planned, none served yet."), "{last}");
    assert!(last.contains("<a class=\"arrow\" href=\"/?baker=o\">") && last.contains("<span class=\"vh\">Earlier cakes by o</span>"), "{last}");
    assert!(!last.contains("class=\"arrow next\""), "{last}");
    // a baker with no snapshot says so, and still shows the cake set up here
    let p = get(&s, "/?baker=p");
    assert!(p.contains("No reading of p from GitHub yet") && p.contains("href=\"/t/1\""), "{p}");
}

/// Bobby, 2026-12-12: "the UI moves what needs you to the right spot but shouldn't say it", and
/// one thing a screen through six screens was too slow. So `/attention` is what waits on his hand
/// (a signature, a word, a review), every card on one screen, with no heading drawn; fleet work
/// (a wip behind, other wip branches, a plan to put right) is on its cake's own screen.
#[test]
fn what_needs_his_hand_is_all_on_one_screen_and_fleet_work_is_on_its_cake() {
    let s = start_full();
    let a = get(&s, "/attention");
    // where it sits says what it is: the heading is for a screen reader alone
    assert!(a.contains("<h1 class=\"vh\">What needs you</h1>"), "{a}");
    assert!(a.contains("<div class=\"shop quiet\">"), "{a}");
    // his hand: the slice on the counter, every word of it, its next action, and a button to its cake
    assert!(a.contains("<ul class=\"needs\" role=\"list\"><li id=\"need-1\">"), "{a}");
    assert!(a.contains("<h2 class=\"day-name\">gamma</h2><p class=\"day-by\">baked by o</p>"), "{a}");
    assert!(a.contains("1 slice of o/gamma is on the counter: pull request 7, which is ready, with every check passed, and waits only for your key."), "{a}");
    assert!(
        a.contains("<p class=\"acts\"><a class=\"button\" href=\"https://github.com/o/gamma/pull/7\">Land pull request 7</a><a class=\"button\" href=\"/c/o/gamma\">Open gamma</a></p>"),
        "{a}"
    );
    assert!(!a.contains("Open the "), "{a}");
    // no fleet work, and no screen after this one
    for fleet in ["other wip branches", "fleet work", "behind main", "not in the repository", "has no slices"] {
        assert!(!a.contains(fleet), "{fleet}: {a}");
    }
    assert!(!a.contains("class=\"arrow"), "{a}");
    assert_eq!(request(&s, "GET", "/attention?page=2").0, 404);
    // fleet work is on its cake's own screen
    assert!(get(&s, "/c/o/gamma").contains("o/gamma has other wip branches where one belongs. Next: fold them into wip/x."));
    let alpha = get(&s, "/c/o/alpha");
    assert!(alpha.contains("The wip of o/alpha is 3 commits behind main, so no slice can be served. Standing it on main is fleet work, not yours, and it is pending."), "{alpha}");
    // standing is never his: nothing tells him to run cake stand
    assert!(!alpha.contains("run cake stand"), "{alpha}");
    assert!(get(&s, "/c/o/beta").contains("o/beta has pull requests open but its plan is not in the repository."));
    // a plan that is there but has no slices is not called missing, and its next step is true
    let delta = get(&s, "/c/o/delta");
    assert!(
        delta.contains("o/delta has 1 pull request open, but the plan on its wip (cake/live/pr.toml) has no slices: the whole wip is in the fridge, so no open pull request is one of its slices."),
        "{delta}"
    );
    assert!(!delta.contains("not in the repository"), "{delta}");
    // nothing waits on his hand: the window's cake and three words, no link to nowhere; one line here
    let s = start();
    let b = get(&s, "/");
    assert!(b.contains("Nothing needs you.") && !b.contains("href=\"/attention"), "{b}");
    assert!(b.contains("<span class=\"day-loud\">All caught up!</span>"), "{b}");
    let a = get(&s, "/attention");
    assert!(a.contains("<h1 class=\"vh\">What needs you</h1><p>Nothing needs you.</p>"), "{a}");
}

/// Bobby, 2026-12-12, on `/?baker=empathic`, whose cake of the day opened onto bdelanghe/cake:
/// with a baker chosen it "should just show baked by empathic", and "for cake is should say baked
/// by bdelanghe". So behind a baker's door what needs him is that baker's alone, and every card of
/// what needs him names who baked it.
#[test]
fn with_a_baker_chosen_what_needs_him_is_that_bakers_alone_and_each_card_names_its_baker() {
    let s = start_with(|root| {
        // two bakers, each with one repository that has a slice on the counter: one thing each
        for (owner, name, number) in [("o", "gamma", 7), ("p", "cake", 8)] {
            let row = serde_json::json!({
                "repo": name,
                "default_branch": "main",
                "ahead_by": 2,
                "behind_by": 0,
                "status": "ahead",
                "last_commit": "2026-11-20T00:00:00Z",
                "prs_ready": 0,
                "prs_draft": 0,
                "private": false,
                "plan_slices": 3,
                "other_wips": [],
                "other_wips_more": false,
            });
            let counter = serde_json::json!([{ "repo": name, "numbers": [number], "more": false }]);
            let snapshot = serde_json::json!({ "owner": owner, "branch": "wip/x", "observed": "2026-11-22", "repos": [row], "counter": counter });
            std::fs::write(root.join(format!("shop-{owner}.json")), snapshot.to_string()).unwrap();
        }
    });
    // p's window: its cake of the day says who baked it, and leads to what needs him from p
    let window = get(&s, "/?baker=p");
    assert!(window.contains("<span class=\"day-name\">cake</span><span class=\"day-by\">baked by p</span>"), "{window}");
    assert!(window.contains("<a class=\"feature\" href=\"/attention?baker=p\" aria-describedby=\"day-more\">"), "{window}");
    // behind p's door: p's cake alone, named as p's, and no arrow on to another baker's
    let p = get(&s, "/attention?baker=p");
    assert!(p.contains("<h2 class=\"day-name\">cake</h2><p class=\"day-by\">baked by p</p>"), "{p}");
    assert!(p.contains("1 slice of p/cake is on the counter: pull request 8"), "{p}");
    assert!(!p.contains("o/gamma") && !p.contains("baked by o"), "o's cake behind p's door: {p}");
    assert!(!p.contains("class=\"arrow next\""), "{p}");
    // and the sign marks p's door, never o's
    assert!(p.contains("<a href=\"/?baker=p\" aria-current=\"true\">"), "{p}");
    assert!(!p.contains("<a href=\"/?baker=o\" aria-current"), "{p}");
    // on the awning o's panel is there too, unmarked, as the way to o
    assert!(p.contains("<a href=\"/?baker=o\"><svg class=\"baker-art\""), "{p}");
    let o = get(&s, "/attention?baker=o");
    assert!(o.contains("<h2 class=\"day-name\">gamma</h2><p class=\"day-by\">baked by o</p>"), "{o}");
    assert!(!o.contains("p/cake") && !o.contains("baked by p"), "p's cake behind o's door: {o}");
    // with no baker chosen every baker's cards meet on one screen, each still naming its baker
    let all = get(&s, "/attention");
    assert!(all.contains("baked by o</p>") && all.contains("baked by p</p>"), "{all}");
    assert_eq!(request(&s, "GET", "/attention?page=2").0, 404);
    assert_eq!(request(&s, "GET", "/attention?baker=p&page=2").0, 404);
    assert_eq!(request(&s, "GET", "/attention?baker=nobody").0, 404);
}

/// The snapshot below was read at 2026-11-22T03:10:00Z; a record at `NEW` is after it, one at `OLD`
/// before it.
const NEW: u64 = 4_000_000_000;
const OLD: u64 = 1_000_000_000;

/// A page over one snapshot row `behind_by` = `behind` (read at 2026-11-22T03:10:00Z unless
/// `observed_at` is `None`, and for the wip branch `branch`), an entry carrying `extra`, and
/// `record` written at `at` (relative to the temporary root).
fn standing_page(behind: u64, observed_at: Option<&'static str>, branch: &'static str, extra: &'static str, at: &'static str, record: Option<String>) -> Server {
    start_with(move |root| {
        let mut snapshot = serde_json::json!({ "owner": "o", "branch": branch, "repos": [{
            "repo": "r", "default_branch": "main", "ahead_by": 1, "behind_by": behind,
            "prs_ready": 0, "prs_draft": 0, "plan_slices": 2,
            "other_wips": [], "other_wips_more": false,
        }]});
        if let Some(o) = observed_at {
            snapshot["observed_at"] = serde_json::json!(o);
        }
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
        let t = root.join("targets.toml");
        let extra = extra.replace("ROOT", &root.display().to_string());
        let text = std::fs::read_to_string(&t).unwrap() + &extra;
        std::fs::write(&t, text).unwrap();
        if let Some(r) = record {
            let p = root.join(at);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, r).unwrap();
        }
    })
}

fn rec(state: &str, behind: u64, reason: &str, at: u64) -> Option<String> {
    Some(serde_json::json!({ "state": state, "behind": behind, "reason": reason, "at": at }).to_string())
}

const SNAPSHOT_ITEM: &str = "The wip of o/r is 3 commits behind main, so no slice can be served.";
/// The cake's own screen, where its fleet work is said.
const CARD: &str = "/c/o/r";
const T: Option<&str> = Some("2026-11-22T03:10:00Z");

/// A wip that stands itself (`stand = true` in its watch entry): a record of its last stand newer
/// than the snapshot decides the item. A stand that worked raises nothing; a stand that did not
/// finish is the one item, with its reason.
#[test]
fn a_wip_that_stands_itself_needs_him_only_when_its_stand_did_not_finish() {
    let at = "cake-x/stand.json";
    let on = "stand = true\n";
    // a wip that is behind is fleet work: its item is on its cake's own screen (`CARD`), and only a
    // push that waits for his signature is under what needs him
    for record in [rec("stood-and-pushed", 3, "", NEW), rec("not-behind", 0, "", NEW)] {
        let s = standing_page(3, T, "wip/x", on, at, record.clone());
        let a = get(&s, CARD);
        assert!(!a.contains("The wip of o/r"), "{record:?}: {a}");
    }
    // it could not: the item, with the reason
    let s = standing_page(3, T, "wip/x", on, at, rec("left-untouched", 3, "predicted conflict with origin/main in a.txt", NEW));
    let a = get(&s, CARD);
    assert!(
        a.contains("The wip of o/r is 3 commits behind main. cake tried to stand it and would not, so the wip is as it was: predicted conflict with origin/main in a.txt."),
        "{a}"
    );
    assert!(get(&s, "/attention").contains("<p>Nothing needs you.</p>"), "standing is fleet work, never his");
    // stood in its clone, the push waiting for his signature: that one is his hand
    let s = standing_page(3, T, "wip/x", on, at, rec("stood-push-waits-signature", 3, "o/r is an Empathic repository", NEW));
    let a = get(&s, "/attention");
    assert!(a.contains("the push waits for your signed order"), "{a}");
    // a stand that failed after it moved the wip does not say the wip is as it was
    let s = standing_page(3, T, "wip/x", on, at, rec("reice-failed", 3, "re-ice failed: x; the stand was NOT undone: y", NEW));
    let a = get(&s, CARD);
    assert!(a.contains("could not finish: re-ice failed") && !a.contains("as it was"), "{a}");
    // a stand whose fetch kept failing (skipped passes in a row, no longer transient) counts 0
    // behind: the sentence takes the snapshot's count
    let s = standing_page(3, T, "wip/x", on, at, rec("left-untouched", 0, "fetch failed; the stand was skipped 3 passes in a row", NEW));
    let a = get(&s, CARD);
    assert!(a.contains("The wip of o/r is 3 commits behind main. cake tried"), "{a}");
    // a stuck stand newer than a snapshot that says 0 behind is still the item, without a count:
    // the fetch that kept failing, and origin without the wip
    for why in ["fetch failed; the stand was skipped 3 passes in a row", "origin has no wip/x, never pushed or deleted there"] {
        let s = standing_page(0, T, "wip/x", on, at, rec("left-untouched", 0, why, NEW));
        let a = get(&s, CARD);
        assert!(a.contains("The wip of o/r is behind main. cake tried") && a.contains(why), "{why}: {a}");
    }
}

/// A stand skipped only because another run held the clone, or because the fetch failed, says
/// nothing about the wip: it raises no item of its own, and the snapshot's rule holds.
#[test]
fn a_stand_skipped_for_the_lock_or_the_fetch_leaves_the_snapshots_rule() {
    let at = "cake-x/stand.json";
    let on = "stand = true\n";
    for cause in ["lock", "fetch"] {
        let r = Some(
            serde_json::json!({ "state": "left-untouched", "behind": 0, "reason": "skipped", "at": NEW, "transient": cause })
                .to_string(),
        );
        let a = get(&standing_page(0, T, "wip/x", on, at, r.clone()), CARD);
        assert!(!a.contains("The wip of o/r"), "{cause}: {a}");
        let a = get(&standing_page(3, T, "wip/x", on, at, r), CARD);
        assert!(a.contains(SNAPSHOT_ITEM) && !a.contains("cake tried"), "{cause}: {a}");
    }
}

/// The record decides only when it is readable and newer than the snapshot; otherwise the
/// snapshot's own rule holds, so a watch that stopped (or never ran) cannot hide a behind wip, and
/// a stale stuck record does not raise an item the snapshot no longer has.
#[test]
fn a_missing_unreadable_or_stale_stand_record_falls_back_to_the_snapshot() {
    let at = "cake-x/stand.json";
    let on = "stand = true\n";
    for (why, record) in [
        ("no record", None),
        ("not JSON", Some("not json".to_string())),
        ("no time", Some(r#"{"state":"not-behind","behind":0,"reason":""}"#.to_string())),
        ("older than the snapshot", rec("not-behind", 0, "", OLD)),
    ] {
        let a = get(&standing_page(3, T, "wip/x", on, at, record), CARD);
        assert!(a.contains(SNAPSHOT_ITEM), "{why}: {a}");
    }
    // a snapshot with no time cannot be compared: its own rule
    let a = get(&standing_page(3, None, "wip/x", on, at, rec("not-behind", 0, "", NEW)), CARD);
    assert!(a.contains(SNAPSHOT_ITEM), "{a}");
    // a stale stuck record beside a snapshot that says 0 behind: nothing
    let a = get(&standing_page(0, T, "wip/x", on, at, rec("left-untouched", 3, "conflict", OLD)), CARD);
    assert!(!a.contains("The wip of o/r"), "{a}");
    // a record for another wip branch than the snapshot's is not this row's: the fresh not-behind
    // record would hide the item if it were read, so the snapshot's own item shows the filter
    let a = get(&standing_page(3, T, "wip/y", on, at, rec("not-behind", 0, "", NEW)), CARD);
    assert!(a.contains(SNAPSHOT_ITEM), "{a}");
}

/// A stand that waits for his signature keeps speaking for the row after the snapshot is read
/// again (a stand asks for a fresh one when it ends), as long as the new snapshot counts the lag
/// the stand saw. A lag that moved since is the snapshot's again.
#[test]
fn a_stuck_stand_speaks_for_a_newer_snapshot_with_the_same_lag() {
    let at = "cake-x/stand.json";
    let on = "stand = true\n";
    let a = get(&standing_page(3, T, "wip/x", on, at, rec("stood-push-waits-signature", 3, "o/r is an Empathic repository", OLD)), "/attention");
    assert!(a.contains("the push waits for your signed order") && !a.contains("is pending"), "{a}");
    // main moved on since the stand: 4 behind now, the stand saw 3; a wip behind is fleet work, on its cake's own screen
    let a = get(&standing_page(4, T, "wip/x", on, at, rec("stood-push-waits-signature", 3, "o/r is an Empathic repository", OLD)), CARD);
    assert!(a.contains("is 4 commits behind main, so no slice can be served") && !a.contains("signed order"), "{a}");
    // only a stand that did not finish: an old stood-and-pushed record at the same count hides nothing
    let a = get(&standing_page(3, T, "wip/x", on, at, rec("stood-and-pushed", 3, "", OLD)), CARD);
    assert!(a.contains(SNAPSHOT_ITEM), "{a}");
}

/// A repository that is no target of the page: a host that stands the shop's rows keeps each
/// outcome at `<shop dir>/stand/<owner>/<name>.json`, and the page reads it like a target's.
#[test]
fn a_shop_row_with_no_target_reads_its_stand_record_beside_the_snapshots() {
    let page = |behind: u64, branch: &'static str, record: Option<String>| {
        start_with(move |root| {
            let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed_at": "2026-11-22T03:10:00Z", "repos": [{
                "repo": "q", "default_branch": "main", "ahead_by": 1, "behind_by": behind,
                "prs_ready": 0, "prs_draft": 0, "plan_slices": 2,
                "other_wips": [], "other_wips_more": false,
            }]});
            std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
            if let Some(r) = record {
                let mut v: serde_json::Value = serde_json::from_str(&r).unwrap();
                v["repo"] = serde_json::json!("o/q");
                v["branch"] = serde_json::json!(branch);
                std::fs::create_dir_all(root.join("stand/o")).unwrap();
                std::fs::write(root.join("stand/o/q.json"), v.to_string()).unwrap();
            }
        })
    };
    let pending = "The wip of o/q is 3 commits behind main, so no slice can be served.";
    // a wip behind is fleet work: on its cake's own screen, not /attention
    let a = get(&page(3, "wip/x", None), "/c/o/q");
    assert!(a.contains(pending), "{a}");
    let a = get(&page(3, "wip/x", rec("stood-push-waits-signature", 3, "o/q is an Empathic repository", NEW)), "/attention");
    assert!(a.contains("The wip of o/q is 3 commits behind main. cake stood it in its clone, and the push waits for your signed order"), "{a}");
    let a = get(&page(3, "wip/x", rec("stood-and-pushed", 3, "", NEW)), "/c/o/q");
    assert!(!a.contains("o/q is 3 commits behind"), "{a}");
    // a record for another wip branch is not this row's
    let a = get(&page(3, "wip/y", rec("stood-and-pushed", 3, "", NEW)), "/c/o/q");
    assert!(a.contains(pending), "{a}");
}

/// `stand_record`: the page reads the record where the entry says, and an entry with only
/// `stand_record` (no `stand = true`) is read too.
#[test]
fn the_page_reads_the_stand_record_where_the_entry_names_it() {
    let extra = "stand_record = 'ROOT/elsewhere/r.json'\n";
    let a = get(
        &standing_page(3, T, "wip/x", extra, "elsewhere/r.json", rec("left-untouched", 3, "a conflict in a.txt", NEW)),
        CARD,
    );
    assert!(a.contains("cake tried to stand it and would not, so the wip is as it was: a conflict in a.txt."), "{a}");
    let a = get(&standing_page(3, T, "wip/x", extra, "elsewhere/r.json", rec("stood-and-pushed", 3, "", NEW)), CARD);
    assert!(!a.contains("The wip of o/r"), "{a}");
    // the record beside the plan is not read when the entry names another file
    let a = get(&standing_page(3, T, "wip/x", extra, "cake-x/stand.json", rec("stood-and-pushed", 3, "", NEW)), CARD);
    assert!(a.contains(SNAPSHOT_ITEM), "{a}");
    // the same snapshot without `stand = true`: today's item
    let s = start_with(|root| {
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "repos": [{
            "repo": "r", "default_branch": "main", "ahead_by": 1, "behind_by": 3,
            "prs_ready": 0, "prs_draft": 0, "plan_slices": 2,
            "other_wips": [], "other_wips_more": false,
        }]});
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    assert!(get(&s, CARD).contains("The wip of o/r is 3 commits behind main, so no slice can be served."));
}

/// The layout of the screen of what needs him: the shop's name never lands on its drawn heading,
/// the thing that needs him is a heading a screen reader can jump to, and the one thing takes the
/// room left so its arrow sits at the foot of the window, not floating under the words.
#[test]
fn what_needs_him_keeps_the_sign_off_its_heading_and_its_arrow_at_the_foot() {
    let s = start_full();
    let a = get(&s, "/attention");
    // where it sits says what it is, so its heading is for a screen reader; each thing that
    // needs him is a heading to jump to
    assert!(a.contains("<div class=\"shop quiet\">"), "{a}");
    assert!(a.contains("<h2 class=\"day-name\">"), "{a}");
    // the front page draws no heading, so its sign may spill down
    let home = get(&s, "/");
    assert!(home.contains("<div class=\"shop quiet\">"), "{home}");

    let css = &a[a.find("<style>").unwrap()..a.find("</style>").unwrap()];
    let rule = |sel: &str| -> &str {
        let at = css.find(&format!("{sel}{{")).unwrap_or_else(|| panic!("no rule {sel}"));
        &css[at..at + css[at..].find('}').unwrap()]
    };
    // the name is a sticker on the awning's corner: it spills onto no page, and takes no click
    let sticker = rule(".sign .name");
    assert!(sticker.contains("position:absolute") && sticker.contains("pointer-events:none"), "{sticker}");
    assert!(!css.contains(".quiet .sign .name"), "{css}");
    // the awning keeps room for the sticker, so it covers no door
    assert!(rule(".awning .doors").contains("var(--face)*3.6"), "{}", rule(".awning .doors"));
    // the burst arcs over the name: no piece is pushed lower (onto the heading) for coming later
    let burst = rule(".burst i");
    assert!(!burst.contains("var(--i)*var(--gap)"), "{burst}");
    // one thing a screen takes the room left, and its arrow sits at the foot
    assert!(css.contains("main>.day{flex:1}"), "{css}");
    // only a rotary that ends the screen: one with words after it keeps them together
    assert!(css.contains("main>.rotary:last-child{margin-top:auto}"), "{css}");
    // words on a box of their own carry no halo of the page
    assert!(css.contains("main :is(.card,pre,.doors){text-shadow:none}"), "{css}");
    // on a narrow screen the sign's doors are centred, and the heading only over a centred cake
    let narrow = &css[css.find("@media (max-width:899px)").unwrap()..];
    assert!(narrow.contains("main:has(>.day)>h1{text-align:center}"), "{narrow}");
    assert!(narrow.contains(".sign .doors{justify-content:center}"), "{narrow}");
}

#[test]
fn a_cake_screen_lists_as_many_slices_as_the_budget_leaves_each_drawn_and_a_link() {
    let s = start_full();
    // all his work, two bakers and how it works on the sign, three fixed links, two arrows: three
    // links left, and a pull request card is two links (the slice and its review), so one card a screen
    let b = get(&s, "/t/0");
    assert_eq!(b.matches("<a class=\"slice pr ").count(), 1, "{b}");
    assert!(b.contains("<a class=\"slice pr st-planned\" href=\"/t/0/s/one\"><svg class=\"sticker st-planned\""), "{b}");
    // a planned slice: its state, then what it does, as the link's name
    assert!(b.contains("<span class=\"badge state\">planned<span class=\"vh\">,</span></span><span class=\"badge\">pinned<span class=\"vh\">,</span></span></span><span class=\"slice-name\">Adds A</span>"), "{b}");
    // the whole cake is drawn scored for every slice, not only this screen's, and nothing is cut yet
    assert_eq!(b.matches("class=\"score\"").count(), 9, "{b}");
    assert!(b.contains("<span class=\"vh\">More slices of r</span>"), "{b}");
    let last = get(&s, "/t/0?page=9");
    assert_eq!(last.matches("<a class=\"slice pr ").count(), 1, "{last}");
    assert!(last.contains("href=\"/t/0/s/s9\""), "{last}");
    // a cake that is not a configured target has a screen here too, from the snapshot alone
    let c = get(&s, "/c/o/alpha");
    assert!(c.contains("<h1>The o/alpha cake</h1>"), "{c}");
    assert!(c.contains("3 slices planned in its own tree."), "{c}");
    assert!(c.contains("The wip is 2 commits ahead of main and 3 commits behind it."), "{c}");
    assert!(c.contains("1 open pull request ready for review, 0 still in draft."), "{c}");
    assert!(
        c.contains("<a href=\"https://changeling.example/gh/o/alpha/compare/main...wip/x\"><span class=\"vh\">o/alpha wip/x </span>diff in Changeling</a>"),
        "{c}"
    );
    assert!(get(&s, "/c/o/gamma").contains("Other wip branches: wip/old."));
}

#[test]
fn a_cake_whose_plan_is_not_there_yet_still_has_its_screen() {
    let s = start();
    std::fs::remove_file(s.dir.join("plan.toml")).unwrap();
    let b = get(&s, "/");
    assert!(b.contains("<a class=\"cake\" href=\"/t/0\">") && b.contains("Its plan cannot be read right now."), "{b}");
    let b = get(&s, "/t/0");
    assert!(b.contains("<h1>The o/r cake</h1>") && b.contains("The plan cannot be shown right now"), "{b}");
    assert_eq!(rules("/t/0", &b), Vec::<String>::new());
    assert_eq!(dead(&crawl(&s)), Vec::<String>::new());
}

#[test]
fn the_shop_page_lists_each_configured_cake_with_no_snapshot() {
    let s = start();
    let b = get(&s, "/");
    assert!(b.contains("<title>cake shop: cakes by o</title>"));
    assert!(b.contains("<h1 class=\"vh\">Cakes by o</h1>"));
    // no GitHub shop snapshot for owner "o": the configured target still shows, in words
    assert!(b.contains("<a class=\"cake\" href=\"/t/0\">") && b.contains("<span class=\"cake-name\">r</span>"), "{b}");
    assert!(b.contains("2 slices planned, none served yet."), "{b}");
    assert!(b.contains("No reading of o from GitHub yet"), "{b}");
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
fn how_cake_works_has_its_own_screen_and_no_page_has_commerce_words() {
    let s = start();
    let b = get(&s, "/how");
    assert!(b.contains("<h1>How cake works</h1>"));
    // the real flow, from how.toml, three steps a screen, each acted out by a drawn cake maker;
    // the handoff to Changeling after the last step, then who the cake makers are
    for step in ["batter", "bake", "ice"] {
        assert!(b.contains(&format!("</span> {step}</h2>")), "how-it-works step {step:?} missing: {b}");
    }
    assert_eq!(b.matches("<figure class=\"cake-maker\"").count(), 3, "{b}");
    assert!(b.contains("<a class=\"arrow next\" href=\"/how?page=2\"><span class=\"vh\">More of how cake works</span>"), "{b}");
    let two = get(&s, "/how?page=2");
    assert!(two.contains("<title>cake shop: how cake works, screen 2</title>"), "{two}");
    assert!(two.contains("<h1>How cake works, screen 2</h1>"), "{two}");
    for step in ["cut", "plate", "serve"] {
        assert!(two.contains(&format!("</span> {step}</h2>")), "how-it-works step {step:?} missing: {two}");
    }
    assert!(two.contains("Then review and land: follow a served slice into <a href=\"https://changeling.example\">Changeling</a>."), "{two}");
    assert!(get(&s, "/how?page=3").contains("<ul class=\"credits\">"));
    assert!(
        b.contains("<a class=\"how\" href=\"/how\" aria-current=\"page\"><span aria-hidden=\"true\">?</span><span class=\"vh\">How it works</span></a>"),
        "{b}"
    );
    // a shop window, never a storefront
    for p in ["/", "/how", "/attention"] {
        let lower = get(&s, p).to_ascii_lowercase();
        for word in ["buy", "price", "cart", "checkout", "sale"] {
            assert!(!lower.contains(word), "commerce word {word:?} on {p}");
        }
    }
}

/// A cake is a wip: slices stacked on main, drawn as a tower of tiers. No page calls it a monolith,
/// which says one solid block (Bobby, 2026-12-10: "because its a wip it should be a tower not a
/// monolits"). The made-up nicknames that had the word are gone (#206); this keeps it from coming back.
#[test]
fn a_wip_is_never_called_a_monolith() {
    // the full shop: a cake of the day that needs him, a shelf of two screens, his one thing on
    // /attention and the fleet work on each cake's screen
    let s = start_full();
    let how: Vec<String> = (1..=6).map(|n| format!("/how?page={n}")).collect();
    let window = ["/", "/?baker=o&page=2", "/attention", "/c/o/alpha", "/c/o/beta", "/c/o/gamma", "/c/o/delta"];
    for p in window.iter().copied().chain(how.iter().map(String::as_str)) {
        let lower = get(&s, p).to_ascii_lowercase();
        assert!(!lower.contains("monolith"), "{p} calls a wip a monolith");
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
            "behind_by": 0,
            "status": "ahead",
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
    assert!(b.contains("<a class=\"cake\" href=\"/c/o/other\">"), "{b}");
    // a snapshot an older cake shop wrote records no plan: the page does not guess one
    assert!(b.contains("No cake plan is set up here yet."), "other has no target configured: {b}");
    assert!(!b.contains("No reading of o"), "a present snapshot is not a missing one: {b}");
    assert!(
        b.contains("<a class=\"cake\" href=\"/t/0\">"),
        "the configured target o/r is not in the snapshot and still gets its cake: {b}"
    );
    assert!(b.contains("<time datetime=\"2026-11-22\">22 November</time>"), "the snapshot's day is shown: {b}");
    let c = get(&s, "/c/o/other");
    assert!(c.contains("another repo of o"), "{c}");
    assert!(c.contains("The wip is 2 commits ahead of main."), "{c}");
    assert!(c.contains("1 open pull request ready for review, 2 still in draft."), "{c}");
    // each wip links to its diff in Changeling, in Changeling's own address shape
    // (empathic/changeling docs/remote-relay.md: `<host>/gh/o/r/compare/base...head`, slashes kept)
    assert!(
        c.contains("<a href=\"https://changeling.example/gh/o/other/compare/main...wip/x\"><span class=\"vh\">o/other wip/x </span>diff in Changeling</a>"),
        "a snapshot repo's wip against its default branch: {c}"
    );
}

#[test]
fn a_shop_told_where_no_changeling_is_draws_no_link_to_one() {
    let s = start_with(|root| {
        let t = root.join("targets.toml");
        let text = std::fs::read_to_string(&t).unwrap();
        let (_, rest) = text.split_once('\n').unwrap();
        std::fs::write(&t, rest).unwrap();
        let repos = serde_json::json!([{ "repo": "other", "default_branch": "main", "ahead_by": 2, "behind_by": 0,
            "status": "ahead", "last_commit": "2026-11-20T00:00:00Z", "prs_ready": 0, "prs_draft": 0, "private": false }]);
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed": "2026-11-22", "repos": repos });
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    for p in ["/t/0", "/c/o/other"] {
        assert!(!get(&s, p).contains("diff in Changeling"), "{p}");
    }
    // the handoff comes after the last step, on the second screen of how cake works
    let how = get(&s, "/how?page=2");
    assert!(how.contains("a served slice into Changeling."), "{how}");
    let told = get(&start(), "/how?page=2");
    assert!(told.contains("<a href=\"https://changeling.example\">Changeling</a>"), "{told}");
}

#[test]
fn every_page_follows_the_clax_page_contract() {
    let s = start();
    for p in ["/", "/how", "/attention", "/bakers", "/t/0", "/t/0/s/one", "/t/0/fridge", "/t/0/pins"] {
        let b = get(&s, p);
        assert!(b.contains("<title>") && b.contains("</title>"), "{p}: title");
        assert!(b.contains(":root{--ink:"), "{p}: tokens on :root");
        assert!(b.contains("prefers-color-scheme:dark"), "{p}: dark mode");
        assert!(b.contains("body{background:var(--page)"), "{p}: explicit body background");
        assert!(b.contains("width=device-width"), "{p}: phone width");
    }
}

#[test]
fn the_cake_screen_has_its_parts_and_no_raw_dump() {
    let s = start();
    let b = get(&s, "/t/0");
    assert!(b.contains("<title>cake shop: o/r wip/x</title>"), "the tab names the shop, and the branch too: {b}");
    // a cake's other screens start with the shop's name too, like every other page
    assert!(get(&s, "/t/0/fridge").contains("<title>cake shop: the o/r fridge</title>"));
    assert!(get(&s, "/t/0/pins").contains("<title>cake shop: pinned on o/r</title>"));
    assert!(get(&s, "/t/0/s/one").contains("<title>cake shop: one: feat: one</title>"));
    assert!(b.contains("<h1>The o/r cake</h1>"), "{b}");
    assert!(!b.contains("<pre"), "no raw dump on the cake screen: {b}");
    assert!(b.contains("<a href=\"/t/0/fridge\">Held back (fridge)<span class=\"vh\"> on r</span>: hunks in no PR</a>"), "{b}");
    assert!(b.contains("<a href=\"/t/0/pins\">Pinned PR bodies<span class=\"vh\"> on r</span></a>"), "{b}");
    // the wip's diff against the plan's trunk, in Changeling
    assert!(
        b.contains("<a href=\"https://changeling.example/gh/o/r/compare/main...wip/x\"><span class=\"vh\">o/r wip/x </span>diff in Changeling</a>"),
        "{b}"
    );
}

#[test]
fn the_cake_screen_shows_the_slices_in_order_and_whether_it_is_iced() {
    let s = start();
    let b = get(&s, "/t/0");
    assert!(b.contains("Iced<span class=\"vh\">: every hunk has a home.</span>"), "{b}");
    let one = b.find("<span class=\"slice-name\">Adds A</span>").expect("slice one");
    let two = b.find("<span class=\"slice-name\">feat: two</span>").expect("slice two");
    assert!(one < two);
    assert!(b.contains("href=\"/t/0/s/one\""));
    assert!(b.contains("No GitHub snapshot, so drift is unknown."), "{b}");
}

#[test]
fn a_slice_page_is_a_chain_of_qualifier_selector_and_diff_and_never_hunk_ids() {
    let s = start();
    let b = get(&s, "/t/0/s/one");
    // the heading is the title as the pull request has it; a planned slice has no number yet
    assert!(b.contains("<h1>Adds A</h1>"), "{b}");
    assert!(b.contains("Stack 1/2") && b.contains("Planned, not yet a pull request") && b.contains("Pinned"), "{b}");
    assert!(b.contains("Commit subject: feat: one"), "the commit subject stays, smaller: {b}");
    // in order: qualifier, selector, diff
    let q = b.find("<h2>Qualifier</h2>").expect("qualifier");
    let sel = b.find("<h2>Selector</h2>").expect("selector");
    let d = b.find("<h2>Diff</h2>").expect("diff");
    assert!(q < sel && sel < d, "{b}");
    // no intent record in the fixture: the qualifier says so, and nothing is rendered or sent
    assert!(b.contains("No claim yet: no intent record"), "{b}");
    // the selector is a rule in words
    assert!(b.contains("Takes <code>a.txt</code>."), "{b}");
    // the diff is files with + and the real minus sign, never file#hash
    assert!(b.contains("<li><code>a.txt</code><span><span class=\"plus\">+1</span> <span class=\"minus\">\u{2212}0</span></span></li>"), "{b}");
    assert!(!b.contains("a.txt#") && !b.contains("b.txt"), "only its own files, no hunk ids: {b}");
    assert!(b.contains("1 file, <span class=\"plus\">+1</span>"), "{b}");
    assert!(b.contains("<a href=\"/t/0\">Back to the r cake</a>"), "{b}");
    // the page follows a changed plan
    assert!(!b.contains("<h2>Pull request text</h2>"));
}

/// A wip whose `.qual` holds an intent for a.txt, and a plan that keeps `.qual` in the fridge's `never`.
fn start_with_intent() -> Server {
    let s = start_with(|root| {
        let w = root.join("work");
        std::fs::write(
            w.join(".qual"),
            "{\"metabox\":\"1\",\"type\":\"annotation\",\"subject\":\"a.txt\",\"issuer\":\"seat:t\",\"created_at\":\"2026-12-02T00:00:00Z\",\"id\":\"int1\",\"body\":{\"kind\":\"intent\",\"summary\":\"Adds the A line\",\"detail\":\"Because A was missing.\"}}\n",
        )
        .unwrap();
        git(&w, &["add", "-A"]);
        git(&w, &["commit", "-qm", "intent"]);
    });
    std::fs::write(s.dir.join("plan.toml"), PLAN.replace("take=['c.txt']", "take=['c.txt']\nnever=['.qual']")).unwrap();
    s
}

#[test]
fn the_qualifier_is_the_claim_the_title_and_body_are_rendered_from() {
    let s = start_with_intent();
    let b = get(&s, "/t/0/s/one");
    assert!(b.contains("<div class=\"card qualifier\"><p><b>Adds the A line</b></p><pre>"), "{b}");
    assert!(b.contains("Because A was missing."), "{b}");
    assert!(b.contains("rendered from this claim and the selector below"), "{b}");
    assert!(!b.contains("No claim yet"), "{b}");
    // the slice with no intent record is the one that is held
    assert!(get(&s, "/t/0/s/two").contains("No claim yet"));
}

#[test]
fn a_slice_page_flags_each_kind_of_open_claim_as_its_pull_requests_tag_and_never_an_absent_one() {
    let s = start_with_intent();
    let line = |id: &str, kind: &str, extra: &str| {
        format!(
            "{{\"metabox\":\"1\",\"type\":\"annotation\",\"subject\":\"a.txt\",\"issuer\":\"seat:t\",\"created_at\":\"2026-12-02T00:00:01Z\",\"id\":\"{id}\",\"body\":{{\"kind\":\"{kind}\",\"summary\":\"{kind} {id}\",\"tags\":[\"slice:one\"]{extra}}}}}\n"
        )
    };
    let w = s.dir.parent().unwrap().join("work");
    let mut q = std::fs::read_to_string(w.join(".qual")).unwrap();
    q += &line("pass1", "pass", "");
    q += &line("con1", "concern", "");
    // a blocker superseded by a pass is gone, and so is its tag
    q += &line("blk1", "blocker", "");
    q += &line("pass2", "pass", ",\"supersedes\":\"blk1\"");
    std::fs::write(w.join(".qual"), q).unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-qm", "claims"]);
    let b = get(&s, "/t/0/s/one");
    let tag = |t: &str| format!("<span class=\"badge\">{t}<span class=\"vh\">,</span></span>");
    let tags = format!("<p class=\"small\">Tags: {} {}</p>", tag("qual:concern"), tag("qual:pass"));
    assert!(b.contains(&tags), "{b}");
    assert!(!b.contains("qual:blocker"), "a superseded claim's tag stays: {b}");
    // a slice with no claim has no tags line at all: nothing marks what is missing
    assert!(!get(&s, "/t/0/s/two").contains("Tags:"));
}

#[test]
fn a_slice_page_names_the_kinds_of_selector_it_is_cut_by_and_flags_only_a_semantic_one() {
    let s = start();
    let b = get(&s, "/t/0/s/one");
    assert!(b.contains("<p class=\"small\">Selector kind: path.</p>"), "{b}");
    assert!(!b.contains("sel:semantic"), "a path is named, never flagged: {b}");
    std::fs::write(s.dir.join("plan.toml"), PLAN.replace("take=['a.txt']", "take=['a.txt:+2', 'a*']")).unwrap();
    let b = get(&s, "/t/0/s/one");
    assert!(b.contains("<p class=\"small\">Selector kind: lines, glob.</p>"), "{b}");
    assert!(!b.contains("sel:semantic"), "{b}");
}

/// A served PR for slice `one`, as the snapshot's list holds it.
fn serve_one(s: &Server, extra: serde_json::Value) {
    let golden = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../cake-gh/tests/golden/github/cake/pulls-create-2.json"),
    )
    .unwrap();
    let mut pr: serde_json::Value = serde_json::from_str(&golden).unwrap();
    pr["head"]["ref"] = "stack/1-one".into();
    pr["base"]["ref"] = "main".into();
    pr["number"] = 151.into();
    pr["title"] = "1/2 Browser agents read threads as tools".into();
    pr["draft"] = false.into();
    pr["requested_reviewers"] = serde_json::json!([{ "login": "reviewer" }]);
    for (k, v) in extra.as_object().unwrap() {
        pr[k] = v.clone();
    }
    std::fs::write(s.dir.join("github.pulls.json"), serde_json::json!([pr]).to_string()).unwrap();
}

#[test]
fn a_served_slice_reads_as_a_pull_request_card_and_its_page_leads_with_the_pr() {
    let s = start();
    serve_one(&s, serde_json::json!({}));
    let t = get(&s, "/t/0");
    // a screen reader's name for the card, in order: number, state, checks, title
    assert!(
        t.contains("<span class=\"pr-num\"><span aria-hidden=\"true\">#</span><span class=\"vh\">PR </span>151<span class=\"vh\">,</span></span><span class=\"badges\"><span class=\"badge state\">open<span class=\"vh\">,</span></span><span class=\"badge\">checks not fetched<span class=\"vh\">,</span></span><span class=\"badge\">pinned<span class=\"vh\">,</span></span></span><span class=\"slice-name\">Browser agents read threads as tools</span>"),
        "{t}"
    );
    assert!(t.contains("<svg class=\"sticker st-open\""), "{t}");
    assert!(!t.contains("1/2 Browser"), "the stack counter is not part of the title: {t}");
    // review in Changeling, from the targets file's address
    assert!(t.contains("<a class=\"review\" href=\"https://changeling.example/gh/o/r/pull/151\">Review in Changeling<span class=\"vh\"> PR 151</span></a>"), "{t}");
    // the plan's order, bottom of the stack first
    assert!(t.find("151").unwrap() < t.find("feat: two").unwrap());
    // the slice's own page: title and number lead, then the stack, state, checks, who it waits on
    let b = get(&s, "/t/0/s/one");
    assert!(b.contains("<h1>Browser agents read threads as tools #151</h1>"), "{b}");
    assert!(b.contains("Stack 1/2") && b.contains("Open") && b.contains("Checks not fetched") && b.contains("waiting on reviewer"), "{b}");
    let (stack, open, checks, waits) = (b.find("Stack 1/2"), b.find("Open"), b.find("Checks not fetched"), b.find("waiting on reviewer"));
    assert!(stack < open && open < checks && checks < waits, "{b}");
    assert!(b.contains("<a class=\"review\" href=\"https://changeling.example/gh/o/r/pull/151\">"), "{b}");
    assert!(b.contains("Commit subject: Adds A") || b.contains("Commit subject: feat: one"), "{b}");
    // what the snapshot holds when it carries a checks verdict and mergeability
    serve_one(&s, serde_json::json!({ "mergeable_state": "dirty", "draft": true }));
    let t = get(&s, "/t/0");
    assert!(t.contains("<span class=\"badge state\">draft<"), "{t}");
    serve_one(&s, serde_json::json!({ "mergeable_state": "unstable" }));
    assert!(get(&s, "/t/0").contains("<svg class=\"sticker st-failing\"") && get(&s, "/t/0").contains("checks failing"));
    serve_one(&s, serde_json::json!({ "mergeable_state": "clean" }));
    assert!(get(&s, "/t/0").contains("checks passing"));
    serve_one(&s, serde_json::json!({ "mergeable_state": "dirty" }));
    assert!(get(&s, "/t/0/s/one").contains("Merge conflicts"));
}

#[test]
fn a_shop_told_where_no_changeling_is_has_cards_with_no_review_link() {
    let s = start();
    serve_one(&s, serde_json::json!({}));
    let targets = s.dir.parent().unwrap().join("targets.toml");
    let text = std::fs::read_to_string(&targets).unwrap().replace("changeling = 'https://changeling.example/'\n", "");
    std::fs::write(&targets, text).unwrap();
    // the server read its targets at start: a new one is the proof the link is the config's
    let s2 = {
        let mut child = Command::new(env!("CARGO_BIN_EXE_cake"))
            .args(["serve", "ui", "--targets"])
            .arg(&targets)
            .args(["--listen", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let addr = line.trim().strip_prefix("listening on http://").unwrap().to_string();
        Server { child, addr, _d: tempfile::tempdir().unwrap(), dir: s.dir.clone() }
    };
    let t = get(&s2, "/t/0");
    assert!(t.contains("PR </span>151") && !t.contains("class=\"review\""), "{t}");
}

#[test]
fn a_page_says_what_the_wip_holds_that_the_served_pr_does_not() {
    let s = start();
    // iced: the lock the verbs read, then the PR at the base commit, which holds none of slice one
    let w = s.dir.parent().unwrap().join("work");
    let rev = |r: &str| {
        let o = Command::new("git").arg("-C").arg(&w).args(["rev-parse", r]).output().unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .args(["ice", "--repo"])
        .arg(&w)
        .args(["--wip", &rev("wip/x"), "--plan"])
        .arg(s.dir.join("plan.toml"))
        .arg("--lock")
        .arg(s.dir.join("cake.lock"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serve_one(&s, serde_json::json!({ "head": { "ref": "stack/1-one", "sha": rev("main") } }));
    let b = get(&s, "/t/0/s/one");
    assert!(b.contains("The wip has 1 hunk not yet in PR #151 (1 file). Re-serve to update it."), "{b}");
    // the PR at the slice's own commit holds exactly the diff
    let step = std::fs::read_to_string(s.dir.join("cake.lock")).unwrap();
    assert!(step.contains("owner = \"one\""), "{step}");
    serve_one(&s, serde_json::json!({ "head": { "ref": "stack/1-one", "sha": "0000000000000000000000000000000000000000" } }));
    assert!(get(&s, "/t/0/s/one").contains("Not compared with PR #151"));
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
    assert!(b.contains("<h2>Differences from GitHub</h2>"));
    assert!(b.contains("a stale title"), "the difference names GitHub's title: {b}");
    assert!(b.contains("pull request 7 on GitHub</a>"), "{b}");
    let t = get(&s, "/t/0");
    assert!(t.contains("GitHub differs from cake on ") && t.contains("own screen says what"), "{t}");
    assert!(t.contains("GitHub last read "), "the snapshot's age is said: {t}");
    assert!(t.contains("<span class=\"vh\">PR </span>7<span class=\"vh\">,</span></span><span class=\"badges\"><span class=\"badge state\">open"), "{t}");
    assert!(t.contains("a stale title</span>"), "the card carries the title GitHub holds: {t}");
    // the served slice shows on the first screen too
    assert!(get(&s, "/").contains("1 of 2 slices served."));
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
fn the_fridge_page_says_why_each_entry_is_held_and_how_long_oldest_first() {
    let s = start_with(|root| {
        let work = root.join("work");
        let record = |id: &str, take: &str, at: &str, why: &str| {
            serde_json::json!({"type": "annotation", "subject": "c.txt", "id": id, "created_at": at,
                "body": {"kind": "fridge", "summary": why, "tags": [format!("take:{take}"), "state:keep"]}})
            .to_string()
        };
        let text = [
            record("f1", "c.txt", "2026-11-02T00:00:00Z", "The newer one"),
            record("f2", "d.txt", "2026-11-01T00:00:00Z", "The older <one>"),
        ]
        .join("\n");
        std::fs::write(work.join(".qual"), text).unwrap();
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-qm", "wip: records"]);
        let plan = PLAN.replace("take=['c.txt']\n", "take=['c.txt','d.txt','e.txt','.qual']\n");
        assert_ne!(plan, PLAN);
        std::fs::write(root.join("cake-x").join("plan.toml"), plan).unwrap();
    });
    let f = get(&s, "/t/0/fridge");
    let at = |what: &str| f.find(what).unwrap_or_else(|| panic!("{what}: {f}"));
    let older = at("The older &lt;one&gt;");
    let newer = at("The newer one");
    let unknown = at("<code>e.txt</code>: no record says why it is held");
    assert!(older < newer && newer < unknown, "{f}");
    assert!(f.contains("<code>d.txt</code>: keep, held "), "{f}");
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

/// The screen for what is not there gives the way back as a link in the page itself, named for
/// where it leads: not a pointer to something seen ("the doors on the sign") that a screen reader
/// cannot find by that name.
#[test]
fn the_screen_for_what_is_not_there_links_back_to_the_cakes() {
    let s = start();
    let (st, b) = request(&s, "GET", "/nope");
    assert_eq!(st, 404);
    assert!(b.contains("<p>There is no such screen in the cake shop. <a href=\"/\">Back to the cakes</a></p>"), "{b}");
    assert!(!b.contains("doors on the sign"), "{b}");
}

#[test]
fn page_text_is_escaped() {
    let s = start();
    let (st, b) = request(&s, "GET", "/t/0/s/%3Cscript%3E");
    assert_eq!(st, 404);
    assert!(!b.contains("<script>"));
    // an error page says what cannot be shown in a sentence, never the request's own text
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
fn demo_mode_has_no_link_to_a_tailnet_address_and_no_dead_link() {
    let s = start_with_args(|_| {}, &["--demo"]);
    let seen = crawl(&s);
    assert_eq!(dead(&seen), Vec::<String>::new());
    // every page of the crawl, not only the ones a test names
    for (path, _, _) in &seen {
        if path.starts_with("/assets/") || path == "/favicon.ico" {
            continue;
        }
        let page = get(&s, path);
        assert!(!page.contains("ts.net"), "{path}: a tailnet address");
        assert!(!page.contains("Changeling"), "{path}: a link to Changeling");
    }
    // and the handoff still says where review happens
    let how = get(&s, "/how?page=2");
    assert!(
        how.contains("Then review and land: follow a served slice to its pull request on GitHub."),
        "{how}"
    );
}

#[test]
fn public_mode_links_the_diff_to_github_and_names_no_tailnet_address() {
    let s = start_with_args(|_| {}, &["--public"]);
    let seen = crawl(&s);
    assert_eq!(dead(&seen), Vec::<String>::new());
    for (path, _, _) in &seen {
        if path.starts_with("/assets/") || path == "/favicon.ico" {
            continue;
        }
        let page = get(&s, path);
        assert!(!page.contains("ts.net"), "{path}: a tailnet address");
        assert!(!page.contains("Changeling"), "{path}: a link to Changeling");
    }
    let t = get(&s, "/t/0");
    assert!(
        t.contains("<a href=\"https://github.com/o/r/compare/main...wip/x\"><span class=\"vh\">o/r wip/x </span>diff on GitHub</a>"),
        "{t}"
    );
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
    assert!(get(&s, "/t/0/s/one").contains("<h1>Adds Alpha</h1>"));
}

#[test]
fn the_pages_say_which_wip_commit_and_how_old_the_snapshot_is() {
    let s = start();
    let b = get(&s, "/t/0");
    assert!(b.contains("no GitHub snapshot (cake fetch writes it)"), "{b}");
    assert!(b.contains("wip commit <code>"), "{b}");
    // the dot between the facts is for the eye; a screen reader hears a full stop
    assert!(b.contains("</code><span class=\"vh\">.</span> <span aria-hidden=\"true\">·</span> no GitHub snapshot"), "{b}");
    std::fs::write(s.dir.join("github.pulls.json"), "[]").unwrap();
    let b = get(&s, "/t/0/s/one");
    // fresh: seconds old, in whole words (never a fixed number; a loaded machine takes its time)
    let at = b.find("GitHub snapshot ").unwrap_or_else(|| panic!("{b}")) + "GitHub snapshot ".len();
    let age = b[at..].split(" old").next().unwrap();
    let n = age.strip_suffix(" seconds").or_else(|| age.strip_suffix(" second"));
    assert!(n.is_some_and(|n| n.parse::<u32>().is_ok()), "{age:?}");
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
    // every page links the favicon, and every <img> on every page but the sign's mark (decoration
    // beside the shop's name) has non-empty alt text
    for p in ["/", "/how", "/t/0", "/t/0/s/one", "/t/0/fridge", "/t/0/pins"] {
        let b = get(&s, p);
        assert!(b.contains("rel=\"icon\"") && b.contains("/assets/favicon-32.png"), "{p}");
        assert!(
            b.contains("<link rel=\"icon\" type=\"image/svg+xml\" href=\"/assets/mark.svg\">"),
            "{p}: svg favicon"
        );
        for img in b.split("<img ").skip(1) {
            let tag = img.split('>').next().unwrap();
            let alt = tag.split("alt=\"").nth(1).and_then(|a| a.split('"').next());
            if tag.contains("src=\"/assets/mark.svg\"") {
                assert_eq!(alt, Some(""), "{p}: the sign's mark is decoration");
            } else {
                assert!(alt.is_some_and(|a| !a.trim().is_empty()), "{p}: <img {tag}> has no alt text");
            }
        }
    }
    // the three marks: iced (check) on the cake screen, the snowflake on its fridge, the lock on its pins
    let t = get(&s, "/t/0");
    assert!(t.contains("mark-iced.png") && t.contains("check mark icon"), "{t}");
    let t = get(&s, "/t/0/fridge");
    assert!(t.contains("mark-fridge.png") && t.contains("snowflake icon"), "{t}");
    let t = get(&s, "/t/0/pins");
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
    for path in ["/assets/mark.svg", "/assets/wordmark-shop.svg", "/assets/wordmark-shop-dark.svg"] {
        let r = bytes(&s, "GET", path);
        let at = r.windows(4).position(|w| w == b"\r\n\r\n").expect("a header") + 4;
        let head = String::from_utf8_lossy(&r[..at]).to_ascii_lowercase();
        assert!(head.starts_with("http/1.1 200"), "{path}: {head}");
        assert!(head.contains("content-type: image/svg+xml"), "{path}: {head}");
        assert!(String::from_utf8_lossy(&r[at..]).trim_start().starts_with("<svg"), "{path}: not an svg body");
    }
}

/// The --round face is Nunito, served by the shop itself (no font CDN), so every browser draws the
/// headings, chips and doors in the same rounded letters at real weights: the stylesheet's
/// @font-face names a file the shop serves as woff2, and the token puts Nunito first.
#[test]
fn the_round_face_is_nunito_served_by_the_shop() {
    let s = start();
    let page = get(&s, "/");
    let src = "url(/assets/fonts/nunito-latin-wght.woff2)";
    assert!(page.contains("@font-face{font-family:\"Nunito\"") && page.contains(src), "no Nunito @font-face");
    assert!(page.contains("--round:\"Nunito\","), "the --round token does not start with Nunito");
    let path = "/assets/fonts/nunito-latin-wght.woff2";
    let r = bytes(&s, "GET", path);
    let at = r.windows(4).position(|w| w == b"\r\n\r\n").expect("a header") + 4;
    let head = String::from_utf8_lossy(&r[..at]).to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 200") && head.contains("content-type: font/woff2"), "{path}: {head}");
    assert_eq!(&r[at..at + 4], b"wOF2", "{path}: not a woff2 font");
    assert!(head.contains(&format!("content-length: {}", r.len() - at)), "{path}: {head}");
    // its licence travels with it
    assert!(include_str!("../../../assets/fonts/OFL.txt").contains("SIL Open Font License, Version 1.1"));
}

/// The sign's wordmark is the README's, not a redrawing: every element of assets/wordmark.svg
/// (its slice, rays, "cake" and underline) is in assets/wordmark-shop.svg as it is, and the same
/// for the dark ink (assets/make-wordmark-shop.ts makes them).
#[test]
fn the_sign_wordmark_is_the_readme_wordmark_with_shop_added() {
    for (readme, shop) in [
        (include_str!("../../../assets/wordmark.svg"), include_str!("../../../assets/wordmark-shop.svg")),
        (include_str!("../../../assets/wordmark-dark.svg"), include_str!("../../../assets/wordmark-shop-dark.svg")),
    ] {
        let body = |s: &str| {
            s.lines()
                .filter(|l| !l.contains("viewBox") && !l.contains("<title"))
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let shop_lines = body(shop);
        for line in body(readme).iter().filter(|l| l.trim() != "</svg>") {
            assert!(shop_lines.contains(line), "the README wordmark's line is not in the shop's: {line}");
        }
        assert!(shop.contains("<title id=\"t\">cake shop</title>"));
        assert!(shop.contains("the word \"shop\": made by make-wordmark-shop.ts"));
    }
}

/// A page opened on a shop snapshot older than five minutes asks for a fresh one: it leaves
/// `shop-<owner>.json.want` beside the snapshot for the host loop, and says in words that what it
/// shows may be behind. It reads nothing from GitHub, and a fresh snapshot asks for nothing.
#[test]
fn a_page_on_an_old_snapshot_asks_for_a_fresh_one_and_says_so() {
    let s = start_with(|root| {
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "repos": [{
            "repo": "r", "default_branch": "main", "ahead_by": 1, "behind_by": 3,
            "prs_ready": 0, "prs_draft": 0, "plan_slices": 2,
            "other_wips": [], "other_wips_more": false,
        }]});
        let f = root.join("shop-o.json");
        std::fs::write(&f, snapshot.to_string()).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 3600);
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(old).unwrap();
    });
    let root = s.dir.parent().unwrap().to_path_buf();
    let want = root.join("shop-o.json.want");
    assert!(!want.exists());
    assert!(get(&s, "/c/o/r").contains("The wip of o/r is 3 commits behind main"));
    let a = get(&s, "/attention");
    // only what is true: how old the reading is and that an ask was made, never a promise of when
    // a fresh one comes (only the host loop reads GitHub, and it may not be running). It is the
    // page's own foot, small, after everything, a polite live region (Bobby 2026-12-12: "move it
    // to the footer"), never drawn over the cake
    assert!(
        a.contains("<footer class=\"read-note\"><p class=\"muted small\" role=\"status\">What GitHub showed here was read 2 hours ago, so it may be behind. A fresh reading has been asked for.</p></footer>"),
        "{a}"
    );
    let note = a.find("<footer class=\"read-note\">").unwrap();
    assert!(a[..note].contains("<p>Nothing needs you.</p>"), "the note comes after what the page says: {a}");
    // the same foot on his own page
    assert!(get(&s, "/mine").contains("<footer class=\"read-note\">"));
    assert!(!a.contains("open this page again"), "{a}");
    // never a reload
    assert!(!a.contains("http-equiv=\"refresh\"") && !a.contains("location.reload"), "{a}");
    assert!(want.exists(), "the page left no marker");
    // the shop window asks too
    std::fs::remove_file(&want).unwrap();
    get(&s, "/");
    assert!(want.exists(), "the window left no marker");

    // a snapshot written just now asks for nothing, and the page says nothing about it
    let s = start_full();
    let root = s.dir.parent().unwrap().to_path_buf();
    let a = get(&s, "/attention");
    assert!(!a.contains("A fresh reading has been asked for"), "{a}");
    assert!(!a.contains("What GitHub showed here was read"), "{a}");
    get(&s, "/");
    assert!(!root.join("shop-o.json.want").exists());

    // two minutes old is not old enough: a page fetched every minute must not keep every owner
    // on a one-minute GitHub read
    let f = root.join("shop-o.json");
    let recent = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
    std::fs::File::options().write(true).open(&f).unwrap().set_modified(recent).unwrap();
    for p in ["/", "/attention", "/mine"] {
        get(&s, p);
    }
    assert!(!root.join("shop-o.json.want").exists(), "a two-minute-old snapshot asked for a fresh one");
}

/// A baker is any owner whose work the shop can read: the owner of a target, and an owner with
/// only a snapshot (`cake shop --owner p --out shop-p.json`, a bakehouse with no target). The
/// owners of targets keep their place, so the window opens on the same baker as before.
#[test]
fn an_owner_with_only_a_snapshot_is_a_baker_after_the_owners_of_targets() {
    let s = start_with(|root| {
        let repos = serde_json::json!([{ "repo": "pie", "default_branch": "main", "ahead_by": 1, "behind_by": 0,
            "status": "ahead", "last_commit": "2026-11-20T00:00:00Z", "prs_ready": 0, "prs_draft": 0, "private": false }]);
        let snapshot = serde_json::json!({ "owner": "p", "branch": "wip/x", "observed": "2026-11-22", "repos": repos });
        std::fs::write(root.join("shop-p.json"), snapshot.to_string()).unwrap();
        // not snapshots: a half-written file, and a name that is no GitHub login
        std::fs::write(root.join("shop-q.json.tmp7"), "{}").unwrap();
        std::fs::write(root.join("shop-a b.json"), "{}").unwrap();
    });
    let home = get(&s, "/");
    assert!(home.contains("<a href=\"/?baker=o\" aria-current=\"page\">"), "the window still opens on o: {home}");
    assert!(get(&s, "/bakers").contains("<a href=\"/?baker=p\">"), "p is not a baker: {home}");
    // p's panel is on the awning, unmarked; p's cakes are not on o's shelf
    assert!(home.contains("<a href=\"/?baker=p\">"), "p is not on the awning: {home}");
    assert!(!home.contains("href=\"/c/p/pie\""), "p's cake is beside o's cakes: {home}");
    assert!(!home.contains("baker=q") && !home.contains("baker=a"), "{home}");
    let p = get(&s, "/?baker=p");
    assert!(p.contains("<a href=\"/?baker=p\" aria-current=\"page\">"), "{p}");
    assert!(p.contains("href=\"/c/p/pie\""), "p's cake is not on its shelf: {p}");
    assert!(get(&s, "/c/p/pie").contains("<h1>The p/pie cake</h1>"));
}

/// A repository with no wip where his pull requests are open is a cake too (the snapshot's
/// `no_wip`): it stands on the baker's shelf, and its own screen lists those pull requests in
/// words, a few of them and then "And more."
#[test]
fn a_repository_with_no_wip_is_a_cake_whose_slices_are_his_open_pull_requests() {
    let s = start_with(|root| {
        let pulls: Vec<serde_json::Value> = (1..=7)
            .map(|n| serde_json::json!({ "number": n, "title": format!("A <new> mark {n}"), "draft": n == 1, "head_ref": format!("mark-{n}") }))
            .collect();
        let others = serde_json::json!([
            { "repo": "loose", "default_branch": "main", "pulls": pulls, "private": false, "description": "Marks & more" },
            // a row with no pull request is not a cake
            { "repo": "bare", "default_branch": "main", "pulls": [], "private": false },
        ]);
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed": "2026-11-22", "repos": [], "no_wip": others });
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    let shelf = get(&s, "/?baker=o");
    assert!(shelf.contains("<a class=\"cake\" href=\"/c/o/loose\">"), "{shelf}");
    assert!(shelf.contains("<span class=\"cake-name\">loose</span><span class=\"vh\">: 7 pull requests open, and no wip here.</span>"), "{shelf}");
    assert!(!shelf.contains("/c/o/bare"), "{shelf}");
    let b = get(&s, "/c/o/loose");
    assert!(b.contains("<h1>The o/loose cake</h1>"), "{b}");
    assert!(b.contains("<p>Marks &amp; more</p><p>7 pull requests open, and no wip here.</p>"), "{b}");
    assert!(b.contains("<li>Pull request 1: A &lt;new&gt; mark 1, still in draft.</li><li>Pull request 2: A &lt;new&gt; mark 2, ready for review.</li>"), "{b}");
    // five of the seven, then that there are more: never how many
    assert_eq!(b.matches("<li>Pull request ").count(), 5, "{b}");
    assert!(b.contains("</ul><p>And more.</p>"), "{b}");
    assert!(b.contains("<a href=\"/?baker=o\" aria-current=\"true\">"), "{b}");
}

/// A cake's own screen also says, in words, what was cut and never served (the snapshot's `loose`
/// branches of that repository) and what was eaten lately (its `eaten`): a few, then "And more."
/// Another repository's are not said here. Days are said as words, not as numbers with dashes.
#[test]
fn a_cakes_screen_says_what_was_cut_and_never_served_and_what_was_eaten() {
    let s = start_with(|root| {
        let pulls = serde_json::json!([{ "number": 1, "title": "A mark", "draft": false, "head_ref": "mark" }]);
        let no_wip = serde_json::json!([
            { "repo": "loose", "default_branch": "main", "pulls": pulls, "private": false },
            { "repo": "plain", "default_branch": "main", "pulls": pulls, "private": false },
            { "repo": "olden", "default_branch": "main", "pulls": pulls, "private": false },
        ]);
        let branches: Vec<serde_json::Value> = (1..=6)
            .map(|n| serde_json::json!({ "name": format!("idea<{n}>"), "ahead_by": n, "last_commit": "2026-12-08" }))
            .collect();
        let loose = serde_json::json!([
            { "repo": "loose", "branches": branches, "older": 2, "more": false },
            { "repo": "elsewhere", "branches": [{ "name": "not-here", "ahead_by": 1, "last_commit": "2026-12-01" }], "older": 0, "more": false },
            { "repo": "olden", "branches": [], "older": 4, "more": true },
            { "repo": "plain", "branches": [{ "name": "one", "ahead_by": 1, "last_commit": "2026-12-01" }], "older": 0, "more": true },
        ]);
        let eaten = serde_json::json!([
            { "repo": "loose", "number": 9, "title": "Sprinkles & more", "merged": "2026-12-09" },
            { "repo": "elsewhere", "number": 10, "title": "Not here", "merged": "2026-12-09" },
            { "repo": "plain", "number": 11, "title": "Plain", "merged": "2026-12-07" },
        ]);
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed": "2026-11-22", "repos": [], "no_wip": no_wip, "loose": loose, "eaten": eaten, "eaten_more": true });
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    let b = get(&s, "/c/o/loose");
    assert!(b.contains("<p>6 slices cut and never served. Each is a branch that is pushed and ahead of the default branch, with no pull request.</p><ul><li>Branch idea&lt;1&gt;: 1 commit ahead, last commit 8 December.</li><li>Branch idea&lt;2&gt;: 2 commits ahead, last commit 8 December.</li>"), "{b}");
    // five of the six, then that there are more
    assert_eq!(b.matches("<li>Branch ").count(), 5, "{b}");
    assert!(b.contains("</ul><p>And more.</p><p>And 2 slices cut longer ago and never served.</p>"), "{b}");
    // the snapshot's search was cut short: this cake's eaten list may be short too, and says so
    assert!(b.contains("<p>1 slice eaten lately. Each is a pull request of yours that was merged in the last few days.</p><ul><li>Pull request 9: Sprinkles &amp; more, merged 9 December.</li></ul><p>There may be more: not every merged pull request was read.</p>"), "{b}");
    assert!(!b.contains("not-here") && !b.contains("Not here"), "{b}");
    // only old ones: counted, and the sentence does not start with "And"
    let olden = get(&s, "/c/o/olden");
    assert!(olden.contains("</ul><p>4 slices cut longer ago and never served.</p>"), "{olden}");
    assert!(!olden.contains("<li>Branch "), "{olden}");
    // a repository with more branches than the snapshot read: there may be more, not "there are more"
    let plain = get(&s, "/c/o/plain");
    assert!(plain.contains("<li>Branch one: 1 commit ahead, last commit 1 December.</li></ul><p>There may be more: this repository has more branches than were read.</p>"), "{plain}");
    assert!(!plain.contains("<p>And more.</p>"), "{plain}");
}

/// A slice cut and never served needs him: a cake on the shelf whose repository has a loose
/// branch the snapshot names raises it, after everything a wip itself needs (here, a cake with
/// other wip branches comes first). Branches the snapshot only counts as old raise nothing. A
/// repository with nothing else is a cake because of that branch, last on the shelf, and raises
/// it too. The words are about the slice, not the repository.
#[test]
fn a_slice_cut_and_never_served_needs_him() {
    let s = start_with(|root| {
        let pulls = serde_json::json!([{ "number": 1, "title": "A mark", "draft": false, "head_ref": "mark" }]);
        let no_wip = serde_json::json!([
            { "repo": "loose", "default_branch": "main", "pulls": pulls, "private": false },
            { "repo": "old", "default_branch": "main", "pulls": pulls, "private": false },
            { "repo": "single", "default_branch": "main", "pulls": pulls, "private": false },
        ]);
        // a wip with another wip branch beside it: the most urgent kind of need
        let repos = serde_json::json!([
            { "repo": "wippy", "default_branch": "main", "ahead_by": 1, "behind_by": 0, "status": "ahead", "other_wips": ["wip/older"], "plan_slices": 2 },
        ]);
        let loose = serde_json::json!([
            { "repo": "single", "branches": [{ "name": "only", "ahead_by": 1, "last_commit": "2026-12-06" }], "older": 0, "more": false },
            { "repo": "loose", "branches": [
                { "name": "idea<1>", "ahead_by": 3, "last_commit": "2026-12-08" },
                { "name": "idea-2", "ahead_by": 1, "last_commit": "2026-12-07" },
            ], "older": 0, "more": false },
            { "repo": "old", "branches": [], "older": 4, "more": false },
            { "repo": "idea-only", "branches": [{ "name": "x", "ahead_by": 1, "last_commit": "2026-12-01" }], "older": 0, "more": false },
        ]);
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed": "2026-11-22", "repos": repos, "no_wip": no_wip, "loose": loose });
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    // all of it is fleet work, which never waits on his hand: the cake of the day is not a stale
    // wip, and /attention says in one line that nothing needs him
    let window = get(&s, "/?baker=o");
    assert!(window.contains("<span class=\"day-loud\">All caught up!</span>"), "{window}");
    assert!(!window.contains("Too many wips!") && !window.contains("Cut and never served!"), "{window}");
    let a = get(&s, "/attention");
    assert!(a.contains("<p>Nothing needs you.</p>"), "{a}");
    assert!(!a.contains("never served") && !a.contains("other wip branches"), "{a}");
    // each is on its cake's own screen: the wip's other branches, and the slices cut and never served
    assert!(get(&s, "/c/o/wippy").contains("o/wippy has other wip branches"));
    let loose = get(&s, "/c/o/loose");
    assert!(loose.contains("Branch idea&lt;1&gt;") && loose.contains("Branch idea-2"), "{loose}");
    assert!(get(&s, "/c/o/single").contains("Branch only"));
    assert!(get(&s, "/c/o/idea-only").contains("Branch x"));
    assert_eq!(request(&s, "GET", "/attention?page=2").0, 404);
}

/// `/mine` is all of his work in words: the one heading says how many things need him, each kind
/// of need is one link to its first screen in `/attention`, and each baker is one link with how
/// many cakes it has and how many of them need him. A baker not read from GitHub yet is said to
/// be so. It stays inside the link budget and has no second page.
#[test]
fn mine_says_what_needs_him_and_lists_the_bakers() {
    let s = start_with(|root| {
        let pulls = serde_json::json!([{ "number": 1, "title": "A mark", "draft": false, "head_ref": "mark" }]);
        // one wip with another wip branch beside it, which also has a loose branch: two needs, one cake
        let repos = serde_json::json!([
            { "repo": "wippy", "default_branch": "main", "ahead_by": 1, "behind_by": 0, "status": "ahead", "other_wips": ["wip/older"], "plan_slices": 2 },
        ]);
        let no_wip = serde_json::json!([
            { "repo": "loose", "default_branch": "main", "pulls": pulls, "private": false },
            { "repo": "also", "default_branch": "main", "pulls": pulls, "private": false },
        ]);
        let loose = serde_json::json!([
            { "repo": "loose", "branches": [{ "name": "idea", "ahead_by": 3, "last_commit": "2026-12-08" }], "older": 0, "more": false },
            { "repo": "also", "branches": [{ "name": "other", "ahead_by": 1, "last_commit": "2026-12-08" }], "older": 0, "more": false },
            { "repo": "wippy", "branches": [{ "name": "third", "ahead_by": 1, "last_commit": "2026-12-08" }], "older": 0, "more": false },
        ]);
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed": "2026-11-22", "repos": repos, "no_wip": no_wip, "loose": loose });
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    // other wip branches and slices never served are fleet work, on each cake's screen: none of
    // it waits on his hand
    let b = get(&s, "/mine");
    assert!(b.contains("<h1>Nothing needs you</h1>") && b.contains("<p>All caught up.</p>"), "{b}");
    assert!(!b.contains("mine-needs") && !b.contains("never served"), "{b}");
    // its door is the first on the sign of every screen, and marks this page
    assert!(b.contains("<ul class=\"doors\" role=\"list\"><li><a class=\"how\" href=\"/mine\" aria-current=\"page\"><span aria-hidden=\"true\">★</span><span class=\"vh\">All my work</span></a></li>"), "{b}");
    assert!(get(&s, "/how").contains("<ul class=\"doors\" role=\"list\"><li><a class=\"how\" href=\"/mine\"><span aria-hidden=\"true\">★</span>"));
    assert_eq!(b.matches("<h1").count(), 1, "{b}");
    // four cakes on the shelf (the configured target too); none waits on his hand
    assert!(b.contains("<li><a href=\"/?baker=o\">Cakes by o</a>: 4 cakes, none needs you.</li>"), "{b}");
    assert!(b.matches("<a ").count() <= 12, "{b}");
    assert_eq!(request(&s, "GET", "/mine?page=2").0, 404);

    // a slice on the counter waits only for his key: that is his, one kind, linked to its card
    let counter = start_with(|root| {
        let repos = serde_json::json!([
            { "repo": "wippy", "default_branch": "main", "ahead_by": 1, "behind_by": 0, "status": "ahead", "other_wips": ["wip/older"], "plan_slices": 2 },
        ]);
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed": "2026-11-22", "repos": repos,
            "counter": [{ "repo": "wippy", "numbers": [3], "more": false }] });
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    let b = get(&counter, "/mine");
    assert!(b.contains("<h1>1 thing needs you</h1>"), "{b}");
    // where the list sits says what it is: its heading is for a screen reader
    assert!(b.contains("<h2 id=\"mine-needs\" class=\"vh\">What needs you</h2><ul role=\"list\" aria-labelledby=\"mine-needs\"><li><a href=\"/attention#need-1\">1 cake with "), "{b}");
    assert!(!b.contains("other wip branches"), "{b}");
    assert!(get(&counter, "/attention").contains("<li id=\"need-1\">"));

    // with nothing waiting, the heading says so
    let quiet = start_with(|root| {
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed": "2026-11-22", "repos": [] });
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    let b = get(&quiet, "/mine");
    assert!(b.contains("<h1>Nothing needs you</h1>"), "{b}");
    assert!(b.contains("<p>All caught up.</p>"), "{b}");
    assert!(b.contains("<a href=\"/?baker=o\">Cakes by o</a>: 1 cake, none needs you.</li>"), "{b}");

    // a baker GitHub has not been read for: not known, which is not the same as nothing
    let unread = start_with(|_| {});
    let b = get(&unread, "/mine");
    assert!(b.contains("<h1>Not every baker has been read yet</h1>"), "{b}");
    assert!(b.contains("<p>Nothing is known to need you so far.</p>"), "{b}");
    assert!(b.contains("<a href=\"/?baker=o\">Cakes by o</a>: not read from GitHub yet.</li>"), "{b}");
}

/// What a page costs to read, the way a screen reader walks it: (words, nodes).
///
/// Words: the whitespace-separated pieces of the page body's text that hold a letter or a digit
/// (a lone `·` or `,` is not a word). The text is everything a reader meets: the visible text, the
/// screen-reader-only (`vh`) text, and the alt text of each image. Not counted: `<style>`,
/// `<script>`, comments and drawings (`<svg>`, which are `aria-hidden`).
///
/// Nodes: the elements a screen reader announces: headings (`h1` to `h6`), links, list items,
/// buttons, images with alt text, and the landmarks (`main`, `nav`, `header`).
///
/// design/README.md ("A page's reading budget") says the same; `design/page-budget.json` holds the
/// ceilings.
fn reading(html: &str) -> (usize, usize) {
    let body = html.split_once("<body>").map_or(html, |(_, b)| b);
    // drop what is not read
    let mut text = String::new();
    let mut rest = body;
    while let Some(at) = rest.find('<') {
        text.push_str(&rest[..at]);
        rest = &rest[at..];
        let drop_to = ["style", "script", "svg"]
            .iter()
            .find(|t| rest.starts_with(&format!("<{t}")) && rest[t.len() + 1..].starts_with(['>', ' ']))
            .map(|t| format!("</{t}>"));
        let end = match drop_to {
            Some(close) => rest.find(&close).map_or(rest.len(), |e| e + close.len()),
            None if rest.starts_with("<!--") => rest.find("-->").map_or(rest.len(), |e| e + 3),
            None => rest.find('>').map_or(rest.len(), |e| e + 1),
        };
        let tag = &rest[..end];
        if tag.starts_with("<img ") {
            if let Some(alt) = tag.split("alt=\"").nth(1).and_then(|a| a.split('"').next()) {
                text.push(' ');
                text.push_str(alt);
                text.push(' ');
            }
        }
        // a tag ends a word: `a</a><a>b` is two
        text.push(' ');
        rest = &rest[end..];
    }
    text.push_str(rest);
    let words = text.split_whitespace().filter(|w| w.chars().any(char::is_alphanumeric)).count();
    let mut nodes = 0;
    for piece in body.split('<').skip(1) {
        let name: String = piece.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        let tag = piece.split('>').next().unwrap_or("");
        nodes += match name.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "a" | "li" | "button" | "main" | "nav" | "header" => 1,
            "img" if tag.split("alt=\"").nth(1).and_then(|a| a.split('"').next()).is_some_and(|a| !a.trim().is_empty()) => 1,
            _ => 0,
        };
    }
    (words, nodes)
}

#[test]
fn reading_counts_words_and_announced_nodes() {
    let page = "<html><head><title>no no</title><style>a b c</style></head><body><header><h1>Two words</h1></header><main><ul><li><a href=\"/x\">one<span class=\"vh\">,</span></a></li></ul><svg><title>skip me</title></svg><img src=\"/a\" alt=\"an image\"><img src=\"/b\" alt=\"\"><!-- gone --><p>a<b>b</b> · c</p></main></body></html>";
    // Two words | one | an image | a b c: eight (the middle dot and the comma are not words)
    assert_eq!(reading(page), (8, 6), "words, then header + h1 + main + li + a + the one image with alt");
}

/// The pages a reader meets, each from a fixture, in the order `design/page-budget.json` lists them.
fn budgeted_pages() -> Vec<(&'static str, String)> {
    let mut out = vec![];
    // the shop window and a baker's cake that is not a target: the full fixture
    let full = start_full();
    out.push(("shop-window", get(&full, "/")));
    out.push(("shop-cake", get(&full, "/c/o/alpha")));
    out.push(("cake-nine-planned-slices", get(&full, "/t/0")));
    // a small cake, planned, then served with pull request cards, then a slice with a claim
    let s = start();
    out.push(("cake-planned", get(&s, "/t/0")));
    out.push(("slice-planned", get(&s, "/t/0/s/one")));
    serve_one(&s, serde_json::json!({ "mergeable_state": "clean" }));
    out.push(("cake-served-pr-card", get(&s, "/t/0")));
    out.push(("slice-served", get(&s, "/t/0/s/one")));
    let q = start_with_intent();
    out.push(("slice-with-claim", get(&q, "/t/0/s/one")));
    out
}

/// A page's reading budget, as web bundle budgets work: `design/page-budget.json` holds a ceiling
/// of words and of nodes for each page, and a page rendered over its ceiling fails here. Raise a
/// ceiling only in a commit that says why the page needs the words.
#[test]
fn no_page_is_over_its_reading_budget() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../design/page-budget.json");
    let budget: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let mut over = vec![];
    for (name, html) in budgeted_pages() {
        let (words, nodes) = reading(&html);
        if std::env::var_os("CAKE_PAGE_BUDGET_PRINT").is_some() {
            eprintln!("budget {name}: {words} words, {nodes} nodes");
        }
        let cap = &budget["pages"][name];
        let (Some(w), Some(n)) = (cap["words"].as_u64(), cap["nodes"].as_u64()) else {
            over.push(format!("{name}: no ceiling in design/page-budget.json (measured {words} words, {nodes} nodes)"));
            continue;
        };
        if words as u64 > w {
            over.push(format!("{name}: {words} words, over its ceiling of {w}"));
        }
        if nodes as u64 > n {
            over.push(format!("{name}: {nodes} nodes, over its ceiling of {n}"));
        }
    }
    assert!(over.is_empty(), "{}", over.join("\n"));
}

/// A repository whose only work is a slice cut and never served (no wip, no open pull request, a
/// named branch in the snapshot's `loose`) is a cake too: a whole one, on the shelf, with its own
/// screen, and it raises the need. Otherwise that work is nowhere in the shop.
#[test]
fn a_repository_with_only_a_slice_never_served_is_a_whole_cake() {
    let s = start_with(|root| {
        let loose = serde_json::json!([
            { "repo": "idea", "branches": [{ "name": "spike", "ahead_by": 2, "last_commit": "2026-12-08" }], "older": 0, "more": false },
            // only old branches, none named: not a cake
            { "repo": "attic", "branches": [], "older": 3, "more": false },
            // a repository with open pull requests is already a cake: one cake, not two
            { "repo": "both", "branches": [{ "name": "try", "ahead_by": 1, "last_commit": "2026-12-08" }], "older": 0, "more": false },
        ]);
        let no_wip = serde_json::json!([
            { "repo": "both", "default_branch": "main", "pulls": [{ "number": 1, "title": "A mark", "draft": false, "head_ref": "mark" }], "private": false },
        ]);
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed": "2026-11-22", "repos": [], "no_wip": no_wip, "loose": loose });
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    let shelf = get(&s, "/?baker=o");
    assert!(shelf.contains("<span class=\"cake-name\">idea</span><span class=\"vh\">: 1 slice cut and never served, no pull request open, and no wip here.</span>"), "{shelf}");
    assert!(!shelf.contains("/c/o/attic"), "{shelf}");
    // `both` is one cake, not two; a slice never served is fleet work, never the cake of the day,
    // so the shelf holds all three (the configured target, `both` and `idea`)
    assert!(shelf.contains("<span class=\"day-loud\">All caught up!</span>"), "{shelf}");
    assert_eq!(shelf.matches("<a class=\"cake\" href=\"/c/o/both\">").count(), 1, "{shelf}");
    assert_eq!(shelf.matches("<a class=\"cake\" ").count(), 3, "{shelf}");
    let b = get(&s, "/c/o/idea");
    assert!(b.contains("<h1>The o/idea cake</h1>"), "{b}");
    assert!(b.contains("<p>1 slice cut and never served, no pull request open, and no wip here.</p>"), "{b}");
    assert!(!b.contains("Its slices are your open pull requests") && !b.contains("<ul></ul>"), "{b}");
    assert!(b.contains("spike"), "the screen names the branch: {b}");
    assert_eq!(request(&s, "GET", "/c/o/attic").0, 404);
    // its branch is said on its own screen, and nothing of it waits on his hand
    assert!(get(&s, "/c/o/both").contains("Branch try"));
    assert!(get(&s, "/attention").contains("<p>Nothing needs you.</p>"));
}

/// A slice on the counter needs him, and only him: a cake whose repository has pull requests that
/// wait only on his key raises it, after what a wip itself needs and before the slices cut and
/// never served. The cake's own screen names those pull requests first.
#[test]
fn a_slice_on_the_counter_needs_only_him() {
    let s = start_with(|root| {
        let pulls = serde_json::json!([{ "number": 1, "title": "A mark", "draft": false, "head_ref": "mark" }]);
        let seven = serde_json::json!([
            { "number": 8, "title": "A step", "draft": false, "head_ref": "step" },
            { "number": 7, "title": "A door", "draft": false, "head_ref": "door" },
        ]);
        let no_wip = serde_json::json!([
            { "repo": "loose", "default_branch": "main", "pulls": pulls, "private": false },
            { "repo": "plated", "default_branch": "main", "pulls": pulls, "private": false },
            { "repo": "one", "default_branch": "main", "pulls": seven, "private": false },
        ]);
        let loose = serde_json::json!([
            { "repo": "loose", "branches": [{ "name": "idea", "ahead_by": 3, "last_commit": "2026-12-08" }], "older": 0, "more": false },
        ]);
        let counter = serde_json::json!([
            // an entry that is not a number is not a slice: seven, not eight
            { "repo": "plated", "numbers": [41, 40, 39, 38, 37, 36, 35, "x"], "more": false },
            { "repo": "one", "numbers": [7], "more": true },
            { "repo": "not-a-cake", "numbers": [1], "more": false },
        ]);
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed": "2026-11-22", "repos": [], "no_wip": no_wip, "loose": loose, "counter": counter });
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    // on the counter comes before cut and never served, whatever the order of the shelf
    let window = get(&s, "/?baker=o");
    assert!(window.contains("<span class=\"day-loud\">7 slices on the counter!</span>"), "{window}");
    // both counters on one screen, each a card with its next action; the slice never served is
    // fleet work and is not here
    let a = get(&s, "/attention");
    assert!(a.contains("<li id=\"need-1\">") && a.contains("<p>7 slices of o/plated are on the counter: pull requests 41, 40, 39 and more, which are ready, with every check passed, and wait only for your key. Next: land them with your key.</p>"), "{a}");
    assert!(a.contains("<a class=\"button\" href=\"https://github.com/o/plated/pull/41\">Land pull request 41</a><a class=\"button\" href=\"/c/o/plated\">Open plated</a>"), "{a}");
    assert!(a.contains("<li id=\"need-2\">") && a.contains("<p>1 slice of o/one is on the counter: pull request 7, which is ready, with every check passed, and waits only for your key. Next: land it with your key.</p>"), "{a}");
    assert!(!a.contains("never served") && !a.contains("need-3"), "{a}");
    assert_eq!(request(&s, "GET", "/attention?page=2").0, 404);
    // /mine counts the kind, and links to its first card
    let mine = get(&s, "/mine");
    assert!(mine.contains("<ul role=\"list\" aria-labelledby=\"mine-needs\"><li><a href=\"/attention#need-1\">2 cakes with slices on the counter, waiting only for your key</a></li></ul>"), "{mine}");
    // a cake with no wip already lists his pull requests: the ones on the counter say so there
    // and come first, and the counter is a sentence, not a second list
    let b = get(&s, "/c/o/plated");
    assert!(b.contains("<p>7 slices on the counter. Each is ready, with every check passed, and waits only for your key.</p>"), "{b}");
    assert!(b.contains("<li>Pull request 1: A mark, ready for review.</li>"), "{b}");
    let b = get(&s, "/c/o/one");
    assert!(b.contains("<li>Pull request 7: A door, ready for review, on the counter.</li><li>Pull request 8: A step, ready for review.</li>"), "{b}");
    assert!(b.contains("<p>1 slice on the counter. It is ready, with every check passed, and waits only for your key.</p><p>There may be more.</p>"), "{b}");
    assert!(!get(&s, "/c/o/loose").contains("on the counter"), "the loose cake has nothing on the counter");

    // a wip's screen lists its slices, his open pull requests there: each its number, a link to
    // review it in Changeling, its title, where it stands and how its checks stand; the counter
    // then only counts its own, since the list names them
    let s = start_with(|root| {
        let mut pulls = vec![
            serde_json::json!({ "number": 9, "title": "A <lid>", "draft": false, "head_ref": "lid", "checks": "success" }),
            serde_json::json!({ "number": 8, "title": "", "draft": false, "head_ref": "pan" }),
        ];
        pulls.extend((4..=7).rev().map(|n| serde_json::json!({ "number": n, "title": format!("Slice {n}"), "draft": n == 4, "head_ref": format!("s{n}"), "checks": "failure" })));
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed": "2026-11-22", "repos": [{
            "repo": "r", "default_branch": "main", "ahead_by": 1, "behind_by": 0,
            "prs_ready": 5, "prs_draft": 1, "plan_slices": 6,
            "other_wips": [], "other_wips_more": false,
            "pulls": pulls,
        }], "counter": [{ "repo": "r", "numbers": [9, 8, 7, 6, 5], "more": false }] });
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    let b = get(&s, "/c/o/r");
    assert!(b.contains("<p>5 slices on the counter. Each is ready, with every check passed, and waits only for your key.</p>"), "{b}");
    assert!(!b.contains("<li>Pull request 9: A &lt;lid&gt;.</li>"), "the counter names them again: {b}");
    assert!(b.contains("<ul class=\"pulls\"><li><a href=\"https://changeling.example/gh/o/r/pull/9\">Pull request 9</a>: A &lt;lid&gt;, ready for review, on the counter, checks passed.</li><li><a href=\"https://changeling.example/gh/o/r/pull/8\">Pull request 8</a>, ready for review, on the counter.</li>"), "{b}");
    // one screen holds four; the rest are a rotary away
    assert_eq!(b.matches("<li><a href=\"https://changeling.example/gh/o/r/pull/").count(), 4, "{b}");
    assert!(b.contains("<a class=\"arrow next\" href=\"/c/o/r?page=2\"><span class=\"vh\">More slices of r</span>"), "{b}");
    let two = get(&s, "/c/o/r?page=2");
    assert!(two.contains("<title>cake shop: o/r, screen 2</title>"), "{two}");
    assert!(two.contains("Pull request 5</a>: Slice 5, ready for review, on the counter, checks failing.</li><li><a href=\"https://changeling.example/gh/o/r/pull/4\">Pull request 4</a>: Slice 4, still in draft, checks failing.</li></ul>"), "{two}");
    assert_eq!(request(&s, "GET", "/c/o/r?page=3").0, 404);
}

/// The body of a plain reply: what follows the blank line after the head.
fn body_of(reply: &str) -> &str {
    reply.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("")
}

/// Open `GET path`, read what arrives for up to `wait`, and return it (head included). The stream
/// stays open on the server's side, so this stops on the timeout, not on the end of the reply.
fn read_stream(s: &Server, path: &str, wait: std::time::Duration, until: &str) -> String {
    let mut c = TcpStream::connect(&s.addr).unwrap();
    c.write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
        .unwrap();
    let end = std::time::Instant::now() + wait;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while std::time::Instant::now() < end {
        c.set_read_timeout(Some(end - std::time::Instant::now())).unwrap();
        match c.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
                if !until.is_empty() && String::from_utf8_lossy(&out).contains(until) {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn sitemap_lists_the_top_pages_and_each_answers() {
    let s = start();
    let (st, r) = request(&s, "GET", "/sitemap.xml");
    assert_eq!(st, 200, "{r}");
    assert!(r.contains("Content-Type: application/xml"), "{r}");
    let body = body_of(&r);
    assert!(
        body.starts_with(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">"
        ),
        "{body}"
    );
    // absolute https on the Host the request carried
    let paths: Vec<&str> = body
        .split("<loc>https://localhost")
        .skip(1)
        .map(|p| p.split("</loc>").next().unwrap())
        .collect();
    assert_eq!(body.matches("<loc>").count(), paths.len(), "{body}");
    for want in ["/", "/attention", "/mine", "/how", "/bakers"] {
        assert!(paths.contains(&want), "{want} is not listed: {paths:?}");
    }
    // a page the sitemap names must be one the server answers
    for p in &paths {
        assert_eq!(request(&s, "GET", p).0, 200, "{p} is listed but does not answer 200");
    }
    assert_eq!(request(&s, "HEAD", "/sitemap.xml").0, 200);
}

#[test]
fn api_is_json_read_only_and_listed() {
    let s = start();
    // the listing names every endpoint, and each one it names answers
    let (st, r) = request(&s, "GET", "/api/");
    assert_eq!(st, 200, "{r}");
    assert!(r.contains("Content-Type: application/json"), "{r}");
    let list: serde_json::Value = serde_json::from_str(body_of(&r)).unwrap();
    let paths: Vec<&str> = list["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    for want in ["/api/", "/api/shop", "/api/t/<n>", "/api/attention", "/events"] {
        assert!(paths.contains(&want), "{want} is not listed: {paths:?}");
    }
    assert_eq!(request(&s, "GET", "/api").0, 200);

    // the shop and the attention list are objects with their one key
    let (st, r) = request(&s, "GET", "/api/shop");
    assert_eq!(st, 200, "{r}");
    let shop: serde_json::Value = serde_json::from_str(body_of(&r)).unwrap();
    assert!(shop["bakers"].is_array(), "{r}");
    assert_eq!(request(&s, "GET", "/api/shop?baker=nobody").0, 404);
    let (st, r) = request(&s, "GET", "/api/attention");
    assert_eq!(st, 200, "{r}");
    let attn: serde_json::Value = serde_json::from_str(body_of(&r)).unwrap();
    assert!(attn["needs"].is_array(), "{r}");

    // one cake's slices: what `cake show --json` prints for the target
    let (st, r) = request(&s, "GET", "/api/t/0");
    assert_eq!(st, 200, "{r}");
    let show: serde_json::Value = serde_json::from_str(body_of(&r)).unwrap();
    assert!(show.is_object(), "{r}");
    assert_eq!(request(&s, "GET", "/api/t/99").0, 404);
    assert_eq!(request(&s, "GET", "/api/t/x").0, 404);
    assert_eq!(request(&s, "GET", "/api/nothing").0, 404);

    // an error is a sentence in JSON, never the raw error
    let (_, r) = request(&s, "GET", "/api/t/99");
    let e: serde_json::Value = serde_json::from_str(body_of(&r)).unwrap();
    assert!(e["error"].is_string(), "{r}");

    // GET and HEAD only; HEAD has the head and no body
    for p in ["/api/", "/api/shop", "/api/t/0", "/api/attention", "/events"] {
        let (st, r) = request(&s, "POST", p);
        assert_eq!(st, 405, "POST {p}: {r}");
        assert!(r.contains("Allow: GET, HEAD"), "{r}");
    }
    let (st, r) = request(&s, "HEAD", "/api/shop");
    assert_eq!(st, 200, "{r}");
    assert_eq!(body_of(&r), "", "{r}");
    assert!(r.contains("Content-Length:"), "{r}");

    // a host that is not allowed gets nothing, here as everywhere
    let (st, _) = raw(&s, "GET /api/shop HTTP/1.1\r\nHost: evil.example\r\n\r\n");
    assert_eq!(st, 403);
}

#[test]
fn events_send_the_shop_once_and_again_only_on_change() {
    let s = start();
    let wait = std::time::Duration::from_secs(10);
    let r = read_stream(&s, "/events", wait, "\n\n");
    assert!(r.starts_with("HTTP/1.1 200 OK"), "{r}");
    assert!(r.contains("Content-Type: text/event-stream"), "{r}");
    let ev = body_of(&r);
    assert!(ev.starts_with("event: shop\nid: "), "{r}");
    let id = ev.lines().nth(1).unwrap().trim_start_matches("id: ").to_string();
    let data = ev.lines().nth(2).unwrap().strip_prefix("data: ").unwrap();
    // the event's data is the /api/shop body
    let (_, api) = request(&s, "GET", "/api/shop");
    assert_eq!(data, body_of(&api));

    // a subscriber that already holds this one is sent nothing until something changes
    let r = read_stream(
        &s,
        &format!("/events?since={id}"),
        std::time::Duration::from_secs(5),
        "event:",
    );
    assert!(r.starts_with("HTTP/1.1 200 OK"), "{r}");
    assert!(!body_of(&r).contains("event:"), "the same body was sent again: {r}");
}

#[test]
fn every_screen_registers_read_only_webmcp_tools() {
    let s = start();
    for p in ["/", "/c/o/r", "/t/0"] {
        let (st, b) = request(&s, "GET", p);
        if st != 200 {
            continue; // not every path exists in the fixture; the ones that do must carry the tools
        }
        assert!(b.contains("document.modelContext"), "{p}: {b}");
        assert!(b.contains("navigator.modelContext"), "{p}: {b}");
        for tool in ["cake_shop", "cake_show", "cake_attention"] {
            assert!(b.contains(tool), "{p} lacks {tool}");
        }
        assert!(b.contains("readOnlyHint") && b.contains("untrustedContentHint"), "{p}");
        // read tools only: every description says so
        assert!(b.matches("Read-only.").count() >= 3, "{p}");
    }
}

/// The bakers are the awning, the shop's name is a sticker, and the cake waves in the window
/// (Bobby 2026-12-12). The awning is the shop's one navigation: all his work at one end, every
/// baker's panel, how cake works at the other end, each a link with a whole name, and only the
/// panel the page stands behind is marked. The cake in the window is drawn round a drawing a
/// screen reader skips, and its hand moves only for a reader who has not asked for stillness.
#[test]
fn the_bakers_are_the_awning_the_name_a_sticker_and_the_cake_waves_in_the_window() {
    let s = start_full();
    let b = get(&s, "/?baker=p");
    let at = b.find("<nav class=\"awning\" aria-label=\"Shop\">").unwrap_or_else(|| panic!("no awning: {b}"));
    let nav = &b[at..at + b[at..].find("</nav>").unwrap()];
    assert!(nav.starts_with("<nav class=\"awning\" aria-label=\"Shop\"><ul class=\"doors\" role=\"list\"><li><a class=\"how\" href=\"/mine\">"), "{nav}");
    assert!(nav.ends_with("<span class=\"vh\">How it works</span></a></li></ul>"), "{nav}");
    assert!(nav.contains("<a href=\"/?baker=p\" aria-current=\"page\"><svg class=\"baker-art\""), "{nav}");
    assert!(nav.contains("<a href=\"/?baker=o\"><svg class=\"baker-art\""), "{nav}");
    assert_eq!(nav.matches("aria-current").count(), 1, "{nav}");
    assert_eq!(nav.matches("<span class=\"vh\">Cakes by </span>").count(), 2, "{nav}");
    // the sticker sits in the sign beside the awning, before it, as the page's first image
    let sign = &b[b.find("<header class=\"sign\">").unwrap()..b.find("</header>").unwrap()];
    assert!(sign.find("<p class=\"name\">").unwrap() < sign.find("<nav class=\"awning\"").unwrap(), "{sign}");
    // the cake of the day's drawing is skipped by a screen reader; its words are read
    let art = &b[b.find("<svg class=\"cake-art epic\"").unwrap_or_else(|| panic!("no cake of the day: {b}"))..];
    assert!(art[..art.find('>').unwrap()].contains("aria-hidden=\"true\""), "{}", &art[..200]);

    let css = &b[b.find("<style>").unwrap()..b.find("</style>").unwrap()];
    let motion = css.find("@media (prefers-reduced-motion:no-preference)").unwrap();
    // the window is drawn round the cake of the day, still
    assert!(css[..motion].contains(".day .cake-art.epic{"), "{css}");
    // the hanging hand waves only inside the block for readers who have not asked for stillness
    assert!(css[motion..].contains(".feature .cake-art .hand{"), "{css}");
    assert!(!css[..motion].contains(".hand{"), "{css}");
    // and the cake of the day no longer bobs: it waves from the window and stays put
    assert!(!css.contains("animation:bob"), "{css}");
}

/// Each baker in `/api/shop` carries the `next` list of their `cake shop` snapshot as it was written
/// (each open pull request's next step, by Changeling's section name), so the `/events` feed, whose
/// data is the `/api/shop` body, carries it with its cursor. A failed read passes on as `next_error`,
/// and with no snapshot there is neither, so a missing read never looks like nothing to do.
#[test]
fn the_shop_api_carries_each_pull_requests_next_step() {
    let next = serde_json::json!([
        { "repo": "r", "number": 7, "step": "To merge", "head": "abc123" },
        { "repo": "r", "number": 6, "step": "To fix", "head": null },
    ]);
    let s = start_with(|root| {
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed": "2026-11-22", "repos": [], "next": next });
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    let (st, r) = request(&s, "GET", "/api/shop?baker=o");
    assert_eq!(st, 200, "{r}");
    let shop: serde_json::Value = serde_json::from_str(body_of(&r)).unwrap();
    assert_eq!(shop["bakers"][0]["owner"], "o", "{r}");
    assert_eq!(shop["bakers"][0]["next"], next, "{r}");

    let s = start_with(|root| {
        let snapshot = serde_json::json!({ "owner": "o", "branch": "wip/x", "observed": "2026-11-22", "repos": [], "next_error": "rate limited" });
        std::fs::write(root.join("shop-o.json"), snapshot.to_string()).unwrap();
    });
    let (_, r) = request(&s, "GET", "/api/shop?baker=o");
    let shop: serde_json::Value = serde_json::from_str(body_of(&r)).unwrap();
    assert_eq!(shop["bakers"][0]["next_error"], "rate limited", "{r}");
    assert!(shop["bakers"][0].get("next").is_none(), "{r}");

    let s = start();
    let (_, r) = request(&s, "GET", "/api/shop?baker=o");
    let shop: serde_json::Value = serde_json::from_str(body_of(&r)).unwrap();
    assert_eq!(shop["bakers"][0]["owner"], "o", "{r}");
    assert!(shop["bakers"][0].get("next").is_none() && shop["bakers"][0].get("next_error").is_none(), "{r}");
}
