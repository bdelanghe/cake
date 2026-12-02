# Landing, approvals and the watcher

This is the part of cake that **merges and pushes**. Everything in the README quick start sends nothing; this document is the one to security-review before you enable any of it. See also docs/signing.md (why GitHub signs the squash).

## `cake land`

`cake land --github-repo o/r --github gh [--apply]` is a bors-style queue. From the bottom of a chain it takes the longest run of slices whose PR is open, pinned (`cake pin`), not a draft, and green (every check run of its head commit succeeded; the latest run of each name counts; and every check the trunk's rules require, `GET …/rules/branches/{trunk}`, has a run: one that has not reported holds the slice, since a landing with `bypass_rules` would otherwise skip it). The bottom PR must be on the trunk. It lands the run one PR at a time from the bottom, each with one `PUT …/pulls/{n}/merge-async` (`merge_method = squash`, `sha` = that PR's head as checked, so GitHub refuses if the head moved after the check). One at a time because GitHub bypasses rules only for the bottom-most PR of a stack. After a landing the PRs above are put back on the one below (`restack_after` in `crates/cake/src/main.rs`). Without `--apply` it is a dry run that says why each waiting slice waits.

Every chain is its own queue; each pass lands from the first chain with a ready run (`land::plan_land_after`), and `--apply` repeats until none is ready.

## Approvals

Some landings need a signed word. An **approval** is a message on **chitin** (the signed message bus between Bobby's agents; `--approval <chitin msg id>`), from a signer whose key or passkey chitin verified.

- **Plan sha256** is the sha256 of the requests `serve pr` derives (what is sent to GitHub), not of the plan file. `cake serve pr --dry-run` prints it; `--expect-plan SHA256` makes `serve` refuse if it differs. An approval's text must name it. For approvals the hash is taken with no pins, since pinning changes only the glance in the PR body, not what lands (`crates/cake/src/main.rs`, `cake_core::pins::sha256` over the serialized requests).
- **Approver classes** (`crates/cake/src/approvers.rs`, `crates/cake/policy/approvers.toml`). Only for the repos the policy's `repos` lists (today `bdelanghe/home`; any other repo lands as before, without classes), each changed file of the run falls in zero or more classes: `own-pin`, `upstream-pin`, `authority-narrowing`, `secret-ref`, `bobby-only`. A landing that touches a class needs `--approval` naming the plan sha256, from a signer every touched class allows. `bobby` may approve anything; `bobby-only` is never delegable. Unclassified files land on green.
- **`--accept-failed ci-definition --approval <id> [--state D]`** is the most privileged act: land past exactly one failing check, `ci-definition`, a check a repository's CI is set to fail on any change to its `.github` (cake knows only the name, `accept::ACCEPTABLE`). Required: the approval is from `bobby`, verified by key or passkey (a socket-tier "bobby" is any local process); it names the plan sha256; every slice is pinned and every other check is green. The squash then merges with the rules bypassed (`bypass_rules`). The record is printed, appended to `<D>/land-audit.jsonl` (default `~/.local/state/cake`), commented on the PR and carried in the squash commit's message.
- **`--signatures-ruling <chitin msg id>`**: for repos the ruling names (bdelanghe/home, bdelanghe/cake), an all-green, pinned landing passes the required-signatures rules for cake's unsigned slice commits (Bobby's standing ruling); each audit line cites it.
- **`--merge-approval <chitin msg id>`**: on `empathic/*`, cake merges nothing unless Bobby's verified approval names `<repo>#<n>` and the head sha. Those repos' PRs are Bobby's, which is also why `watch` skips them (`crates/cake/src/watch.rs`).

## `cake watch`

`cake watch --targets T --state D [--land]` makes one pass over the wip branches named in `T`. Each entry gives `repo`, `clone`, `branch` and `dir` (the cake's `plan.toml`, `cake.lock` and `cake.pins`). For each branch whose head is not the one last served, it:
1. syncs what landed;
2. ices the new head (a plan that no longer cuts the wip is reported, and nothing is sent);
3. unpins slices whose content moved;
4. bakes, gated by `[meta] gate`;
5. pushes the slice branches with a lease;
6. serves with `--update`.

With `--land`, it then lands the ready run. `empathic/*` is never watched. A scheduler (launchd) starts it; it does not poll.

## `cake signed-serve`

`cake signed-serve --targets T --state D [--as cake-serve]` acts only on a Bobby-signed chitin message `cake serve <repo> <slice> plan <sha256>`: it bakes, pushes and serves that one slice, and replies with the link. One message `cake serve <repo> all <N> slices plan <sha256>` orders every slice of a plan instead (signing.md says exactly what that signature authorises).
