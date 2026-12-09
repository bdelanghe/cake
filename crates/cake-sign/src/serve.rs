//! The passkey sign page: `cake serve sign`.
//!
//! A loopback HTTP server meant to sit behind the tailnet proxy on the origin Bobby's passkeys are
//! registered for, mounted at `/cake-sign` (it answers with or without that prefix). One request,
//! one page: it shows the exact text, asks the passkey for an assertion over it, verifies the
//! assertion with the same code `cake land` uses, and stores it for the landing to pick up.
//!
//! The page grants nothing by itself. The header checks (the configured host, Bobby's tailnet
//! login, the page's own origin on a POST) keep strangers and other sites out; the guarantee is
//! the passkey assertion, which `cake land` verifies again before it sends anything.

use crate::{
    CHALLENGE_MAX_AGE, Config, PasskeyProof, challenge, now, read_proof, read_request, valid_id,
    verify_passkey, write_proof,
};
use anyhow::Result;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64U;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;

const MAX_HEAD: u64 = 16 * 1024;
const MAX_BODY: usize = 16 * 1024;
/// where the proxy mounts the page
pub const MOUNT: &str = "/cake-sign";

pub struct Gate {
    pub state: PathBuf,
    pub root: String,
    pub cfg: Config,
    /// the tailnet login that may open the page (the proxy's `Tailscale-User-Login` header)
    pub login: String,
}

pub struct Req {
    pub method: String,
    pub path: String,
    /// lowercased names
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Req {
    fn header(&self, name: &str) -> &str {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    }
}

pub struct Resp {
    pub status: &'static str,
    pub content_type: &'static str,
    pub body: String,
}

fn text(status: &'static str, body: &str) -> Resp {
    Resp {
        status,
        content_type: "text/plain; charset=utf-8",
        body: body.into(),
    }
}

fn js(status: &'static str, v: Value) -> Resp {
    Resp {
        status,
        content_type: "application/json",
        body: v.to_string(),
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

impl Gate {
    /// The answer to one request. Pure: the tests call it with no socket.
    pub fn respond(&self, r: &Req) -> Resp {
        let path = r.path.split(['?', '#']).next().unwrap_or("/");
        let path = path
            .strip_prefix(MOUNT)
            .filter(|p| p.is_empty() || p.starts_with('/'))
            .unwrap_or(path);
        if path == "/healthz" {
            return js("200 OK", json!({ "ok": true }));
        }
        let Some(rp) = &self.cfg.rp else {
            return text("503 Service Unavailable", "no sign page origin is configured");
        };
        let host = r.header("host");
        if !host.eq_ignore_ascii_case(&rp.rp_id) || r.header("tailscale-user-login") != self.login {
            return text("403 Forbidden", "This page opens only for Bobby, over the tailnet.");
        }
        let (kind, id) = if let Some(id) = path.strip_prefix("/v1/challenge/") {
            ("challenge", id)
        } else if let Some(id) = path.strip_prefix("/v1/assertion/") {
            ("assertion", id)
        } else {
            ("page", path.trim_start_matches('/'))
        };
        if !valid_id(id) {
            return text("404 Not Found", "There is no such signing request.");
        }
        let Some(req) = read_request(&self.state, id) else {
            return text("404 Not Found", "There is no such signing request.");
        };
        // a landing that bypasses branch rules is signed with Touch ID at the machine, never here
        if req.statement.bypass {
            return text(
                "403 Forbidden",
                "This landing bypasses branch rules. A passkey cannot approve it: it is signed with Touch ID at the Mac only.",
            );
        }
        let signed = read_proof(&self.state, id).is_some();
        let pk = match self.cfg.passkeys(&self.root) {
            Ok(pk) => pk,
            Err(e) => return text("503 Service Unavailable", &e.to_string()),
        };
        match (r.method.as_str(), kind) {
            ("GET" | "HEAD", "page") => Resp {
                status: "200 OK",
                content_type: "text/html; charset=utf-8",
                body: page(&req.text, id, signed),
            },
            ("GET", "challenge") => {
                let iat = now();
                js(
                    "200 OK",
                    json!({
                        "text": req.text,
                        "iat": iat,
                        "challenge": B64U.encode(challenge(&req.text, iat)),
                        "rpId": rp.rp_id,
                        "credentials": pk.keys.iter().map(|(id, _)| id).collect::<Vec<_>>(),
                    }),
                )
            }
            ("POST", "assertion") => {
                if r.header("origin") != rp.origin {
                    return js("403 Forbidden", json!({ "ok": false, "reason": "wrong origin" }));
                }
                let Ok(p) = serde_json::from_slice::<PasskeyProof>(&r.body) else {
                    return js("400 Bad Request", json!({ "ok": false, "reason": "the body is not a passkey assertion" }));
                };
                match verify_passkey(&pk, &req.text, &p, now(), CHALLENGE_MAX_AGE)
                    .and_then(|proof| write_proof(&self.state, id, &p).map(|()| proof))
                {
                    Ok(proof) => {
                        eprintln!("cake serve sign: {} signed ({})", req.text, proof.reference);
                        js("200 OK", json!({ "ok": true, "reference": proof.reference }))
                    }
                    Err(e) => {
                        eprintln!("cake serve sign: {} refused: {e:#}", req.text);
                        js("403 Forbidden", json!({ "ok": false, "reason": e.to_string() }))
                    }
                }
            }
            _ => text("405 Method Not Allowed", "Not allowed."),
        }
    }

    fn handle(&self, s: TcpStream) -> Result<()> {
        let mut r = BufReader::new(s.try_clone()?.take(MAX_HEAD + MAX_BODY as u64));
        let mut line = String::new();
        r.read_line(&mut line)?;
        let mut it = line.split_whitespace();
        let (method, path) = (it.next().unwrap_or("").to_string(), it.next().unwrap_or("/").to_string());
        let mut headers = Vec::new();
        loop {
            let mut h = String::new();
            if r.read_line(&mut h)? == 0 || h.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
        }
        let len = headers
            .iter()
            .find(|(k, _)| k == "content-length")
            .and_then(|(_, v)| v.parse::<usize>().ok())
            .unwrap_or(0);
        let mut s = s;
        let resp = if len > MAX_BODY {
            text("413 Content Too Large", "Too large.")
        } else {
            let mut body = vec![0u8; len];
            r.read_exact(&mut body)?;
            self.respond(&Req {
                method: method.clone(),
                path,
                headers,
                body,
            })
        };
        write!(
            s,
            "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            resp.status,
            resp.content_type,
            resp.body.len()
        )?;
        if method != "HEAD" {
            s.write_all(resp.body.as_bytes())?;
        }
        Ok(())
    }

    /// One thread per connection; a request that stalls is dropped after five seconds.
    pub fn serve(self: Arc<Self>, l: TcpListener) -> Result<()> {
        for conn in l.incoming() {
            let Ok(c) = conn else { continue };
            let _ = c.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let _ = c.set_write_timeout(Some(std::time::Duration::from_secs(5)));
            let me = Arc::clone(&self);
            std::thread::spawn(move || {
                let _ = me.handle(c);
            });
        }
        Ok(())
    }
}

/// The page: the text, one button, one live status line. Plain HTML that a screen reader reads
/// top to bottom; the script only talks to this page's own two endpoints.
fn page(text: &str, id: &str, signed: bool) -> String {
    let (text, state) = (
        esc(text),
        if signed {
            "Already signed. cake lands it; there is nothing more to do here."
        } else {
            "Not signed yet."
        },
    );
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Sign a cake landing</title>
<style>
:root {{ color-scheme: light dark; }}
body {{ font: 1.1rem/1.5 system-ui, sans-serif; max-width: 40rem; margin: 2rem auto; padding: 0 1rem; }}
#text {{ font-family: ui-monospace, monospace; overflow-wrap: anywhere; padding: 1rem; border: 2px solid; border-radius: .5rem; }}
button {{ font: inherit; font-weight: 600; padding: .8rem 1.2rem; margin: 1rem 0; border-radius: .5rem; }}
</style></head><body>
<main>
<h1>Sign a cake landing</h1>
<p>cake will send exactly this merge, and only if you sign it:</p>
<p id="text">{text}</p>
<button id="sign" type="button"{disabled}>Sign with passkey</button>
<p id="status" role="status" aria-live="polite">{state}</p>
</main>
<script>
const id = "{id}";
const here = location.pathname.replace(/\/[^\/]*$/, "/");
const enc = (b) => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
const dec = (s) => Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
const status = document.getElementById("status"), button = document.getElementById("sign");
button.addEventListener("click", async () => {{
  button.disabled = true;
  status.textContent = "Asking your passkey.";
  try {{
    const c = await (await fetch(here + "v1/challenge/" + id)).json();
    if (c.text !== document.getElementById("text").textContent) throw new Error("the request changed; reload the page");
    const a = await navigator.credentials.get({{ publicKey: {{
      challenge: dec(c.challenge), rpId: c.rpId, userVerification: "required",
      allowCredentials: c.credentials.map((x) => ({{ type: "public-key", id: dec(x) }})),
    }} }});
    const r = await (await fetch(here + "v1/assertion/" + id, {{
      method: "POST", headers: {{ "content-type": "application/json" }},
      body: JSON.stringify({{ iat: c.iat, assertion: {{
        id: enc(a.rawId), ad: enc(a.response.authenticatorData), cd: enc(a.response.clientDataJSON), s: enc(a.response.signature),
      }} }}),
    }})).json();
    if (!r.ok) throw new Error(r.reason);
    status.textContent = "Signed. cake lands it now; there is nothing more to do here.";
  }} catch (e) {{
    status.textContent = "Not signed: " + (e && e.message ? e.message : e) + ". Nothing was sent.";
    button.disabled = false;
  }}
}});
</script>
</body></html>
"#,
        disabled = if signed { " disabled" } else { "" },
    )
}

/// Refuse a listen address that is not loopback: the page is only ever reached through the proxy.
pub fn check_loopback(listen: &str) -> Result<()> {
    use std::net::ToSocketAddrs;
    for a in listen.to_socket_addrs()? {
        anyhow::ensure!(a.ip().is_loopback(), "cake serve sign listens on loopback only, not {a}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Rp, Statement, testkey, write_request};

    const ROOT: [u8; 32] = [7; 32];
    const PASS: [u8; 32] = [11; 32];
    const HEAD: &str = "74690c01725c883ac694a767833d33aa53f230d4";

    fn gate(dir: &std::path::Path) -> (Gate, Statement, Rp) {
        let rp = Rp::of_origin("https://sign.example.test").unwrap();
        let creds = dir.join("creds.json");
        let c = testkey::credential(&ROOT, &PASS, &rp, "cred-1");
        let grant = dir.join("grant.json");
        crate::write_grant(&grant, &testkey::grant(&ROOT, &rp, std::slice::from_ref(&c), 1, now() - 10, 90)).unwrap();
        std::fs::write(&creds, json!({ "credentials": [c] }).to_string()).unwrap();
        let st = Statement::new("empathic/toolpath", 360, HEAD, "squash", "main", false).unwrap();
        write_request(dir, &st, now()).unwrap();
        let g = Gate {
            state: dir.into(),
            root: testkey::spki(&ROOT),
            cfg: Config {
                signer: None,
                rp: Some(rp.clone()),
                credentials: creds,
                url: None,
                grant,
            },
            login: "bobby@example".into(),
        };
        (g, st, rp)
    }

    fn req(method: &str, path: &str, login: &str, body: &[u8]) -> Req {
        Req {
            method: method.into(),
            path: path.into(),
            headers: vec![
                ("host".into(), "sign.example.test".into()),
                ("tailscale-user-login".into(), login.into()),
                ("origin".into(), "https://sign.example.test".into()),
            ],
            body: body.into(),
        }
    }

    #[test]
    fn the_page_shows_the_exact_text_to_bobby_only() {
        let d = tempfile::tempdir().unwrap();
        let (g, st, _) = gate(d.path());
        let r = g.respond(&req("GET", &format!("/cake-sign/{}", st.id()), "bobby@example", b""));
        assert_eq!(r.status, "200 OK");
        assert!(r.body.contains(&st.text()), "{}", r.body);
        // the proxy strips the mount: the bare path is the same page
        assert_eq!(g.respond(&req("GET", &format!("/{}", st.id()), "bobby@example", b"")).status, "200 OK");
        assert_eq!(g.respond(&req("GET", &format!("/{}", st.id()), "someone@example", b"")).status, "403 Forbidden");
        assert_eq!(g.respond(&req("GET", &format!("/{}", st.id()), "", b"")).status, "403 Forbidden");
        assert_eq!(g.respond(&req("GET", "/0000000000000000", "bobby@example", b"")).status, "404 Not Found");
        assert_eq!(g.respond(&req("GET", "/healthz", "", b"")).status, "200 OK");
    }

    #[test]
    fn a_request_that_bypasses_branch_rules_is_not_signable_here() {
        let d = tempfile::tempdir().unwrap();
        let (g, _, _) = gate(d.path());
        let st = Statement::new("empathic/toolpath", 360, HEAD, "squash", "main", true).unwrap();
        write_request(d.path(), &st, now()).unwrap();
        for (m, p) in [("GET", ""), ("GET", "v1/challenge/"), ("POST", "v1/assertion/")] {
            let r = g.respond(&req(m, &format!("/{p}{}", st.id()), "bobby@example", b"{}"));
            assert_eq!(r.status, "403 Forbidden", "{m} {p}");
            assert!(r.body.contains("Touch ID"), "{}", r.body);
        }
        assert!(read_proof(d.path(), &st.id()).is_none());
    }

    #[test]
    fn a_passkey_assertion_is_stored_and_anything_else_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let (g, st, rp) = gate(d.path());
        let c = g.respond(&req("GET", &format!("/v1/challenge/{}", st.id()), "bobby@example", b""));
        let c: Value = serde_json::from_str(&c.body).unwrap();
        let iat = c["iat"].as_u64().unwrap();
        assert_eq!(c["challenge"], B64U.encode(challenge(&st.text(), iat)));
        assert_eq!(c["credentials"], json!(["cred-1"]));
        let post = |a: crate::Assertion| {
            let body = json!({ "iat": iat, "assertion": a }).to_string();
            g.respond(&req("POST", &format!("/v1/assertion/{}", st.id()), "bobby@example", body.as_bytes()))
        };
        // an agent's own key, then no user verification: refused, nothing stored
        let agent = testkey::assertion(&[9; 32], &rp, "cred-1", &challenge(&st.text(), iat), 5);
        assert_eq!(post(agent).status, "403 Forbidden");
        let unverified = testkey::assertion(&PASS, &rp, "cred-1", &challenge(&st.text(), iat), 1);
        assert_eq!(post(unverified).status, "403 Forbidden");
        assert!(read_proof(d.path(), &st.id()).is_none());
        // from another site's page
        let good = testkey::assertion(&PASS, &rp, "cred-1", &challenge(&st.text(), iat), 5);
        let mut cross = req("POST", &format!("/v1/assertion/{}", st.id()), "bobby@example", json!({ "iat": iat, "assertion": good }).to_string().as_bytes());
        cross.headers[2].1 = "https://evil.example.test".into();
        assert_eq!(g.respond(&cross).status, "403 Forbidden");
        assert!(read_proof(d.path(), &st.id()).is_none());
        // the real thing
        assert_eq!(post(good).status, "200 OK");
        assert!(read_proof(d.path(), &st.id()).is_some());
        let page = g.respond(&req("GET", &format!("/{}", st.id()), "bobby@example", b""));
        assert!(page.body.contains("Already signed"));
    }
}
