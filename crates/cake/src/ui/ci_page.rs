//! `/ci`, `/api/ci`, `/api/ci/facts` and `POST /api/ci/rerun`: every open pull request's CI on one
//! screen, one row per concern and one column per repo (`crate::ci::grid`), from the facts file
//! `cake ci` writes. A cell is a button, not a link (the screen keeps to its link budget): it opens
//! that cell's checks below the grid, the ones that block a merge first. Facts are read from the
//! file; reading them from facto is a follow-up.
//!
//! The one write: `POST /api/ci/rerun` asks GitHub to run a check again, by spawning
//! `cake ci rerun ... --json` (through the hub, as a normal user write). It is a dry run unless the
//! body says `"apply": true`; the body must be JSON (`Content-Type: application/json`, so a page on
//! another site cannot send it without a preflight this server never answers), a cross-site
//! `Sec-Fetch-Site` or an `Origin` that is not this host is refused, and the run must be one the
//! facts name.

use std::io::Write;
use std::net::TcpStream;
use std::path::Path;

use anyhow::Result;
use serde_json::{Value, json};

use super::esc;

/// The one path that takes a POST.
pub(crate) const CI_RERUN: &str = "/api/ci/rerun";
/// The most a POST body may be.
pub(crate) const MAX_POST_BYTES: usize = 4096;
/// The most rows an opened cell lists (each one link).
const OPEN_ROWS: usize = 6;

/// What `read_head` keeps of a request.
#[derive(Default, Debug)]
pub(crate) struct Head {
    pub line: String,
    pub host: String,
    pub content_type: String,
    pub origin: String,
    pub sec_fetch_site: String,
    pub body: Vec<u8>,
}

/// The facts beside the shop snapshots in `shop_dir`; none without one.
pub(crate) fn facts(shop_dir: Option<&Path>) -> Vec<Value> {
    shop_dir.map(|d| crate::ci::read_facts(&crate::ci::facts_path(d))).unwrap_or_default()
}

/// The facts file as `GET /api/ci/facts` answers it.
pub(crate) fn api_facts(facts: Vec<Value>) -> Value {
    json!({ "facts": facts })
}

fn state_word(s: &str) -> &'static str {
    match s {
        "fix" => "to fix",
        "unblock" => "to unblock",
        "act" => "to act",
        "rerun" => "to rerun",
        "pending" => "running",
        _ => "passing",
    }
}

fn band_heading(b: &str) -> &'static str {
    if b == "static" { "Static: the commit alone decides" } else { "Dynamic: needs a run or an environment" }
}

/// The repo's name without its owner, for a column heading.
fn short(repo: &str) -> &str {
    repo.rsplit('/').next().unwrap_or(repo)
}

/// The body of `/ci` (`?open=<concern>-<repo index>` opens one cell).
pub(crate) fn body(facts: &[Value], query: &str) -> String {
    let g = crate::ci::grid(facts);
    let repos: Vec<&str> = g["repos"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let open = super::query_value(query, "open").unwrap_or("");
    let mut h = String::new();
    if repos.is_empty() {
        h.push_str("<p>No CI facts yet: <code>cake ci</code> writes them after each shop refresh.</p>");
        h.push_str(SCRIPT);
        return h;
    }
    h.push_str("<form method=\"get\" action=\"/ci\" class=\"ci\"><table class=\"ci-grid\"><thead><tr><th scope=\"col\">Concern</th>");
    for r in &repos {
        h += &format!("<th scope=\"col\" title=\"{}\">{}</th>", esc(r), esc(short(r)));
    }
    h.push_str("</tr></thead>");
    let mut opened: Option<(String, &str, Value)> = None;
    for b in g["bands"].as_array().into_iter().flatten() {
        let band = b["band"].as_str().unwrap_or("");
        h += &format!(
            "<tbody><tr class=\"ci-band\"><th scope=\"rowgroup\" colspan=\"{}\">{}</th></tr>",
            repos.len() + 1,
            band_heading(band)
        );
        for c in b["concerns"].as_array().into_iter().flatten() {
            let name = c["concern"].as_str().unwrap_or("");
            let label = c["label"].as_str().unwrap_or(name);
            h += &format!("<tr><th scope=\"row\">{}</th>", esc(label));
            for (i, r) in repos.iter().enumerate() {
                let cell = &c["cells"][*r];
                if cell.is_null() {
                    h.push_str("<td class=\"ci-none\"><span aria-label=\"no checks\">·</span></td>");
                    continue;
                }
                let worst = cell["worst"].as_str().unwrap_or("pass");
                let count = cell["count"].as_u64().unwrap_or(0);
                let key = format!("{name}-{i}");
                if key == open {
                    opened = Some((label.to_string(), *r, cell.clone()));
                }
                h += &format!(
                    "<td class=\"ci-cell ci-{w}\"><button type=\"submit\" name=\"open\" value=\"{k}\" aria-label=\"{l} in {repo}: {count} {word}\"{cur}>{count}</button></td>",
                    w = esc(worst),
                    k = esc(&key),
                    l = esc(label),
                    repo = esc(r),
                    word = state_word(worst),
                    cur = if key == open { " aria-current=\"true\"" } else { "" },
                );
            }
            h.push_str("</tr>");
        }
        h.push_str("</tbody>");
    }
    h.push_str("</table></form>");
    match opened {
        Some((label, repo, cell)) => h += &open_cell(&label, repo, &cell),
        None => h.push_str("<p class=\"ci-note\">A cell opens its checks here, the ones that block a merge first. Read from the facts file <code>cake ci</code> writes; facto is a follow-up.</p>"),
    }
    h.push_str("<p class=\"ci-out\" role=\"status\" aria-live=\"polite\"></p>");
    h.push_str(SCRIPT);
    h
}

/// One opened cell: its rows, split into the ones that block a merge and the rest.
fn open_cell(label: &str, repo: &str, cell: &Value) -> String {
    let rows: Vec<&Value> = cell["rows"].as_array().into_iter().flatten().collect();
    let mut h = format!("<section class=\"ci-open\" aria-label=\"{l} in {r}\"><h2>{l} in {r}</h2>", l = esc(label), r = esc(repo));
    if rows.is_empty() {
        h.push_str("<p>Every check here passes.</p></section>");
        return h;
    }
    let mut shown = 0;
    for (heading, blocking) in [("Blocks merge", true), ("Not required", false)] {
        let here: Vec<&&Value> = rows.iter().filter(|r| (r["blocks_merge"] == true) == blocking).collect();
        if here.is_empty() {
            continue;
        }
        h += &format!("<h3>{heading}</h3><ul class=\"ci-rows\">");
        for r in here {
            if shown == OPEN_ROWS {
                break;
            }
            shown += 1;
            h += &row_html(r);
        }
        h.push_str("</ul>");
    }
    if shown < rows.len() {
        h.push_str("<p>More: <code>cake ci --concern --json</code>.</p>");
    }
    h.push_str("</section>");
    h
}

/// `repo#N · check · excerpt · link · next action`.
fn row_html(r: &Value) -> String {
    let s = |k: &str| r[k].as_str().unwrap_or("").to_string();
    let pr = r["pr"].as_u64().unwrap_or(0);
    let st = s("state");
    let a = &r["action"];
    let verb = a["verb"].as_str().unwrap_or("");
    let action = if a["method"] == "POST" {
        format!(
            "<button type=\"button\" class=\"ci-again\" data-body=\"{}\">{} (dry run first)</button>",
            esc(&a["body"].to_string()),
            esc(verb)
        )
    } else if !verb.is_empty() {
        format!("<span class=\"ci-verb\">{}</span>", esc(verb))
    } else {
        String::new()
    };
    let link = match (r["url"].as_str(), r["pr_url"].as_str()) {
        (Some(u), _) if u.starts_with("https://") => format!(" <a href=\"{}\">{} #{pr}: {}</a>", esc(u), esc(&s("repo")), esc(&s("check"))),
        (_, Some(u)) if u.starts_with("https://") => format!(" <a href=\"{}\">{} #{pr}: {}</a>", esc(u), esc(&s("repo")), esc(&s("check"))),
        _ => format!(" {} #{pr}: {}", esc(&s("repo")), esc(&s("check"))),
    };
    format!(
        "<li class=\"ci-row ci-{st}\"><span class=\"ci-state\">{}</span>{link} <span class=\"ci-excerpt\">{}</span> {action}</li>",
        state_word(&st),
        esc(&s("excerpt")),
        st = esc(&st),
    )
}

/// The page's own script: a rerun button sends a dry run, then offers to send it; and the CI WebMCP
/// tools. `cake_ci_rerun` is the one tool that writes (dry unless `apply`), so it has no
/// read-only hint.
const SCRIPT: &str = "<script type=\"text/javascript\">(function(){\
function post(b){return fetch('/api/ci/rerun',{method:'POST',headers:{'content-type':'application/json',accept:'application/json'},body:JSON.stringify(b)}).then(function(r){return r.text()})}\
var out=document.querySelector('.ci-out');\
document.querySelectorAll('.ci-again').forEach(function(btn){btn.addEventListener('click',function(){var b;try{b=JSON.parse(btn.getAttribute('data-body'))}catch(e){return}\
var go=btn.getAttribute('data-go')==='1';b.apply=go;btn.disabled=true;post(b).then(function(t){var v={};try{v=JSON.parse(t)}catch(e){}\
if(out)out.textContent=v.error?v.error:(go?'Sent: '+(v.sent||''):'Would send '+(v.would||'')+'. Press again to send it.');\
if(!go&&!v.error){btn.setAttribute('data-go','1');btn.textContent='Send the rerun'}btn.disabled=go&&!v.error}).catch(function(){btn.disabled=false})})});\
var c=document.modelContext||(navigator&&navigator.modelContext);if(!c||typeof c.registerTool!=='function')return;\
var A={readOnlyHint:true,untrustedContentHint:true};\
function get(u){return fetch(u,{headers:{accept:'application/json'}}).then(function(r){return r.text()}).then(function(t){return{content:[{type:'text',text:t}]}})}\
function reg(t){try{Promise.resolve(c.registerTool(t)).catch(function(){})}catch(e){}}\
reg({name:'cake_ci',title:'CI by concern',description:'Read-only. Every open pull request\\'s CI, one row per concern and one column per repo, each cell the worst result, a count and its rows. Same data as `cake ci --concern --json`.',inputSchema:{type:'object',properties:{}},annotations:A,execute:function(){return get('/api/ci')}});\
reg({name:'cake_ci_facts',title:'CI facts',description:'Read-only. The CiRun and CiExpected facts behind cake_ci. Same data as `cake ci --facts --json`.',inputSchema:{type:'object',properties:{}},annotations:A,execute:function(){return get('/api/ci/facts')}});\
reg({name:'cake_ci_rerun',title:'Rerun a check',description:'Asks GitHub to run a check again: kind check_run rerequests a check run, actions_run reruns an Actions run\\'s failed jobs. A dry run unless apply is true. Same as `cake ci rerun <repo> <id> [--run] [--apply]`. Take repo, run_id and kind from a row action in cake_ci.',inputSchema:{type:'object',properties:{repo:{type:'string'},run_id:{type:'integer',minimum:1},kind:{type:'string',enum:['check_run','actions_run']},apply:{type:'boolean'}},required:['repo','run_id','kind']},annotations:{untrustedContentHint:true},execute:function(a){return post(a||{}).then(function(t){return{content:[{type:'text',text:t}]}})}});\
})()</script>";

/// Whether a POST may be taken: JSON, same-site, from this host. `Err((status, why))` otherwise.
pub(crate) fn post_allowed(h: &Head) -> std::result::Result<(), (&'static str, &'static str)> {
    let ct = h.content_type.split(';').next().unwrap_or("").trim();
    if !ct.eq_ignore_ascii_case("application/json") {
        return Err(("415 Unsupported Media Type", "the body is JSON: Content-Type: application/json"));
    }
    if !h.sec_fetch_site.is_empty() && !matches!(h.sec_fetch_site.as_str(), "same-origin" | "none") {
        return Err(("403 Forbidden", "a page on another site cannot ask for a rerun"));
    }
    if !h.origin.is_empty() {
        let at = h.origin.split_once("://").map_or(h.origin.as_str(), |(_, a)| a);
        if !at.eq_ignore_ascii_case(&h.host) {
            return Err(("403 Forbidden", "a page on another site cannot ask for a rerun"));
        }
    }
    Ok(())
}

/// What `POST /api/ci/rerun` asks for: the `cake ci rerun` arguments, checked against the facts.
pub(crate) fn rerun_args(body: &[u8], facts: &[Value]) -> std::result::Result<Vec<String>, (&'static str, &'static str)> {
    let bad = ("400 Bad Request", "the body is {\"repo\": \"owner/name\", \"run_id\": <number>, \"kind\": \"check_run\"|\"actions_run\", \"apply\": true|false}");
    let v: Value = serde_json::from_slice(body).map_err(|_| bad)?;
    let (Some(repo), Some(id), Some(kind)) = (v["repo"].as_str(), v["run_id"].as_u64(), v["kind"].as_str()) else {
        return Err(bad);
    };
    if !crate::ci::valid_repo(repo) || !matches!(kind, "check_run" | "actions_run") {
        return Err(bad);
    }
    let known = facts
        .iter()
        .any(|f| f["repo"] == repo && crate::ci::rerun_target(f).is_some_and(|(i, k)| i == id && k == kind));
    if !known {
        return Err(("404 Not Found", "no CI fact names that run: GET /api/ci lists them"));
    }
    let mut args = vec!["ci".to_string(), "rerun".into(), repo.to_string(), id.to_string()];
    if kind == "actions_run" {
        args.push("--run".into());
    }
    if v["apply"] == true {
        args.push("--apply".into());
    }
    args.push("--json".into());
    Ok(args)
}

/// A reply to the POST: never cached, and its Allow names POST.
pub(crate) fn post_reply(s: &mut TcpStream, status: &str, body: &str) -> Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nAllow: POST\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes())?;
    s.write_all(body.as_bytes())?;
    super::drain(s);
    Ok(())
}

/// `POST /api/ci/rerun`, whole: checked, then `cake ci rerun` run as a child. An error answer is
/// a sentence; the raw error goes to the log.
pub(crate) fn rerun(s: &mut TcpStream, method: &str, h: &Head, cake: &str, shop_dir: Option<&Path>) -> Result<()> {
    let err = |m: &str| json!({ "error": m }).to_string();
    if method != "POST" {
        return post_reply(s, "405 Method Not Allowed", &err("this answers POST only"));
    }
    if let Err((st, why)) = post_allowed(h) {
        return post_reply(s, st, &err(why));
    }
    let args = match rerun_args(&h.body, &facts(shop_dir)) {
        Ok(a) => a,
        Err((st, why)) => return post_reply(s, st, &err(why)),
    };
    match super::run_json(cake, &args) {
        Ok(v) => post_reply(s, "200 OK", &v.to_string()),
        Err(e) => {
            eprintln!("cake serve ui: POST {CI_RERUN}: {e}");
            post_reply(s, "502 Bad Gateway", &err("the rerun could not be sent; the server log says why"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact() -> Value {
        json!({"kind": "CiRun", "repo": "o/a", "pr": 2, "check_run_id": 5, "run_id": 77, "name": "test"})
    }

    #[test]
    fn a_rerun_is_json_from_this_host_only() {
        let h = |ct: &str, site: &str, origin: &str| Head {
            host: "cake.example".into(),
            content_type: ct.into(),
            sec_fetch_site: site.into(),
            origin: origin.into(),
            ..Head::default()
        };
        assert!(post_allowed(&h("application/json", "", "")).is_ok());
        assert!(post_allowed(&h("application/json; charset=utf-8", "same-origin", "https://cake.example")).is_ok());
        assert_eq!(post_allowed(&h("text/plain", "", "")).unwrap_err().0, "415 Unsupported Media Type");
        assert_eq!(post_allowed(&h("application/json", "cross-site", "")).unwrap_err().0, "403 Forbidden");
        assert_eq!(post_allowed(&h("application/json", "", "https://evil.example")).unwrap_err().0, "403 Forbidden");
    }

    #[test]
    fn a_rerun_must_name_a_run_the_facts_hold_and_is_dry_unless_asked() {
        let facts = vec![fact()];
        let dry = rerun_args(br#"{"repo":"o/a","run_id":77,"kind":"actions_run"}"#, &facts).unwrap();
        assert_eq!(dry, ["ci", "rerun", "o/a", "77", "--run", "--json"]);
        let go = rerun_args(br#"{"repo":"o/a","run_id":77,"kind":"actions_run","apply":true}"#, &facts).unwrap();
        assert!(go.contains(&"--apply".to_string()));
        // the fact's rerun target is its Actions run, so its check run id alone is not one
        assert_eq!(rerun_args(br#"{"repo":"o/a","run_id":5,"kind":"check_run"}"#, &facts).unwrap_err().0, "404 Not Found");
        assert_eq!(rerun_args(br#"{"repo":"o/b","run_id":77,"kind":"actions_run"}"#, &facts).unwrap_err().0, "404 Not Found");
        assert_eq!(rerun_args(br#"{"repo":"o/../a","run_id":77,"kind":"actions_run"}"#, &facts).unwrap_err().0, "400 Bad Request");
        assert_eq!(rerun_args(b"not json", &facts).unwrap_err().0, "400 Bad Request");
    }

    #[test]
    fn the_grid_page_escapes_and_opens_one_cell() {
        let f = json!({"kind": "CiRun", "repo": "o/<a>", "pr": 2, "pr_url": "https://github.com/o/a/pull/2",
            "url": "https://github.com/o/a/runs/5", "name": "lint <x>", "concern": "style", "band": "static",
            "code_caused": true, "required": true, "action": "fix", "cdevents": crate::ci::FINISHED,
            "gh": {"status": "completed", "conclusion": "failure"}, "check_run_id": 5, "id": "x"});
        let page = body(&[f.clone()], "");
        assert!(page.contains("<table class=\"ci-grid\">"), "{page}");
        assert!(!page.contains("<a>") && !page.contains("lint <x>"), "{page}");
        assert!(!page.contains("class=\"ci-open\""), "{page}");
        let opened = body(&[f], "open=style-0");
        assert!(opened.contains("class=\"ci-open\""), "{opened}");
        assert!(opened.contains("Blocks merge"), "{opened}");
    }
}
