//! The objects store: a JSON-per-oid cache of things that never change once named.
//!
//! A commit's tree and parents, the commit list of a PR at one head, a blob: each is fixed by its
//! oid, so it is read from GitHub once and kept. The store lives at
//! `$XDG_CACHE_HOME/cake/objects/<kind>/<oid[0..2]>/<oid>.json` (`~/.cache` when unset). It is a
//! cache: losing it costs calls, never correctness, and it holds only immutable kinds (`commit`,
//! `pr-commits@<head>`, `blob`, `pin`, a terminal `rollup@<head>`), so nothing is ever evicted.
//! Mutable kinds wait for webhooks. Each file is `{"v":1,"object":…}`, readable by jq and DuckDB;
//! a file that does not parse, or has another `v`, is a miss.

use anyhow::{Context, Result, bail};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};

/// The schema of the envelope. A file written under another `v` reads as a miss.
pub const VERSION: u64 = 1;

#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// A store rooted at `root` (the directory that holds the `<kind>` folders).
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The ambient store: `$XDG_CACHE_HOME/cake/objects`, else `~/.cache/cake/objects`.
    /// `None` when neither is known: callers then read without caching.
    pub fn ambient() -> Option<Self> {
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".cache"))
            })?;
        Some(Self::at(cache.join("cake").join("objects")))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where the object of `kind` and `oid` lives (or would).
    pub fn path(&self, kind: &str, oid: &str) -> Result<PathBuf> {
        segment("kind", kind)?;
        segment("oid", oid)?;
        if oid.len() < 2 {
            bail!("oid {oid:?} is too short to shard");
        }
        Ok(self.root.join(kind).join(&oid[..2]).join(format!("{oid}.json")))
    }

    /// The stored object, `None` on any miss: no file, unreadable, not JSON, another `v`, or not a `T`.
    pub fn get<T: DeserializeOwned>(&self, kind: &str, oid: &str) -> Option<T> {
        let bytes = std::fs::read(self.path(kind, oid).ok()?).ok()?;
        let mut envelope: Value = serde_json::from_slice(&bytes).ok()?;
        if envelope.get("v")?.as_u64()? != VERSION {
            return None;
        }
        serde_json::from_value(envelope.get_mut("object")?.take()).ok()
    }

    /// Store `object`: written to a temp file beside its final path, then renamed over it, so a
    /// reader sees the whole old file or the whole new one, never half of one.
    pub fn put<T: Serialize>(&self, kind: &str, oid: &str, object: &T) -> Result<()> {
        let path = self.path(kind, oid)?;
        let dir = path.parent().expect("a sharded path has a parent");
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let body = serde_json::to_vec(&json!({"v": VERSION, "object": object}))?;
        let mut tmp = tempfile::Builder::new()
            .prefix(".tmp-")
            .suffix(".json")
            .tempfile_in(dir)
            .with_context(|| format!("temp file in {}", dir.display()))?;
        tmp.write_all(&body)?;
        tmp.persist(&path)
            .map_err(|e| e.error)
            .with_context(|| format!("renaming into {}", path.display()))?;
        Ok(())
    }

    /// The stored object, or what `read` returns, stored for next time. A failed `read` stores
    /// nothing and fails the call; a failed store does not fail the call (it is only a cache).
    pub fn get_or_read<T, F>(&self, kind: &str, oid: &str, read: F) -> Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Result<T>,
    {
        if let Some(hit) = self.get(kind, oid) {
            return Ok(hit);
        }
        let fresh = read()?;
        let _ = self.put(kind, oid, &fresh);
        Ok(fresh)
    }
}

/// Like [`Store::get_or_read`] on the ambient store; reads straight through when there is none.
pub fn cached<T, F>(kind: &str, oid: &str, read: F) -> Result<T>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce() -> Result<T>,
{
    match Store::ambient() {
        Some(s) => s.get_or_read(kind, oid, read),
        None => read(),
    }
}

/// One path segment: not empty, no separator, not `.` or `..`.
fn segment(what: &str, s: &str) -> Result<()> {
    if s.is_empty() || s == "." || s == ".." || s.contains(['/', '\\', '\0']) {
        bail!("{what} {s:?} is not a safe path segment");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const OID: &str = "0123456789abcdef0123456789abcdef01234567";

    fn store() -> (tempfile::TempDir, Store) {
        let d = tempfile::tempdir().unwrap();
        let s = Store::at(d.path());
        (d, s)
    }

    #[test]
    fn round_trip_lands_at_the_sharded_path() {
        let (d, s) = store();
        let v = json!({"tree": "t", "parents": ["p1", "p2"]});
        assert_eq!(s.get::<Value>("commit", OID), None);
        s.put("commit", OID, &v).unwrap();
        assert_eq!(s.get::<Value>("commit", OID), Some(v));
        let file = d.path().join("commit").join("01").join(format!("{OID}.json"));
        let raw: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        assert_eq!(raw["v"], 1);
    }

    #[test]
    fn a_hit_skips_the_reader() {
        let (_d, s) = store();
        let calls = Cell::new(0);
        let read = || {
            calls.set(calls.get() + 1);
            Ok(json!({"n": 7}))
        };
        assert_eq!(s.get_or_read("commit", OID, read).unwrap(), json!({"n": 7}));
        assert_eq!(s.get_or_read("commit", OID, read).unwrap(), json!({"n": 7}));
        assert_eq!(calls.get(), 1, "the second read came from the store");
    }

    #[test]
    fn a_failed_reader_stores_nothing() {
        let (_d, s) = store();
        let r: Result<Value> = s.get_or_read("commit", OID, || bail!("no network"));
        assert!(r.is_err());
        assert_eq!(s.get::<Value>("commit", OID), None);
    }

    #[test]
    fn the_write_is_atomic_and_leaves_no_temp_file() {
        let (d, s) = store();
        s.put("commit", OID, &json!({"a": 1})).unwrap();
        s.put("commit", OID, &json!({"a": 2})).unwrap();
        assert_eq!(s.get::<Value>("commit", OID), Some(json!({"a": 2})));
        let names: Vec<_> = std::fs::read_dir(d.path().join("commit").join("01"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec![format!("{OID}.json")], "only the final file remains");
    }

    #[test]
    fn a_torn_or_foreign_file_is_a_miss_not_an_error() {
        let (_d, s) = store();
        let path = s.path("commit", OID).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{\"v\":1,\"object\":{\"tre").unwrap();
        assert_eq!(s.get::<Value>("commit", OID), None);
        std::fs::write(&path, br#"{"v":2,"object":{"a":1}}"#).unwrap();
        assert_eq!(s.get::<Value>("commit", OID), None);
    }

    #[test]
    fn kinds_and_oids_cannot_escape_the_root() {
        let (_d, s) = store();
        assert!(s.put("../x", OID, &json!(1)).is_err());
        assert!(s.put("commit", "../../etc", &json!(1)).is_err());
        assert!(s.put("commit", "a", &json!(1)).is_err());
        assert!(s.path("pr-commits@abc", OID).is_ok());
    }
}
