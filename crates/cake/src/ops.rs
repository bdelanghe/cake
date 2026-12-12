//! cake's operations, declared once. Every surface an agent or a script reaches cake through is
//! rendered from [`OPS`], so no surface can offer a verb another one lacks:
//!
//! - the CLI: each op names the verb words it runs (`cake ops` prints the table; a test holds
//!   each one to the usage text and to `main`'s dispatch);
//! - `cake serve ui`'s `/api/`: an op with an [`Op::api`] route is listed there and answered
//!   there ([`api_index`], [`route`]);
//! - WebMCP: every screen registers one read-only tool per op with an `/api` route
//!   ([`WebMcpScript`]);
//! - `cake mcp` (mcp.rs): every op is a tool. An op with an `/api` route reads the shop the
//!   server was pointed at; the rest run the CLI verb.
//!
//! A write never runs from MCP or WebMCP. A write op ([`Effect::Write`]) is offered to MCP as its
//! dry run only, and answers with the line that would apply it, for Bobby's sign page or a land
//! run to send; WebMCP offers reads only, as the shop answers GET and HEAD only.

use serde_json::{Value, json};

/// The JSON type of one input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// a string, given as `--flag value`
    Str,
    /// a non-negative integer, given as `--flag N`
    Int,
    /// strings, each given as `--flag value`
    StrList,
    /// non-negative integers, each given as `--flag N`
    IntList,
}

/// One input of an op: its name in MCP and WebMCP, and how the CLI takes it.
#[derive(Debug)]
pub struct Param {
    pub name: &'static str,
    pub kind: Kind,
    /// the CLI flag the value follows (`--github-repo`); `None`: it is not a CLI flag (the
    /// directory the verb runs in, or a part of the `/api` route)
    pub flag: Option<&'static str>,
    pub required: bool,
    pub about: &'static str,
}

/// What an op does to the world.
#[derive(Debug)]
pub enum Effect {
    /// reads only
    Read,
    /// changes something: MCP runs it with `dry` added; the line that applies it adds `apply`
    /// instead. Neither ever carries the other's words.
    Write {
        dry: &'static [&'static str],
        apply: &'static [&'static str],
    },
}

/// One operation of cake.
#[derive(Debug)]
pub struct Op {
    /// the tool name in MCP and WebMCP
    pub name: &'static str,
    pub title: &'static str,
    /// one sentence; the surfaces add `Read-only.` or the dry-run note, and the command
    pub about: &'static str,
    pub effect: Effect,
    /// the CLI verb words (`["gh", "read"]`)
    pub verb: &'static [&'static str],
    /// fixed CLI arguments after the verb words (`--json`, `--for background`)
    pub fixed: &'static [&'static str],
    pub params: &'static [Param],
    /// the `/api` route that serves the same data, `{name}` standing for a param
    pub api: Option<&'static str>,
    /// exit statuses that are an answer, not a failure (`cake budget`: 1 is "wait")
    pub ok_exit: &'static [i32],
}

/// The checkout a verb runs in: not a flag, the directory MCP starts the verb in.
const DIR: Param = Param {
    name: "dir",
    kind: Kind::Str,
    flag: None,
    required: true,
    about: "the absolute path of the wip's checkout to run in",
};

const GITHUB_REPO: Param = Param {
    name: "github_repo",
    kind: Kind::Str,
    flag: Some("--github-repo"),
    required: true,
    about: "the GitHub repository, owner/name",
};

/// The table. Reads first, in the order the shop shows them; then the writes MCP offers as dry runs.
pub const OPS: &[Op] = &[
    Op {
        name: "cake_shop",
        title: "Cakes in the shop",
        about: "Every cake in the shop, by baker, with its slices. Optional baker narrows it to one owner.",
        effect: Effect::Read,
        verb: &["shop"],
        fixed: &["--json"],
        params: &[Param {
            name: "baker",
            kind: Kind::Str,
            flag: Some("--owner"),
            required: false,
            about: "one baker (a GitHub owner)",
        }],
        api: Some("/api/shop"),
        ok_exit: &[0],
    },
    Op {
        name: "cake_show",
        title: "One cake",
        about: "One cake and its slices, n being the target number from cake_shop.",
        effect: Effect::Read,
        verb: &["show"],
        fixed: &["--json"],
        params: &[Param {
            name: "n",
            kind: Kind::Int,
            flag: None,
            required: true,
            about: "the target number, from cake_shop",
        }],
        api: Some("/api/t/{n}"),
        ok_exit: &[0],
    },
    Op {
        name: "cake_attention",
        title: "What needs attention",
        about: "What needs him, most urgent first.",
        effect: Effect::Read,
        verb: &["show"],
        fixed: &["--foryou", "--json"],
        params: &[],
        api: Some("/api/attention"),
        ok_exit: &[0],
    },
    Op {
        name: "cake_pipeline",
        title: "The pipeline",
        about: "Each slice and its pull request as one record, the schema Changeling reads: key, id, head, stage, next, why, owner. The shop numbers each revision; since returns only the records revised after that seq.",
        effect: Effect::Read,
        verb: &["show"],
        fixed: &["--pipeline", "--json"],
        params: &[
            Param {
                name: "github_repo",
                kind: Kind::Str,
                flag: Some("--github-repo"),
                required: false,
                about: "one repository, owner/name",
            },
            Param {
                name: "since",
                kind: Kind::Str,
                flag: None,
                required: false,
                about: "the seq last read, in digits: only records revised after it (the shop's numbering)",
            },
        ],
        api: Some("/api/pipeline"),
        ok_exit: &[0],
    },
    Op {
        name: "cake_status",
        title: "Where each slice's pull request stands",
        about: "Per slice of the checkout's plan: its pull request, state, draft, mergeability, every check and the review decision.",
        effect: Effect::Read,
        verb: &["status"],
        fixed: &["--json"],
        params: &[DIR, GITHUB_REPO],
        api: None,
        ok_exit: &[0],
    },
    Op {
        name: "cake_budget",
        title: "GitHub budget left",
        about: "What is left of GitHub's hourly REST and GraphQL limits, and whether a background job may spend it (exit 1 is wait, an answer).",
        effect: Effect::Read,
        verb: &["budget"],
        fixed: &["--for", "background", "--json"],
        params: &[],
        api: None,
        ok_exit: &[0, 1],
    },
    Op {
        name: "cake_where",
        title: "Where a checkout stands",
        about: "For a checkout: its top directory, repository, branch, whether a targets file serves it, where its plan is, and the next command.",
        effect: Effect::Read,
        verb: &["where"],
        fixed: &["--json"],
        params: &[Param {
            name: "dir",
            kind: Kind::Str,
            flag: Some("--repo"),
            required: true,
            about: "the absolute path of a checkout",
        }],
        api: None,
        ok_exit: &[0],
    },
    Op {
        name: "cake_runs",
        title: "Land runs",
        about: "The run records land --queue and --prs wrote, one line per run, newest first.",
        effect: Effect::Read,
        verb: &["runs"],
        fixed: &[],
        params: &[],
        api: None,
        ok_exit: &[0],
    },
    Op {
        name: "cake_gh_read",
        title: "Pull requests in one query",
        about: "Many pull requests of one repository in one budgeted GraphQL query: state, merged, draft, review decision, checks. Give pr numbers, head branches or both.",
        effect: Effect::Read,
        verb: &["gh", "read"],
        fixed: &["--for", "background", "--json"],
        params: &[
            GITHUB_REPO,
            Param {
                name: "pr",
                kind: Kind::IntList,
                flag: Some("--pr"),
                required: false,
                about: "pull request numbers",
            },
            Param {
                name: "head",
                kind: Kind::StrList,
                flag: Some("--head"),
                required: false,
                about: "head branch names",
            },
        ],
        api: None,
        ok_exit: &[0],
    },
    Op {
        name: "cake_serve_pr",
        title: "Serve the slices as pull requests (dry run)",
        about: "What serving the checkout's plan would send: one pull request per slice, with the plan sha256 an approval names.",
        effect: Effect::Write {
            dry: &["--dry-run"],
            apply: &["--github", "gh"],
        },
        verb: &["serve", "pr"],
        fixed: &[],
        params: &[DIR, GITHUB_REPO],
        api: None,
        ok_exit: &[0],
    },
    Op {
        name: "cake_land",
        title: "Land the ready run (dry run)",
        about: "Which of the checkout's slices would land: the longest ready run (pinned, ready, checks green), bottom first.",
        effect: Effect::Write {
            dry: &[],
            apply: &["--apply"],
        },
        verb: &["land"],
        fixed: &["--github", "gh"],
        params: &[DIR, GITHUB_REPO],
        api: None,
        ok_exit: &[0],
    },
    Op {
        name: "cake_stand",
        title: "Stand the wip (dry run)",
        about: "What moving the checkout's wip onto its stand would do.",
        effect: Effect::Write {
            dry: &[],
            apply: &["--apply"],
        },
        verb: &["stand"],
        fixed: &[],
        params: &[
            Param {
                name: "dir",
                kind: Kind::Str,
                flag: Some("--repo"),
                required: true,
                about: "the absolute path of the wip's checkout",
            },
            Param {
                name: "onto",
                kind: Kind::Str,
                flag: Some("--onto"),
                required: false,
                about: "the ref to stand on (default the plan's base at the remote)",
            },
        ],
        api: None,
        ok_exit: &[0],
    },
    Op {
        name: "cake_signed_orders",
        title: "Signed orders (dry run)",
        about: "The one `cake serve` order per target that a signature would cause, with what it does; queueing it for Bobby's signature is the apply line.",
        effect: Effect::Write {
            dry: &[],
            apply: &["--queue"],
        },
        verb: &["signed-orders"],
        fixed: &["--plan-order"],
        params: &[
            Param {
                name: "targets",
                kind: Kind::Str,
                flag: Some("--targets"),
                required: true,
                about: "the absolute path of the targets file",
            },
            Param {
                name: "repo",
                kind: Kind::Str,
                flag: Some("--repo"),
                required: false,
                about: "one repository of it, owner/name",
            },
        ],
        api: None,
        ok_exit: &[0],
    },
];

/// The op named `name`.
pub fn op(name: &str) -> Option<&'static Op> {
    OPS.iter().find(|o| o.name == name)
}

impl Op {
    pub fn is_read(&self) -> bool {
        matches!(self.effect, Effect::Read)
    }

    /// The command line, as text: `cake <verb> <fixed> <flags>`, placeholders for the params.
    pub fn cli_line(&self) -> String {
        let mut w: Vec<String> = vec!["cake".into()];
        w.extend(self.verb.iter().map(|s| s.to_string()));
        w.extend(self.fixed.iter().map(|s| s.to_string()));
        for p in self.params {
            let Some(f) = p.flag else { continue };
            let v = format!("{f} <{}>", p.name);
            w.push(if p.required { v } else { format!("[{v}]") });
        }
        if let Effect::Write { dry, .. } = &self.effect {
            w.extend(dry.iter().map(|s| s.to_string()));
        }
        w.join(" ")
    }

    /// The sentence every surface shows: what it reads or would do, and the command.
    pub fn description(&self) -> String {
        match &self.effect {
            Effect::Read => format!("Read-only. {} Same data as `{}`.", self.about, self.cli_line()),
            Effect::Write { .. } => format!(
                "Dry run only: changes nothing. {} Answers with the command that would apply it, for Bobby's sign page or a land run; it is never run from here. Same as `{}`.",
                self.about,
                self.cli_line()
            ),
        }
    }

    /// The JSON Schema of the op's input.
    pub fn input_schema(&self) -> Value {
        let mut props = serde_json::Map::new();
        let mut required = Vec::new();
        for p in self.params {
            let t = match p.kind {
                Kind::Str => json!({"type": "string", "minLength": 1, "description": p.about}),
                Kind::Int => json!({"type": "integer", "minimum": 0, "description": p.about}),
                Kind::StrList => json!({"type": "array", "items": {"type": "string", "minLength": 1}, "description": p.about}),
                Kind::IntList => json!({"type": "array", "items": {"type": "integer", "minimum": 0}, "description": p.about}),
            };
            props.insert(p.name.into(), t);
            if p.required {
                required.push(p.name);
            }
        }
        let mut s = json!({"type": "object", "properties": props, "additionalProperties": false});
        if !required.is_empty() {
            s["required"] = json!(required);
        }
        s
    }

    /// The `/api` route as `/api/` lists it: `{n}` written `<n>`.
    pub fn api_display(&self) -> Option<String> {
        self.api.map(|r| r.replace('{', "<").replace('}', ">"))
    }

    /// The op as `cake ops --json` prints it.
    pub fn to_json(&self) -> Value {
        let (effect, apply) = match &self.effect {
            Effect::Read => ("read", Value::Null),
            Effect::Write { apply, .. } => ("write", json!(apply)),
        };
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description(),
            "effect": effect,
            "cli": self.cli_line(),
            "apply_adds": apply,
            "api": self.api_display(),
            "input_schema": self.input_schema(),
        })
    }
}

/// The values an MCP call gave, checked against the op's params.
pub struct Input<'a> {
    pub dir: Option<String>,
    /// CLI arguments in param order
    pub argv: Vec<String>,
    /// the param values by name, for the `/api` route
    pub by_name: Vec<(&'a str, String)>,
}

/// Check `args` against `op`'s params: every required one there, none unknown, the right types,
/// and no value that the CLI could read as a flag of its own.
pub fn input<'a>(op: &'a Op, args: &Value) -> Result<Input<'a>, String> {
    let empty = serde_json::Map::new();
    let obj = match args {
        Value::Null => &empty,
        Value::Object(m) => m,
        _ => return Err("arguments must be an object".into()),
    };
    if let Some(k) = obj.keys().find(|k| !op.params.iter().any(|p| p.name == *k)) {
        return Err(format!("{} takes no argument {k:?}", op.name));
    }
    let text = |p: &Param, v: &Value| -> Result<String, String> {
        let s = match (p.kind, v) {
            (Kind::Str | Kind::StrList, Value::String(s)) => s.clone(),
            (Kind::Int | Kind::IntList, Value::Number(n)) if n.as_u64().is_some() => n.to_string(),
            _ => return Err(format!("{}: {} has the wrong type", op.name, p.name)),
        };
        if s.is_empty() || s.starts_with('-') || s.contains('\0') || s.contains('\n') {
            return Err(format!("{}: {} must not be empty, start with '-', or hold a newline", op.name, p.name));
        }
        Ok(s)
    };
    let mut out = Input { dir: None, argv: Vec::new(), by_name: Vec::new() };
    for p in op.params {
        let Some(v) = obj.get(p.name).filter(|v| !v.is_null()) else {
            if p.required {
                return Err(format!("{} needs {}", op.name, p.name));
            }
            continue;
        };
        let vals: Vec<String> = match p.kind {
            Kind::StrList | Kind::IntList => v
                .as_array()
                .ok_or_else(|| format!("{}: {} must be an array", op.name, p.name))?
                .iter()
                .map(|x| text(p, x))
                .collect::<Result<_, _>>()?,
            Kind::Str | Kind::Int => vec![text(p, v)?],
        };
        for s in vals {
            if p.name == "dir" {
                if !std::path::Path::new(&s).is_absolute() {
                    return Err(format!("{}: dir must be an absolute path", op.name));
                }
                out.dir = Some(s.clone());
            }
            if let Some(f) = p.flag {
                out.argv.push(f.into());
                out.argv.push(s.clone());
            }
            out.by_name.push((p.name, s));
        }
    }
    Ok(out)
}

/// The argv (after `cake`) MCP runs for `op`: the verb, its fixed words, the given flags, and for
/// a write its dry-run words. Never the apply words.
pub fn run_argv(op: &Op, given: &[String]) -> Vec<String> {
    let mut a: Vec<String> = op.verb.iter().chain(op.fixed).map(|s| s.to_string()).collect();
    a.extend(given.iter().cloned());
    if let Effect::Write { dry, .. } = &op.effect {
        a.extend(dry.iter().map(|s| s.to_string()));
    }
    a
}

/// The line that would apply a write op, to hand to Bobby's sign page or a land run: run in
/// `dir` (when the op runs in a checkout), its dry-run words replaced by its apply words.
pub fn apply_line(op: &Op, given: &[String], dir: Option<&str>) -> Option<String> {
    let Effect::Write { apply, .. } = &op.effect else {
        return None;
    };
    let mut a: Vec<String> = vec!["cake".into()];
    a.extend(op.verb.iter().chain(op.fixed).map(|s| s.to_string()));
    a.extend(given.iter().cloned());
    a.extend(apply.iter().map(|s| s.to_string()));
    let line = a.iter().map(|w| shell_word(w)).collect::<Vec<_>>().join(" ");
    // a dir that is also the --repo flag needs no cd
    Some(match dir.filter(|d| !given.iter().any(|g| g == d)) {
        Some(d) => format!("cd {} && {line}", shell_word(d)),
        None => line,
    })
}

/// `w`, quoted for a POSIX shell when it needs it.
fn shell_word(w: &str) -> String {
    if !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:@=,+".contains(c)) {
        w.to_string()
    } else {
        format!("'{}'", w.replace('\'', "'\\''"))
    }
}

/// The `/api` path for an op with a route, its `{name}` parts filled and the other given params
/// as the query.
pub fn api_path(op: &Op, by_name: &[(&str, String)]) -> Option<String> {
    let mut path = op.api?.to_string();
    let mut query = Vec::new();
    for (k, v) in by_name {
        let hole = format!("{{{k}}}");
        if path.contains(&hole) {
            path = path.replace(&hole, &encode(v));
        } else {
            query.push(format!("{k}={}", encode(v)));
        }
    }
    if !query.is_empty() {
        path = format!("{path}?{}", query.join("&"));
    }
    Some(path)
}

/// Percent-encode everything but the unreserved characters.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `GET /api/`: the routes, each with its tool and the command that prints the same thing.
pub fn api_index() -> Value {
    let mut endpoints = vec![json!({"path": "/api/", "what": "this list", "cli": null, "tool": null})];
    for o in OPS {
        if let Some(path) = o.api_display() {
            endpoints.push(json!({"path": path, "what": o.about, "cli": o.cli_line(), "tool": o.name}));
        }
    }
    endpoints.push(json!({"path": "/events", "what": "server-sent events: the /api/shop body on connect, then again only when it changes", "cli": null, "tool": null}));
    json!({ "endpoints": endpoints })
}

/// The op whose `/api` route `path` is, and the values of its `{name}` parts.
pub fn route(path: &str) -> Option<(&'static Op, Vec<(&'static str, String)>)> {
    let want: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    'ops: for o in OPS {
        let Some(r) = o.api else { continue };
        let have: Vec<&str> = r.split('/').collect();
        if have.len() != want.len() {
            continue;
        }
        let mut caps = Vec::new();
        for (h, w) in have.iter().zip(&want) {
            match h.strip_prefix('{').and_then(|h| h.strip_suffix('}')) {
                Some(name) if !w.is_empty() => {
                    let Some(p) = o.params.iter().find(|p| p.name == name) else { continue 'ops };
                    caps.push((p.name, w.to_string()));
                }
                Some(_) => continue 'ops,
                None if h == w => {}
                None => continue 'ops,
            }
        }
        return Some((o, caps));
    }
    None
}

/// The WebMCP tools every screen registers: one per op with an `/api` route, each fetching that
/// route. `document.modelContext` first, `navigator.modelContext` after it; a browser with
/// neither, or a refusal, is ignored. No tool writes anything: the shop answers GET and HEAD only.
/// Written into a page as `{WEBMCP_SCRIPT}`, a [`WebMcpScript`].
#[derive(Clone, Copy)]
pub struct WebMcpScript;

impl std::fmt::Display for WebMcpScript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&webmcp_script())
    }
}

/// The `<script>` of [`WebMcpScript`].
pub fn webmcp_script() -> String {
    let tools: Vec<Value> = OPS
        .iter()
        .filter(|o| o.is_read())
        .filter_map(|o| {
            Some(json!({
                "name": o.name,
                "title": o.title,
                "description": o.description(),
                "inputSchema": o.input_schema(),
                "route": o.api?,
                "keys": o.params.iter().map(|p| p.name).collect::<Vec<_>>(),
            }))
        })
        .collect();
    // JSON is a JS literal; `<` escaped so no text in it can close the script
    let data = Value::Array(tools).to_string().replace('<', "\\u003c");
    format!(
        "<script type=\"text/javascript\">(function(){{var c=document.modelContext||(navigator&&navigator.modelContext);if(!c||typeof c.registerTool!=='function')return;\
var A={{readOnlyHint:true,untrustedContentHint:true}};\
function get(u){{return fetch(u,{{headers:{{accept:'application/json'}}}}).then(function(r){{return r.text()}}).then(function(t){{return{{content:[{{type:'text',text:t}}]}}}})}}\
function path(t,a){{a=a||{{}};var q=[];var u=t.route;t.keys.forEach(function(k){{var v=a[k];if(v===undefined||v===null||v==='')return;v=encodeURIComponent(String(v));if(u.indexOf('{{'+k+'}}')>=0)u=u.replace('{{'+k+'}}',v);else q.push(k+'='+v)}});return u+(q.length?'?'+q.join('&'):'')}}\
function reg(t){{try{{Promise.resolve(c.registerTool({{name:t.name,title:t.title,description:t.description,inputSchema:t.inputSchema,annotations:A,execute:function(a){{return get(path(t,a))}}}})).catch(function(){{}})}}catch(e){{}}}}\
{data}.forEach(reg);\
}})()</script>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_every_read_says_so() {
        let mut seen = std::collections::HashSet::new();
        for o in OPS {
            assert!(seen.insert(o.name), "{} twice", o.name);
            assert!(o.name.starts_with("cake_"), "{}", o.name);
            if o.is_read() {
                assert!(o.description().starts_with("Read-only."), "{}", o.name);
            } else {
                assert!(o.api.is_none(), "{}: a write has no /api route (the shop answers GET only)", o.name);
            }
        }
    }

    #[test]
    fn a_write_runs_its_dry_run_and_its_apply_line_never_runs() {
        for o in OPS {
            let Effect::Write { dry, apply } = &o.effect else { continue };
            assert!(!apply.is_empty(), "{}: a write must say what applies it", o.name);
            let given = vec!["--github-repo".to_string(), "o/r".to_string()];
            let argv = run_argv(o, &given);
            for w in *apply {
                // `gh` alone is a value; the flags are what apply
                if w.starts_with("--") {
                    assert!(!argv.iter().any(|a| a == w), "{}: MCP's argv {argv:?} carries {w}", o.name);
                }
            }
            for w in *dry {
                assert!(argv.iter().any(|a| a == w), "{}: MCP's argv {argv:?} lacks {w}", o.name);
            }
            let line = apply_line(o, &given, Some("/w")).unwrap();
            for w in *apply {
                assert!(line.contains(w), "{}: {line}", o.name);
            }
            for w in *dry {
                assert!(!line.contains(w), "{}: {line}", o.name);
            }
        }
    }

    #[test]
    fn an_input_cannot_smuggle_a_flag() {
        let land = op("cake_land").unwrap();
        for bad in ["--apply", "-x", ""] {
            assert!(input(land, &json!({"dir": "/w", "github_repo": bad})).is_err(), "{bad:?}");
        }
        assert!(input(land, &json!({"dir": "/w", "github_repo": "o/r", "apply": true})).is_err());
        assert!(input(land, &json!({"dir": "relative", "github_repo": "o/r"})).is_err());
        let ok = input(land, &json!({"dir": "/w", "github_repo": "o/r"})).unwrap();
        assert_eq!(ok.argv, ["--github-repo", "o/r"]);
        assert_eq!(ok.dir.as_deref(), Some("/w"));
    }

    #[test]
    fn routes_round_trip() {
        for o in OPS.iter().filter(|o| o.api.is_some()) {
            let given: Vec<(&str, String)> = o
                .params
                .iter()
                .filter(|p| p.kind == Kind::Int)
                .map(|p| (p.name, "3".to_string()))
                .collect();
            let p = api_path(o, &given).unwrap();
            let (back, caps) = route(&p).unwrap_or_else(|| panic!("{p} routes nowhere"));
            assert_eq!(back.name, o.name);
            assert_eq!(caps, given);
        }
        assert!(route("/api/nothing").is_none());
        assert!(route("/api/t/").is_none());
        let shop = op("cake_shop").unwrap();
        assert_eq!(api_path(shop, &[("baker", "a b".into())]).unwrap(), "/api/shop?baker=a%20b");
    }

    #[test]
    fn the_script_cannot_be_closed_by_its_data() {
        let s = webmcp_script();
        assert_eq!(s.matches("</script>").count(), 1);
        assert!(s.ends_with("</script>"));
    }
}
