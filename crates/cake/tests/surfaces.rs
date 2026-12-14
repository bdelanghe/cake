//! cake's surfaces cannot drift: the CLI, `cake serve ui`'s `/api/`, the WebMCP tools every screen
//! registers and `cake mcp` all offer exactly the operations of the one table (`cake ops`). A verb
//! in one and missing from another fails here.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use serde_json::{Value, json};

const CAKE: &str = env!("CARGO_BIN_EXE_cake");

fn git(d: &Path, a: &[&str]) {
    let o = Command::new("git").arg("-C").arg(d).args(a).output().unwrap();
    assert!(o.status.success(), "{a:?}: {}", String::from_utf8_lossy(&o.stderr));
}

/// The table, as `cake ops --json` prints it.
fn ops() -> Vec<Value> {
    let o = Command::new(CAKE).args(["ops", "--json"]).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice::<Value>(&o.stdout).unwrap().as_array().unwrap().clone()
}

fn names(v: &[Value]) -> Vec<String> {
    v.iter().map(|o| o["name"].as_str().unwrap().to_string()).collect()
}

/// A `cake serve ui` over a one-wip fixture; the clone is `work`.
struct Shop {
    child: Child,
    addr: String,
    work: PathBuf,
    _d: tempfile::TempDir,
}

impl Drop for Shop {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn shop() -> Shop {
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
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "wip: all"]);
    let dir = root.join("cake-x");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("plan.toml"),
        "[meta]\nbase='main'\ntrunk='main'\nbranch='stack/{n}-{id}'\n[[slice]]\nid='one'\ntitle='feat: one'\ntake=['a.txt']\n",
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
    let mut child = Command::new(CAKE)
        .args(["serve", "ui", "--targets"])
        .arg(&t)
        .args(["--listen", "127.0.0.1:0"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let addr = line.trim().strip_prefix("listening on http://").unwrap().to_string();
    Shop { child, addr, work, _d: d }
}

fn get(s: &Shop, path: &str) -> (u16, String) {
    let mut c = TcpStream::connect(&s.addr).unwrap();
    write!(c, "GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut out = String::new();
    let _ = c.read_to_string(&mut out);
    let code = out.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = out.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
    (code, body)
}

/// Send `msgs` to `cake mcp <args>` and read one reply per request (an `id`).
fn mcp(args: &[&str], msgs: &[Value]) -> Vec<Value> {
    let mut child = Command::new(CAKE)
        .arg("mcp")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut i = child.stdin.take().unwrap();
        for m in msgs {
            writeln!(i, "{m}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn call(id: u64, name: &str, arguments: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": arguments}})
}

fn text_of(reply: &Value) -> (&str, bool) {
    let r = &reply["result"];
    (r["content"][0]["text"].as_str().unwrap(), r["isError"].as_bool().unwrap())
}

#[test]
fn every_op_is_a_cli_verb_main_dispatches() {
    let usage = String::from_utf8(Command::new(CAKE).output().unwrap().stderr).unwrap();
    let main = include_str!("../src/main.rs");
    for o in ops() {
        let cli = o["cli"].as_str().unwrap();
        let words: Vec<&str> = cli.split(' ').skip(1).take_while(|w| !w.starts_with('-') && !w.starts_with('[')).collect();
        let verb = words.join(" ");
        assert!(
            usage.lines().any(|l| l == format!("  {verb}") || l.starts_with(&format!("  {verb} "))),
            "{}: `cake {verb}` is not in the usage",
            o["name"]
        );
        assert!(main.contains(&format!("Some(\"{}\")", words[0])), "{}: main does not dispatch {:?}", o["name"], words[0]);
    }
    // and the two verbs that render the table are there themselves
    for v in ["ops", "mcp"] {
        assert!(usage.lines().any(|l| l.starts_with(&format!("  {v} "))), "{v} is not in the usage");
    }
}

#[test]
fn mcp_lists_every_op_and_nothing_else() {
    let want = names(&ops());
    let r = mcp(
        &[],
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        ],
    );
    assert_eq!(r.len(), 2, "a notification is never answered: {r:?}");
    assert_eq!(r[0]["result"]["protocolVersion"], "2025-06-18");
    let tools = r[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(names(tools), want);
    for t in tools {
        assert_eq!(t["annotations"]["readOnlyHint"], true, "{t}");
        assert_eq!(t["inputSchema"]["type"], "object", "{t}");
    }
}

#[test]
fn the_shop_api_and_its_webmcp_tools_are_exactly_the_ops_with_a_route() {
    let ops = ops();
    let routed: Vec<&Value> = ops.iter().filter(|o| o["api"].is_string()).collect();
    assert!(!routed.is_empty());
    let s = shop();

    // /api/ lists each routed op, and each listed route answers
    let (code, body) = get(&s, "/api/");
    assert_eq!(code, 200, "{body}");
    let index: Value = serde_json::from_str(&body).unwrap();
    let listed: Vec<&Value> = index["endpoints"].as_array().unwrap().iter().filter(|e| e["tool"].is_string()).collect();
    assert_eq!(
        listed.iter().map(|e| e["tool"].as_str().unwrap()).collect::<Vec<_>>(),
        routed.iter().map(|o| o["name"].as_str().unwrap()).collect::<Vec<_>>()
    );
    for e in &listed {
        let path = e["path"].as_str().unwrap().replace("<n>", "0");
        let (code, body) = get(&s, &path);
        assert_eq!(code, 200, "{path} is declared but not answered: {body}");
    }

    // every screen registers a WebMCP tool for each routed op, and none for the rest
    let (code, page) = get(&s, "/");
    assert_eq!(code, 200);
    for o in &ops {
        let name = o["name"].as_str().unwrap();
        let there = page.contains(&format!("\"name\":\"{name}\""));
        assert_eq!(there, o["api"].is_string(), "{name}: WebMCP registration {there}, /api route {}", o["api"]);
    }
}

#[test]
fn mcp_reads_the_shop_exactly_as_webmcp_does() {
    let s = shop();
    let shop_url = format!("http://{}", s.addr);
    let r = mcp(
        &["--shop", &shop_url],
        &[call(1, "cake_shop", json!({})), call(2, "cake_attention", json!({})), call(3, "cake_show", json!({"n": 0}))],
    );
    for (reply, path) in r.iter().zip(["/api/shop", "/api/attention", "/api/t/0"]) {
        let (t, err) = text_of(reply);
        assert!(!err, "{path}: {t}");
        assert_eq!(t, get(&s, path).1, "{path}");
    }
    // without a shop it says how to give one
    let r = mcp(&[], &[call(1, "cake_shop", json!({}))]);
    let (t, err) = text_of(&r[0]);
    assert!(err && t.contains("--shop"), "{t}");
}

#[test]
fn mcp_runs_a_read_verb_and_a_write_only_as_its_dry_run() {
    let s = shop();
    let dir = s.work.to_str().unwrap();
    let head = || String::from_utf8(Command::new("git").arg("-C").arg(&s.work).args(["rev-parse", "HEAD", "--abbrev-ref", "HEAD"]).output().unwrap().stdout).unwrap();
    let before = head();
    let r = mcp(
        &[],
        &[
            call(1, "cake_where", json!({"dir": dir})),
            call(2, "cake_stand", json!({"dir": dir, "onto": "main"})),
            call(3, "cake_land", json!({"dir": dir, "github_repo": "--apply"})),
            call(4, "cake_land", json!({"dir": dir, "github_repo": "o/r", "apply": true})),
            call(5, "cake_nothing", json!({})),
        ],
    );
    let (t, err) = text_of(&r[0]);
    assert!(!err, "{t}");
    let _: Value = serde_json::from_str(t).unwrap_or_else(|e| panic!("cake where --json: {e}: {t}"));

    // the write ran as a dry run and answered with the line that would apply it
    let (t, _) = text_of(&r[1]);
    assert!(t.contains("dry run: nothing was changed"), "{t}");
    assert!(t.ends_with(&format!("cake stand --repo {dir} --onto main --apply")), "{t}");
    assert_eq!(head(), before, "the dry run moved the wip");

    // no input reaches the CLI as a flag, and no unknown input is taken
    for reply in &r[2..4] {
        let (t, err) = text_of(reply);
        assert!(err, "{t}");
    }
    assert_eq!(r[4]["error"]["code"], -32602, "{}", r[4]);
}
