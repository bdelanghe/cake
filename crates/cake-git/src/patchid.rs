//! A patch-id: a fingerprint of one commit's change that ignores line numbers and where the commit
//! sits in history, so a commit and its rebased copy have the same one.
//!
//! This is the algorithm of `git patch-id --verbatim` (the stable form: the sum of one hash per
//! file; whitespace is part of the change), run over the unified patch the backend wrote. The hash
//! is SHA-256, not git's SHA-1: ids are only ever compared with each other, never with git's.

use sha2::{Digest, Sha256};

use crate::model::PatchId;

struct State {
    ctx: Sha256,
    sum: [u8; 32],
}

impl State {
    fn flush(&mut self) {
        let h = std::mem::take(&mut self.ctx).finalize();
        for (s, b) in self.sum.iter_mut().zip(h.iter()) {
            *s = s.wrapping_add(*b);
        }
    }
}

/// `@@ -a[,b] +c[,d] @@` -> (b, d).
fn hunk_counts(line: &[u8]) -> (i64, i64) {
    let text = String::from_utf8_lossy(line);
    let mut before = 1;
    let mut after = 1;
    if let Some(rest) = text.strip_prefix("@@ -") {
        let mut it = rest.split_whitespace();
        if let Some(old) = it.next() {
            before = old.split_once(',').map_or(1, |(_, n)| n.parse().unwrap_or(1));
        }
        if let Some(new) = it.next().and_then(|n| n.strip_prefix('+')) {
            after = new.split_once(',').map_or(1, |(_, n)| n.parse().unwrap_or(1));
        }
    }
    (before, after)
}

/// The patch-id of the unified patch of one commit; `None` when the patch has no content.
pub(crate) fn patch_id(patch: &[u8]) -> Option<PatchId> {
    let mut st = State {
        ctx: Sha256::new(),
        sum: [0; 32],
    };
    let mut patchlen = 0usize;
    let (mut before, mut after) = (-1i64, -1i64);
    let mut binary = false;
    let (mut pre, mut post): (Vec<u8>, Vec<u8>) = (vec![], vec![]);
    for line in patch.split_inclusive(|b| *b == b'\n') {
        if line.starts_with(b"\\ ") && line.len() > 12 {
            st.ctx.update(line);
            continue;
        }
        if patchlen == 0 && !line.starts_with(b"diff ") {
            continue;
        }
        if before == -1 {
            if line.starts_with(b"GIT binary patch") || line.starts_with(b"Binary files") {
                binary = true;
                before = 0;
                st.ctx.update(&pre);
                st.ctx.update(&post);
                st.flush();
                continue;
            } else if let Some(rest) = line.strip_prefix(b"index ") {
                let text = rest.split(|b| *b == b' ').next().unwrap_or(rest);
                let mut ids = text.split(|b| *b == b'.').filter(|s| !s.is_empty());
                pre = ids.next().unwrap_or(&[]).to_vec();
                post = ids.next().unwrap_or(&[]).to_vec();
                continue;
            } else if line.starts_with(b"--- ") {
                before = 1;
                after = 1;
            } else if !line.first().is_some_and(|b| b.is_ascii_alphabetic()) {
                break;
            }
        }
        if binary {
            if line.starts_with(b"diff ") {
                binary = false;
                before = -1;
            }
            continue;
        }
        if before == 0 && after == 0 {
            if line.starts_with(b"@@ -") {
                let (b, a) = hunk_counts(line);
                before = b;
                after = a;
                continue;
            }
            if !line.starts_with(b"diff ") {
                break;
            }
            st.flush();
            before = -1;
            after = -1;
        }
        match line.first() {
            Some(b'-') => before -= 1,
            Some(b' ') => {
                before -= 1;
                after -= 1;
            }
            Some(b'+') => after -= 1,
            _ => {}
        }
        patchlen += line.len();
        st.ctx.update(line);
    }
    st.flush();
    if patchlen == 0 {
        return None;
    }
    Some(PatchId::new(
        st.sum.iter().map(|b| format!("{b:02x}")).collect::<String>(),
    ))
}
