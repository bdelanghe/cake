//! The shop's tools for an agent: one table, three faces. `POST /mcp` serves it over MCP's
//! Streamable HTTP (JSON replies, no stream), every screen registers the same tools with WebMCP
//! (each one calls `/mcp`, so the page and the endpoint cannot disagree), and `cake serve tool`
//! runs them from the command line. Every link on a screen is a route of some tool here; a test
//! crawls the screens and fails on a link no tool stands for. Every tool reads: no link on the
//! shop writes anything, so no tool does either.

use std::sync::OnceLock;

use serde_json::{Value, json};

/// One tool: what it is called, what it reads, and which screens' links it stands for.
pub(crate) struct Tool {
    pub name: &'static str,
    pub title: &'static str,
    /// starts "Read-only."; the CLI line is added after it
    pub description: &'static str,
    /// the command that prints the same thing
    pub cli: &'static str,
    /// the screens whose links this tool follows: a segment `*` is any one segment, a last
    /// segment `**` is the rest of the path
    pub routes: &'static [&'static str],
    /// the JSON Schema of its arguments
    pub input: &'static str,
}

pub(crate) const TOOLS: &[Tool] = &[
    Tool {
        name: "cake_shop",
        title: "Cakes in the shop",
        description: "Read-only. Every cake in the shop, by baker, with its slices; each baker's `next` too. Optional baker narrows it to one owner (the shop window's baker filter).",
        cli: "cake shop --owner <owner> --json",
        routes: &["/"],
        input: r#"{"type":"object","properties":{"baker":{"type":"string"}}}"#,
    },
    Tool {
        name: "cake_attention",
        title: "What needs attention",
        description: "Read-only. What needs him, most urgent first, each with its one action.",
        cli: "cake show --foryou --json",
        routes: &["/attention"],
        input: r#"{"type":"object","properties":{}}"#,
    },
    Tool {
        name: "cake_show",
        title: "One cake",
        description: "Read-only. One cake and its slices, n being the target number (the `/t/<n>` of its link).",
        cli: "cake show --json",
        routes: &["/t/*"],
        input: r#"{"type":"object","properties":{"n":{"type":"integer","minimum":0}},"required":["n"]}"#,
    },
    Tool {
        name: "cake_next",
        title: "Each pull request's next step",
        description: "Read-only. The next step of each of his open pull requests in the repos where one is ready (To sign, To fix, To mark ready, To wait on CI, To merge), as his last `cake shop` read it, and when that was. repo and number narrow it to one pull request: its state. A repo where every pull request is a draft is not read.",
        cli: "cake serve tool cake_next --targets <toml> [baker=<owner>] [repo=<name>] [number=<n>]",
        routes: &[],
        input: r#"{"type":"object","properties":{"baker":{"type":"string"},"repo":{"type":"string"},"number":{"type":"integer","minimum":1}}}"#,
    },
    Tool {
        name: "cake_open",
        title: "Open a screen",
        description: "Read-only. Follow a link of the shop: the text of the screen at path, as a person reads it, each link written after its words. path is the link itself, such as `/c/<owner>/<repo>`, `/mine`, `/how`, `/bakers`, `/t/<n>/s/<slice>`, `/t/<n>/fridge`, `/t/<n>/pins`, `/attention?page=2` or `/?baker=<owner>&page=2`.",
        cli: "cake serve tool cake_open --targets <toml> path=<path>",
        routes: &[
            "/",
            "/attention",
            "/mine",
            "/how",
            "/bakers",
            "/c/*/*",
            "/t/*",
            "/t/*/s/**",
            "/t/*/fridge",
            "/t/*/pins",
        ],
        input: r#"{"type":"object","properties":{"path":{"type":"string","pattern":"^/"}},"required":["path"]}"#,
    },
];

/// Each tool as `tools/list` gives it: the description ends with the command that prints the
/// same thing, and `_meta` names the screens whose links it follows.
pub(crate) fn list() -> Vec<Value> {
    TOOLS
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "title": t.title,
                "description": format!("{} Same as `{}`.", t.description, t.cli),
                "inputSchema": serde_json::from_str::<Value>(t.input).unwrap_or_else(|_| json!({"type": "object"})),
                "annotations": { "readOnlyHint": true, "openWorldHint": false },
                "_meta": { "cake/routes": t.routes },
            })
        })
        .collect()
}

/// The script every screen ends with: it registers each tool of [`TOOLS`] through
/// `document.modelContext` (or `navigator.modelContext`), and each one's `execute` posts the call
/// to `/mcp`. A browser with neither, or a refusal, is ignored.
pub(crate) fn webmcp_script() -> &'static str {
    static S: OnceLock<String> = OnceLock::new();
    S.get_or_init(|| {
        // inside a <script>, so no `<` at all: JSON lets every one be written <
        let tools = Value::Array(list()).to_string().replace('<', "\\u003c");
        format!(
            "<script type=\"text/javascript\">(function(){{var c=document.modelContext||(navigator&&navigator.modelContext);if(!c||typeof c.registerTool!=='function')return;\
var A={{readOnlyHint:true,untrustedContentHint:true}};var T={tools};\
function call(n,a){{return fetch('/mcp',{{method:'POST',headers:{{'content-type':'application/json',accept:'application/json, text/event-stream'}},body:JSON.stringify({{jsonrpc:'2.0',id:1,method:'tools/call',params:{{name:n,arguments:a||{{}}}}}})}}).then(function(r){{return r.json()}}).then(function(j){{return j.result||{{content:[{{type:'text',text:JSON.stringify(j.error||j)}}],'isError':true}}}})}}\
function reg(t){{try{{Promise.resolve(c.registerTool(t)).catch(function(){{}})}}catch(e){{}}}}\
T.forEach(function(t){{reg({{name:t.name,title:t.title,description:t.description,inputSchema:t.inputSchema,annotations:A,execute:function(a){{return call(t.name,a)}}}})}});\
}})()</script>"
        )
    })
}

/// The MCP versions this answers in; an `initialize` asking for another gets the newest.
const VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// One JSON-RPC message to `/mcp`, answered by `call` for `tools/call`. `None` for a
/// notification (no `id`): the reply is 202 with no body.
pub(crate) fn answer(msg: &Value, call: &dyn Fn(&str, &Value) -> Result<String, String>) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let params = &msg["params"];
    let ok = |result: Value| json!({ "jsonrpc": "2.0", "id": id, "result": result });
    let fail = |code: i64, message: &str| json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } });
    Some(match msg["method"].as_str().unwrap_or("") {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or("");
            let version = VERSIONS.iter().find(|v| **v == asked).unwrap_or(&VERSIONS[0]);
            ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "cake", "title": "cake shop", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "The cake shop's screens as tools, read-only: every link a person can follow there, an agent can call here. cake_next has each pull request's next step.",
            }))
        }
        "ping" => ok(json!({})),
        "tools/list" => ok(json!({ "tools": list() })),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            if !TOOLS.iter().any(|t| t.name == name) {
                return Some(fail(-32602, &format!("no such tool: {name}; tools/list names them")));
            }
            let args = if params["arguments"].is_object() { params["arguments"].clone() } else { json!({}) };
            match call(name, &args) {
                Ok(text) => ok(json!({ "content": [{ "type": "text", "text": text }], "isError": false })),
                Err(why) => ok(json!({ "content": [{ "type": "text", "text": why }], "isError": true })),
            }
        }
        m => fail(-32601, &format!("no such method: {m}")),
    })
}

/// A screen as text, for an agent: what is in `<main>` (the whole page without one), scripts,
/// styles and drawings left out, a block or list item on its own line, and each link written
/// after its words as `(href)`, so it can be followed with `cake_open`.
pub(crate) fn page_text(html: &str) -> String {
    let main = html
        .split_once("<main")
        .and_then(|(_, rest)| rest.split_once('>'))
        .map(|(_, rest)| rest.split("</main>").next().unwrap_or(rest))
        .unwrap_or(html);
    let mut out = String::new();
    let mut links: Vec<Option<String>> = vec![];
    let mut rest = main;
    while let Some(at) = rest.find('<') {
        out += &rest[..at];
        let tag_end = rest[at..].find('>').map(|e| at + e + 1).unwrap_or(rest.len());
        let tag = &rest[at + 1..tag_end.saturating_sub(1).max(at + 1)];
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        let closing = tag.starts_with('/');
        rest = &rest[tag_end..];
        match name.as_str() {
            "script" | "style" | "svg" if !closing => {
                let close = format!("</{name}");
                rest = match rest.to_ascii_lowercase().find(&close) {
                    Some(e) => rest[e..].split_once('>').map(|(_, r)| r).unwrap_or(""),
                    None => "",
                };
            }
            "a" if !closing => {
                links.push(tag.split("href=\"").nth(1).and_then(|h| h.split('"').next()).map(str::to_string));
            }
            "a" => {
                if let Some(Some(href)) = links.pop() {
                    out += &format!(" ({href})");
                }
            }
            "p" | "li" | "br" | "div" | "h1" | "h2" | "h3" | "h4" | "section" | "header" | "ul" | "ol" | "nav" => {
                out.push('\n')
            }
            _ => {}
        }
    }
    out += rest;
    let text = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    text.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_reads_as_lines_with_each_link_after_its_words() {
        let html = "<html><head><style>p{}</style></head><body><nav>x</nav><main><h1>Cakes</h1><svg><text>no</text></svg>\
<p>One &amp; <a href=\"/c/o/r\">r<span class=\"vh\"> repo</span></a> here</p><script>var a='<p>'</script><ul><li>a</li><li>b</li></ul></main></body></html>";
        assert_eq!(page_text(html), "Cakes\nOne & r repo (/c/o/r) here\na\nb");
    }

    #[test]
    fn every_tool_reads_and_has_a_schema() {
        for t in TOOLS {
            assert!(t.description.starts_with("Read-only."), "{}", t.name);
            assert!(serde_json::from_str::<Value>(t.input).is_ok(), "{}", t.name);
        }
        let script = webmcp_script();
        assert!(!script[8..script.len() - 9].contains('<'), "a `<` inside the script");
        for t in TOOLS {
            assert!(script.contains(&format!("\"name\":\"{}\"", t.name)), "{}", t.name);
        }
    }

    #[test]
    fn a_notification_has_no_reply_and_an_unknown_method_is_an_error() {
        let call = |_: &str, _: &Value| Ok(String::new());
        assert_eq!(answer(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}), &call), None);
        let r = answer(&json!({"jsonrpc":"2.0","id":7,"method":"resources/list"}), &call).unwrap();
        assert_eq!(r["error"]["code"], -32601);
        assert_eq!(r["id"], 7);
        let r = answer(&json!({"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"2025-03-26"}}), &call).unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], "cake");
        let r = answer(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"cake_rm"}}), &call).unwrap();
        assert_eq!(r["error"]["code"], -32602);
    }
}
