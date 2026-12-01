//! A loopback stand-in for the GitHub API. `bridge(script)` serves HTTP on 127.0.0.1 and answers
//! each request by running `script` as the old `gh api` stand-ins were run (argv
//! `api -X METHOD PATH -i [--input -]`, the body on stdin, a `HTTP/2.0 NNN` reply on stdout), so
//! those scripts keep deciding what GitHub says. Point cake at it with `CAKE_GITHUB_API`.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};

pub fn bridge(script: impl AsRef<Path>) -> String {
    let script = script.as_ref().to_path_buf();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let mut raw = vec![];
            let mut buf = [0u8; 4096];
            let (head_end, len) = loop {
                let n = s.read(&mut buf).unwrap_or(0);
                raw.extend_from_slice(&buf[..n]);
                if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..i]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    break (i + 4, len);
                }
                if n == 0 {
                    break (raw.len(), 0);
                }
            };
            while raw.len() < head_end + len {
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
            let mut first = head.lines().next().unwrap_or("").split_whitespace();
            let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
            let body = &raw[head_end..];
            let mut c = Command::new("sh");
            c.arg(&script).arg("api");
            if path == "/graphql" {
                c.arg("graphql");
            } else {
                c.args(["-X", method, path.trim_start_matches('/')]);
            }
            c.arg("-i");
            if !body.is_empty() {
                c.args(["--input", "-"]);
            }
            let mut child = c
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            {
                let mut i = child.stdin.take().unwrap();
                let _ = i.write_all(body);
            }
            let o = child.wait_with_output().unwrap();
            let text = String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n");
            let status: u16 = text
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|s| s.parse().ok())
                .unwrap_or(599);
            let reply = text.split_once("\n\n").map(|(_, b)| b).unwrap_or("");
            let _ = s.write_all(
                format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .as_bytes(),
            );
        }
    });
    url
}
