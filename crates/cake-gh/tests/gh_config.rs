//! `cake hub gh-config` against a real hub: a config written for the hub's socket passes
//! `--check`, and the check never reaches GitHub.
#![cfg(feature = "hub")]

use cake_gh::hub::gh_config::{CHECK_TIMEOUT, apply, check, plan};
use cake_gh::hub::{Hub, Options, UPSTREAM_TIMEOUT};

#[tokio::test(flavor = "multi_thread")]
async fn a_config_written_for_the_hubs_socket_passes_the_check_on_a_running_hub() {
    let tmp = tempfile::tempdir().unwrap();
    let hub_dir = tmp.path().join("hub");
    let socket = hub_dir.join("github.sock");
    let gh_dir = tmp.path().join("gh");

    // written before the hub is up: the check says nothing answers
    assert!(apply(&plan(&gh_dir, &socket).unwrap()).unwrap());
    let d = gh_dir.clone();
    let e = tokio::task::spawn_blocking(move || check(&d, CHECK_TIMEOUT)).await.unwrap().unwrap_err();
    assert!(format!("{e:#}").contains("nothing answers there"), "{e:#}");

    // an upstream nothing listens on: a check that went on to GitHub would come back 502
    let hub = Hub::bind(Options {
        socket: Some(socket.clone()),
        listen: None,
        upstream: "http://127.0.0.1:9".into(),
        token: Some("hub-token".into()),
        log: Some(hub_dir.join("spend.jsonl")),
        key: None,
        upstream_timeout: UPSTREAM_TIMEOUT,
    })
    .await
    .unwrap();
    tokio::spawn(hub.run());

    let d = gh_dir.clone();
    let line = tokio::task::spawn_blocking(move || check(&d, CHECK_TIMEOUT)).await.unwrap().unwrap();
    assert!(line.starts_with("ok: "), "{line}");
    assert!(line.contains(&socket.display().to_string()), "{line}");
    let log = std::fs::read_to_string(hub_dir.join("spend.jsonl")).unwrap();
    assert!(!log.contains("\"status\":502"), "the check was forwarded: {log}");
    let written: Vec<_> = std::fs::read_dir(&gh_dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(written, ["config.yml"], "the config and nothing else: no sign-in, no token");
}
