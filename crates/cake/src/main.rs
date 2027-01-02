mod accept;
mod account;
mod approvers;
mod bakehouses;
mod branch_maintenance;
mod budget;
mod claims;
mod cut_trees;
mod doorbell;
mod gh_read;
mod heads;
mod hook;
mod hub_gh_config;
mod land_prs;
mod locate;
// the cake makers and /how; ui.rs places /how (a cake's own baker is not placed yet, so only
// the tests use all of it)
#[allow(dead_code)]
mod mascots;
mod parts;
mod pr_open;
mod pr_slice;
mod push_policy;
mod recall;
mod remote_refs;
mod shop_refresh;
mod signed;
mod signed_commits;
mod signed_plan;
mod ui;
mod release;
mod runs;
mod standing;
mod stood;
mod timing;
mod watch;
mod wip_push;

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use cake_core::{
    cut::Cut,
    lock,
    resolve::{Problem, resolve},
    selector, tree,
};
use serde_json::json;

/// Write to stdout; a closed pipe (`cake list | head`) ends the verb quietly, as other tools do.
fn out(s: &str) {
    use std::io::Write;
    let mut o = std::io::stdout().lock();
    if let Err(e) = o.write_all(s.as_bytes()).and_then(|()| o.flush()) {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
        panic!("failed printing to stdout: {e}");
    }
}

// Shadow the std macros for this file so every line goes through `out`.
macro_rules! println {
    ($($a:tt)*) => { out(&format!("{}\n", format_args!($($a)*))) };
}
macro_rules! print {
    ($($a:tt)*) => { out(&format!($($a)*)) };
}

const USAGE: &str = "usage: cake <verb> [--repo R] [--base B] [--wip W] [--plan cake/live/pr.toml, else cake/slice/cut.toml (or pr.toml, its first name)] [--lock cake.lock, beside a defaulted cake/live plan] [--out DIR] [--json]
  hook pre-tool-use [--log FILE] [--reads-log FILE]     log-only, for the plugin in plugin/: reads one Claude Code PreToolUse event (JSON) on stdin and, for a Bash call, appends one JSON line per git, gh or jj WRITE verb in the command (tool and verb words only, never the arguments; with ts, cwd, session) to FILE (default $XDG_STATE_HOME/cake/vcs-writes.jsonl); prints nothing, refuses nothing, exits 0 on any input. A gh call that reads GitHub (a fixed list of read verbs, and gh api GET) goes the same way to --reads-log FILE (default gh-reads.jsonl beside the write log); gh api graphql is a POST and stays in the write log
  budget [--for background|key-run] [--pool rest|graphql] [--github gh] [--json]   read-only (GET /rate_limit is outside the hourly limits; do not poll it in a tight loop): what is left of GitHub's hourly REST and GraphQL limits and when each resets, one line per pool, result first. The last 1500 of each pool (or half its limit, if less) are kept for runs under the owner's key (a landing, a signed serve): for a background caller (the default) a pool at or under that says `wait:`; for key-run a pool says `wait:` only when it is empty. --pool asks about the one pool a caller uses. Exit 0 go, 1 wait, 2 could not read. Before reading GitHub in a script: cake budget --pool rest || stop
  gh read --github-repo o/r [--pr N]... [--head BRANCH]... [--for background|key-run] [--github gh] [--json]   read-only, for jobs (Praxis): many pull requests in ONE GraphQL query (state, merged, draft, review decision, reviews, the head's check rollup) and each branch's open pull requests; spends only under budget's rule on the GraphQL pool (read first from GET /rate_limit): a read that would cut into the reserve is refused with exit 75, the shared GitHub budget is spent, saying what is left and when it resets, and nothing is sent
  prove --github-repo o/r --pr N [--pr N]... [--plan P] [--wip W] [--base B] [--github gh] [--dry-run]   cake/slice, run in the wip's checkout: each pull request passes only when every commit names exactly one slice in a Cake-Slice trailer and its head's tree is the tree the plan bakes that slice to at the wip (else it fails, naming the paths that differ); a signature is not asked for (slices are signed when they land), the description says how many are; the verdict goes on its head commit as the commit status `cake/slice` (a status, since only a GitHub App may write check runs), one line per pull request; serve pr --github gh posts it on every PR it makes or changes; --dry-run reads and prints, posts nothing; exit 1 when one fails. Beside it goes `cake/type`: the claim is the slice intent's change:<type> tag, read before its diff and never derived from it; a docs or test claim succeeds when every changed line (records left out) is inside the intent's subject and change.docs or change.test in the names registry, and fails naming the lines outside; any other claim is pending (runs not built yet), and so is an intent with no claim; a failing cake/type also exits 1
  hub proxy [--socket PATH] [--listen 127.0.0.1:PORT] [--upstream URL] [--upstream-timeout SECS] [--log FILE] [--loop-limit N] [--on-reserve CMD] [--no-cache] [--graphql-ttl TTL] [--passthrough] [--stale-max SECS] [--pool-token-cmd OWNER=PROGRAM]   a logging proxy to GitHub that keeps the reserve for key runs, serving until stopped: gh reaches it by its http_unix_socket setting (PATH, default $XDG_STATE_HOME/cake-hub/github.sock, this user only: the socket 0600 in a 0700 directory, which must be this user's and closed to others, and a peer of another uid is refused), anything else by the loopback address, naming itself with an X-Cake-Caller header and sending the key from hub.key beside the socket (new at each start, 0600) in X-Cake-Hub-Key, with a Host of localhost, 127.0.0.1, [::1], github.localhost or gh-passthrough.localhost. A request from a browser (Origin or Sec-Fetch-Site) is refused on either listener. Each call goes by its Host (api.github.com to URL, default https://api.github.com; uploads.github.com to https://uploads.github.com; any other Host is refused with 421, as are CONNECT with 405 and a target that is not a path with 400) under the hub's own token (GH_TOKEN, else `gh auth token`, read once; the caller's token is dropped, and the hub's is never printed) and its answer streams back; SECS (default 120) is how long the exchange may stay quiet: no answer head SECS after the request's last byte is a 504, and an answer body that sends nothing for SECS is cut off. One JSON line per call to FILE (default spend.jsonl beside the socket): time, caller (on the socket the process name and pid, on TCP the header or the address), user agent, method, path (never the query), GraphQL operation, status, from (upstream, or hub for the hub's own refusals, 502s and 504s) and GitHub's x-ratelimit-* headers; the file is 0600. GET /_cake/spend answers the last hour's totals per caller and per resource, refusals per caller, and is never forwarded. Each caller is a key run or background: on the socket a key run is a process that holds, or descends from one that holds, a lease (a file named by its pid in key-runs beside the socket, under 12 hours old, not dated ahead of the clock, written after its holder started, in a directory of this user's that no one else can write; cake land and signed-serve take no lease yet); on TCP one that sends X-Cake-Caller-Kind: key-run, believed only with the hub's key. A background call to a pool (core, graphql, search, ...) whose last x-ratelimit-* answer left `cake budget`'s reserve or less, in a window not yet over, gets a 429 (GitHub budget reserve reached: N of M <pool> left until HH:MMZ; key runs only.) with Retry-After and is never sent; a pool not yet seen is no reason to refuse. A background caller (on the socket, per session) sending one request (method, path and query, body) more than N times a minute (default 20, 0 never) gets a 429 that says it is looping; a body not read (chunked, or over 64 KiB) is never counted. Each refusal is logged with refused: reserve or loop. The first answer in a window that puts a pool at its reserve (a per-minute pool: at most once in 15 minutes) runs CMD (split on spaces, no shell) with -- and the pool, remaining and reset appended, with no *TOKEN* variable in its environment, never waited for and stopped after 30 seconds; the fleet points it at chitin say. A repeat GET whose 200 had an ETag (or Last-Modified) goes on with If-None-Match (or If-Modified-Since), and GitHub's 304, which costs no rate limit, is answered with the kept 200 and the 304's fresh x-ratelimit-* headers (logged with cache: revalidated); kept per hub token, URL and Accept, in memory, at most 200 answers of at most 1 MiB; never a non-GET, a caller's own conditional request, no-store, Set-Cookie or a non-200. A background caller's GraphQL query (not one that says mutation) is answered from what the same query and variables got less than TTL seconds ago (default 300, 0 off; logged with cache: ttl, never sent), and any write clears what is kept; key runs always go. A background read (a GET, or a GraphQL query) that the reserve would refuse, or that GitHub answers 429 or 403 for its rate limit, gets instead the last kept copy for it if one is under SECS old (--stale-max, default 86400, 0 off), with X-Cake-Stale (when it was fetched, Unix seconds), X-Cake-Stale-Reason (reserve or rate-limited) and Warning: 110 (logged with cache: stale:<reason>); with no copy it is refused as before, and a write never is. --no-cache turns all three off. --passthrough sends each caller's own Authorization on instead (the hub holds no token, and none is read; no key-run leases), and keeps answers, pools and spend per caller token. With --pool-token-cmd OWNER=PROGRAM (repeatable; PROGRAM split on spaces, no shell), a background GET or HEAD of /repos/OWNER/... or /orgs/OWNER/..., and a background GraphQL query sent with X-Cake-Pool: OWNER, go under the read-only GitHub App installation token PROGRAM prints as its first line when run with OWNER appended (made again after 50 minutes, or once on a 401, when a GET is sent again); the token is kept in memory only and never logged or printed, its calls have their own budget and cache and show under pools in /_cake/spend, and a mint that fails falls back to the token the call would have gone under (the hub's, or with --passthrough the caller's). Writes, key runs and every other read stay on the token they would have gone under; X-Cake-Pool is never forwarded. Without it, nothing changes
  box push <ref> --lease <sha> [--apply] | box run <name> [--apply] -- clax-check | box status <name> [--apply]   plan a leased scratch push, a detached Clax check, or a status read through planar-jump. Prints argv by default
  wip-on-base [--repo R] --wip W --base B [--exact]   read-only: exit 0 when W is exactly one commit whose single parent is on B (B itself or a commit B contains; --exact: B itself), else exit 1 naming W's and B's commits and the fix, cake stand --flatten. The rule signed-serve and cake stand --all keep, for a check outside cake (the cut flake's checks.wip-on-base)
  batter absorb [--recipe absorb.toml] [--push-to BARE_REPO] [--apply]   copy the selected files onto the expected batter commit, optionally pushing with the same lease to a bare repository; dry by default
  tidy branches --owner LOGIN [--owner-email EMAIL] [--bundle FILE] [--github-repo OWNER/REPO [--remote-branches FILE] | --open-pr-heads FILE] [--apply]   identify backed-up or integrated branches; apply deletes eligible local refs only
  pin-ref [REV] [--remote origin]   keep a commit (REV, default the wip) reachable on the remote by its own ref, refs/cake/pins/<full sha>: pushed (never forced) and read back; refused, saying why, when the remote does not hold it after. A pinned commit stays fetchable by that ref after the wip is rewritten. Pin refs are never deleted
  where [--repo DIR] [--targets FILE]...   read-only: for the checkout DIR is in (default the current directory), one fact per line: its top directory, repository, branch, whether a targets file serves it (from this directory or another clone; FILE, else $CAKE_TARGETS, else the serving job's own file), the GitHub account a targets file declares for the repository (gh_user = 'LOGIN' in its [[wip]]; cake's GitHub calls with --github gh act as it, pushes do not; a [[bakehouse]] gh_user is the shop's reading token and declares nothing; names compared without regard to case; a declaration that cannot be used is an error), the plan, the wip and whether it is on the plan's base, then the next command (to run from the top directory) and why; writes, fetches and sends nothing
  hub gh-config --dir D [--socket PATH] [--apply] | --dir D --check   a gh config directory that sends gh's calls to the hub: D/config.yml (0600, D 0700, by temp file and rename) holding http_unix_socket: PATH (default the socket `hub proxy` binds), with any other keys of an existing config.yml kept (one that is not YAML settings or holds a token, and a D with hosts.yml, are refused); no token and nothing of your own gh config; prints the GH_CONFIG_DIR=D line. A dry run unless --apply, ending with the apply line. --check: exit 0 when D's config names a socket where something answers GET /_cake/spend like a hub (200, JSON; it checks no more than that), within 5 seconds in all, else 1 with why. It changes no caller: a caller uses D once its own environment sets GH_CONFIG_DIR
  slice   derive each slice's patch and tree from the plan into --out (default cake-out)
  ice     the slices plus the fridge make exactly the wip commit: every hunk in one place, tree identical (iced, or not iced); writes --lock (default cake.lock); when a slice selects, prints the pressure against the lock (vanished, empty, first, grew, shrank, overlap, crumbs; only overlap refuses)
  ice --check   read-only, the CI gate: writes nothing, fails unless the cake is iced and cake.lock matches (a wip that only adds commits touching [fridge] never paths on top of the wip the lock names passes, as `lock iced on <sha>; later commits touch only never paths`)
  plate <slice> / unplate <slice>   a plated slice is done planning: ice --check fails if its tree or PR body moves until it is unplated (cake.pins); pin and unpin are the same verbs
  delegation [status] --state D | delegation propose --state D --from SEAT... --repo OWNER[/REPO]... --act ACT... [--days 1..30] [--apply] | delegation revoke <id> --state D [--apply]   Bobby's standing delegation for cake serve orders (docs/signing.md, \"Standing delegation\"): one Touch ID signature lets the named chitin seats order the named acts (push-slices, open-prs, edit-prs, mark-ready, labels, stacks) in the named owners or repositories for at most 30 days; asking for review, assigning, pushing a wip, a stand order, merging, closing and deleting are never delegated. propose is a dry run that prints the exact text; with --apply it asks Touch ID once and writes D/delegation.json. revoke adds the id to D/delegation-revoked (no signature: it narrows). status says whether it counts
  claims [list] --state D [--json]   the live claims: which chitin seat is on which pull request, at which head, until when (claims.rs)
  claims serve --state D [--as cake-claims]   read the cake-claims inbox once and answer each new `claim <owner/repo>#<n> at <head> [for <N>m|<N>h]` or `release <owner/repo>#<n>` on its thread, under the sender chitin verified: a claim holds 2h by default, at most 8h, and lapses unless renewed; a row another seat holds is not taken, and only the holder releases. Writes D/leases.json; reaches no GitHub
  signed-serve --targets T --state D [--as cake-serve] [--apply-delegated]   an order from a sender `senders` does not list is acked unread unless the delegation in D names that sender: then it is checked (the delegation counts, covers the repo, the order's hash is the one computed now, every act it does is one the delegation names), a receipt goes to D/delegated.jsonl, and it is carried out on the path below only with --apply-delegated (without it nothing is sent and the sender is told to queue it for bobby); `cake revoke delegation <id>` from any sender revokes. Send on Bobby's signature: act only on a chitin `cake serve <repo> <slice> plan <sha256>` from a sender the targets file's `senders` lists (default bobby); bake, push and serve that one slice; reply with the link. One order may cover a whole plan: `cake serve <repo> all <N> slices plan <sha256>` (N = the plan's slice count, the sha256 = the plan order's hash: over the whole-plan request hash, the wip's line and, per slice, its branch, the commit origin has, the baked commit and the slice's request hash; signing.md); refused, nothing sent, unless both match and every slice can be served; a target naming its wip `branch` has the pinned wip force-pushed there first when origin holds another commit (leased on the hashed one, kept on backup/wip-origin-*, never a trunk, only on bobby's own order); then each slice in plan order by the same steps, held to the hashed values (the kept request hash, the kept commit, a lease on the kept origin commit), stopping at the first that fails; the reply lists the links, why a slice failed, whether its branch was pushed, and what was not sent. `cake stand <repo> <branch> <old> <new>` (full commit ids), from bobby alone whatever senders lists: one leased fast-forward of a pull request's branch that stand --merge stood, only when the branch is no trunk, origin holds exactly old, new is a merge whose first parent is old and its tree is the merge stand of old on its second parent (signing.md)
  signed-orders --stand-push --repo o/r --wip B --lease OLD --tip NEW   print the one `cake stand-push` order that force-pushes a flattened wip B from OLD (what origin holds) to NEW (one unsigned commit on origin's default branch with OLD's tree), after `#` lines saying what it does
  signed-orders --stand-push --merge --targets T --repo o/r --wip B --lease OLD --tip NEW   print the one `cake stand-push ... merges ...` order that fast-forwards the wip B from OLD to NEW, a commit that descends from OLD and merges origin's default branch as it is now: the line says how the wip's change against that branch was and is, in how many files the wip's change is undone, and in how many NEW is not git's own merge; `#` lines above it name those files. A line over 300 characters, which the signing prompt would not show whole, is not printed. Every check signed-serve makes is made first, in the target's clone; one that fails prints no order (signing.md)
  signed-orders --targets T [--repo o/r] --plan-order --out DIR   write each target's plan order, its `#` lines and the time to DIR/<owner>-<name>.json, for readers that make no network read; queues nothing
  signed-orders --targets T --repo o/r --wip C --plan-order   as below, for a target whose wip is a branch, listed at commit C (in the serving clone) instead of origin's head: the order names C, and carrying it out force-pushes C to the branch first (leased on origin's commit, kept on backup/wip-origin-*, bobby's own order only)
  signed-orders --targets T [--repo o/r] --plan-order   print the one `cake serve <repo> all <N> slices plan <sha256>` line per target that orders its whole plan, after `#` lines listing what that signature causes: the wip, when the target names its branch, and whether it is pushed; each slice's branch, the commit origin has for it now (read with git ls-remote, or none) and the commit it is pushed as, then what the signature can do (force-push N branches; create pull requests; change title, body and base; mark ready; add or remove reviewers, assignees and labels), that it cannot close, merge or delete, and what voids it; a plan with a slice that cannot be served, or an origin that cannot be read, gets a `#` line and no order, and the exit is nonzero
  signed-orders --targets T [--repo o/r] [--slice ID] [--queue [--as cake-serve]]   with --queue (either form), also queue each order for Bobby's signature with the `#` lines above it as chitin's effect; none is queued if one cannot be served or its effect does not fit; print exactly the `cake serve <repo> <slice> plan <sha256>` lines to queue for Bobby's signature, with the hash signed-serve will check (per slice, not the whole-plan dry-run hash); a slice that cannot be served (plan base missing in the serving clone, no changes) is a `#` line and the exit is nonzero. A target whose `wip` is a branch (wip/*) is read at origin's head now, and its orders, either form, name that commit before `plan` (`... wip <commit> plan <sha256>`): signed-serve bakes from the commit the signed order names, and refuses an order for that target that names none
  watch --targets T --state D [--land] [--no-gate]   serve every wip that moved: sync what landed, ice, unpin slices whose content moved, bake (gated by the plan's [meta] gate and the target's `checks`, one command per line; a failing slice names the command and nothing is pushed; --no-gate skips them and says so),push the slice branches with a lease, serve --update; --land then lands the ready run. One pass; never empathic/*; each cake it starts gets T as $CAKE_TARGETS
  fetch --github-repo o/r [--out pulls.json] [--stacks stacks.json]   the one GitHub reader: the plan's slices' open PRs (and their stacks) as exactly what ice --check --open and serve pr --update --open read; stdout without --out
  status --github-repo o/r   per slice: PR, state, draft, mergeable and merge state, every check (required or not) with its conclusion, review decision
  shop [--owner empathic] [--branch wip/<gh user>] [--html FILE] [--out FILE] [--repo o/r [--as USER]]   (--repo: that one repo only, no listing of the owner, no /user call and none of the owner-wide reads, for a token that sees only it) every non-archived repo of the owner that has the branch: visibility, description, language, last pushed, ahead/behind and status against its default branch, the branch's last commit date, your open PRs there (ready, draft), how many slices the plan committed on the branch holds (cake/live/pr.toml; none when it has no such file) and the repo's other wip/ branches; --html writes one self-contained page (a table with a caption; no script, no external asset); --out writes the same data as JSON, the snapshot `cake serve ui`'s shop window reads (as `<targets dir>/shop-<owner>.json`); read-only. The snapshot also holds the owner's bakehouse (one GraphQL read): every non-archived repo the token sees, ranked by its default branch's last commit, with fork, mirror, push rights (whether cake can serve there), GitHub's language colours and topics, its workspace packages (crates/*, packages/*), its description as GitHub renders it, the take-aways other repos' plans label for it (`take-away:<repo>`), and storefront art seeded from the owner; --no-forks, --no-mirrors and --recent-days N leave repos out of the window and count them; --as LOGIN is whose wip and PRs (default: the token's login)
  shop --targets T [--out-dir DIR]   one shop snapshot per bakehouse: each owner of a [[wip]] target and each [[bakehouse]] table (owner, gh_user, no_forks, no_mirrors, recent_days, branch), written as DIR/shop-<owner>.json (DIR defaults to T's directory); a bakehouse with gh_user is read with that gh login's token, set for its run alone
  serve ui --targets T --listen LOOPBACK:PORT [--allow-host NAME]... [--demo | --public]   (--demo: no diff link; --public: diff links to github.com; neither names a tailnet address, for a crawl that is published) read-mostly HTTP pages (targets, stacks, slices, hunks, derived PR bodies, drift vs the `cake fetch` files github.pulls.json/github.stacks.json beside each plan, fridge, pins); GET only, no GitHub calls; a non-loopback --listen is refused and a Host header must be localhost, *.localhost, a loopback IP or an --allow-host
  deps    what a slice needs from a later owner (a name it uses, a new field's initializers) and the cake move that fixes it; ice refuses such a plan
  land ... --signatures-ruling <chitin msg id>   the repo the ruling names (bdelanghe/home, bdelanghe/cake): an all-green, pinned landing passes the rules for cake's unsigned slice commits (Bobby's standing ruling); each landing's audit line cites it
  land ... [--sign auto|touch-id|passkey] [--sign-wait SECONDS]   empathic/*: cake merges nothing there without Bobby's own signature over exactly the merge it sends, `cake land: squash-merge <repo>#<n> into <base> at head <sha>`. cake shows that line and asks for the signature itself, by Touch ID on Bobby's Mac; if that is cancelled or there is no signer, nothing is sent. Only a build with the `passkey` feature (the packaged cake has none, and no setting turns it on) also takes `--sign passkey`, and when Touch ID is cancelled or absent prints ONE https link to sign with a passkey (works from iPhone), then waits --sign-wait seconds (default 900; 0 prints the link and stops). The gate is cake's own; GitHub does not enforce it. The signature is verified against Bobby's key compiled into cake, recorded in the audit line and named in the squash commit. No chitin message id is involved
  serve sign --listen LOOPBACK:PORT --login TAILNET_LOGIN [--state D]   only in a build with the `passkey` feature (the packaged cake refuses): the passkey sign page, behind the tailnet proxy at <origin>/cake-sign/<request>: shows the exact line, takes one passkey assertion over it, verifies and stores it for the waiting `cake land`; opens only for that login
  passkeys [status] | passkeys grant [--days 1..90] [--all] [--add NAME]... [--drop NAME]...   only in a build with the `passkey` feature (the packaged cake refuses): which passkeys may approve a landing: a passkey chitin registered approves none until a grant names it. grant asks Touch ID ONCE and writes the grant (CAKE_SIGN_GRANT, default ~/.local/state/cake/land-sign/passkeys.grant.json), good for at most 90 days. With nothing after it, it renews the passkeys of the grant in that file and no other (the text names that grant by its start, since an older one could have been put back); --add and --drop each name one passkey by its short hash ('#1a2b3c4d'), its id, or its whole label when only one has it, never by the shortened label shown (after a revocation use the hash); --all names every registered, endorsed one (the first grant needs --all or --add). Two passkeys whose labels would read the same in the prompt are never granted together. The prompt gives the count, each label with a short hash, start (always now) and end in UTC, and which grant it renews or changes: read it in the Touch ID prompt, not in the terminal, and cancel if the start is not this minute. A grant that starts before the time compiled into cake (GRANT_NOT_BEFORE) counts for nothing; raising that time ends every grant that has started, not one signed with a later start. With no word, passkeys reads who may approve and until when. A landing that bypasses branch rules takes Touch ID, never a passkey; every passkey landing prints a NOTICE line and carries it in the audit record and the squash commit message (docs/landing.md)
  land ... --accept-failed ci-definition --approval <chitin msg id> [--state D]   land past ONE check that fails by design, only on Bobby's key- or passkey-verified approval naming this plan's sha256 (as approved, before pins); everything else green and pinned; the record is printed, appended to D/land-audit.jsonl (default ~/.local/state/cake), commented on the PR and put in the squash commit
  land --github-repo o/r --github gh [--apply]   land the longest ready run (pinned, ready, checks green) one PR at a time from the bottom, each with one squash merge-async (expected head sha); a dry run unless --apply
  land --queue FILE | land --github-repo o/r --prs N,N@HEAD,... [--apply [--detach]] [--one-at-a-time] [--json] [--state D] [--heads-from FILE]... [--targets FILE]... [--github gh]   land ordinary pull requests (not a plan's slices) in the order given, where the default branch requires signed commits and squash merges: each one's change becomes ONE commit on the default branch's tip, signed by your own git signing configuration (git commit-tree -S; cake passes no key and signs no other way), pushed to the pull request's branch with a lease on the head it was read at, then its checks are waited for (every check of exactly that commit, each check the rules require), it is marked ready, and GitHub squash-merges exactly that commit; never a push to the default branch, never bypass_rules. FILE is TOML: repo = 'o/r', an optional why, and [[pr]] tables of number, an optional why and an optional head (the full commit id it was queued at; N@HEAD with --prs): a head that moved since stops that pull request before a signature. A pull request whose base is not the default branch lands only as the child of one that landed or is earlier in the queue. With --apply every pull request that can be is signed at the start, back to back (--one-at-a-time: each when it is reached); the first failure stops the run and a second run skips what landed. --heads-from FILE (repeatable) reads the old landing script's '<pr> <original head>' lines, so a child of a pull request the script landed is seen as stacked. One line per pull request, result first, printed when it is known; state in D (default $XDG_STATE_HOME/cake-land/<owner>-<name>), one run at a time (D/lock); a dry run unless --apply, and the dry run's last line names the exact --apply command. Each such run also writes a record, $RUNS_DIR (default ~/.local/state/runs)/<UTC stamp>-cake-land.json, rewritten at each step; a record, or a repo lock, that cannot be written is said once and never stops the run; a wait says what it waits for at least once a minute; a second live --apply run on the same repo is refused with the live run's id and pid (an --apply run holds $RUNS_DIR/<owner>+<name>.lock until its end is written); --detach (needs --apply) claims the record and $RUNS_DIR/logs/<id>.out under one id, starts the same run again in a session of its own, writing its record and output there, waits up to two seconds for it to get past its locks and prints one line (exit 1 when the run ended without a record, or its record says it stopped)
  runs [tail ID | stop ID]   list the run records `land --queue` / `--prs` wrote in $RUNS_DIR (default ~/.local/state/runs), one plain line per run, newest first: id, state, mode, the pull request it is at, landed and skipped of the total, last update, and the last line of its log when it has one; a run whose state is still running but whose pid is gone, or is another process now (its start time is not the recorded one), is marked stale; read-only, no GitHub call; tail ID prints one run's line and the last 40 lines of its log; stop ID sends SIGTERM to a live run's process group, only for the run's owner
  stand [--repo R] [--wip W] [--onto REF] [--remote origin] [--fetch] [--flatten [--from local|remote]] [--resolve SIDE_REF] [--apply]   move the wip onto its stand (REF, default the plan's base at the remote): the remote and local tips, ahead/behind, and a patch-id proof that every local-only commit is on the remote (a patch-equal, b same subject and paths, c UNMATCHED), uncommitted changes, other unpushed local work, and the rebase predicted in a temporary worktree (commits already on the stand drop; conflicts named); exit nonzero unless proven and clean. --apply refuses on UNMATCHED or uncommitted work or a predicted conflict, else keeps the old tip on backup/wip-<UTC>, rebases (a series, not a squash), checks the tree equals the three-way merge of old wip and stand, and prints the push (--force-with-lease) and cake sync/ice it did NOT do; never pushes (that is stand --push, below), never deletes. --flatten: the new wip is the stand plus ONE commit whose tree is the three-way merge of the wip and the stand (no history replay; a conflict goes to the wip's one side ref stand/<wip> with a decision list, the wip untouched, exit nonzero; diverged local and remote wips are merged first); --resolve SIDE_REF needs a Cake-Resolved: <path> = wip|stand|merged|deleted line per conflicted file on a commit on top of the one cake wrote, verifies each against the tree, and moves the wip. Without --json read `refusals` and `side_ref`; exit 1 means something needs a human
  stand [--merge|--rebase] [--repo R] [--wip B] [--onto REF] [--apply]   a branch that is not wip/* (a pull request's) is stood by a merge, not a rebase, so its signed commits stay as they are: one merge commit of the stand into it, the merge GitHub will see (no .gitattributes merge driver); a conflicted file both sides declare merge=union keeps both sides' records (the stand's, then the branch's additions), any other conflict is refused, and so is a local branch behind its remote copy; --apply moves only the local branch (a fast-forward), sends nothing. --merge or --rebase picks either way on any branch
  stand --push --github-repo o/r [--repo R] [--wip W] [--remote origin] [--github gh] [--apply]   push the stood wip (W, default the checked-out branch; wip/*, or a stood pull request's branch as below): reads origin again (git ls-remote) and refuses, sending nothing, unless it still holds the commit the clone last fetched, that commit is kept on a backup/wip-* branch (stand --apply makes it), and no push policy rule requires a signature for the repository (the compiled policy/push.toml; a rule matches an owner or owner/repo, the most specific wins, and it is checked against --github-repo, the push URL and the name GitHub answers; empathic requires Bobby's; a policy cake cannot read refuses every push); then one push with --force-with-lease on that full commit id, never to a trunk (GitHub's default branch, read now), and origin read back. A remote with no such wip is refused (the first push is yours). A dry run unless --apply; deletes nothing. A branch that is not wip/* (a pull request's, stood by stand --merge) is pushed the same way only as a fast-forward of origin's commit, so no backup is needed; anything else is refused, and where the push policy requires a signature the refusal prints the line the rule's signer signs for it (cake stand <owner/repo> <branch> <old> <new>, carried out by signed-serve)
  pr open --github-repo o/r --head B --title T --body-file F [--base main] [--repo R] [--remote origin] [--github gh] [--apply]   push one plain local branch B (no wip, no trunk) and open a READY pull request from it into --base, with no reviewers or assignees: for a change that is no wip's slice (a lock bump). The push is leased (on no branch, or as a fast-forward of origin's), never to a trunk, never where the push policy requires a signature (by default Empathic); a pull request already open from B is said and nothing is sent. A dry run unless --apply: it prints the push and the pull request, then the --apply line
  stand --all --targets T [--github gh] [--apply] [--json]   stand every wip of the targets file, each on its own: fetch origin in its clone; skip it, saying so, when origin's wip already has its stand (origin/<the plan's trunk>, else origin's default branch) and is one commit on it; else stand --flatten onto it (a wip of more than one commit is flattened even when the stand has not moved) (same proof, tree check and backups); a refusal, predicted conflict (no side ref written), failed tree check or uncommitted change leaves that wip exactly as it was; after a stand, cake sync --apply (with a cake.lock) and cake ice on its plan files, and a failed re-ice puts the plan files and the wip back; then stand --push's steps, leased on the commit just fetched; an Empathic repository is stood and re-iced in the clone and never pushed (the push waits for the owner's signed order). One line per wip; exit 1 when any wip was left untouched, its re-ice failed or its push was refused. A dry run unless --apply
  pr-slice --wip COMMIT --pr-base REF --head REF [--plan PATH] [--base REF]   is a pull request exactly one planned slice, with its intent recorded? the plan (PATH, default cake/live/pr.toml) and the records are read from the pinned wip commit, never from the pull request: an extra or missing hunk, a need of a later slice, no intent record or a wrong one fails; reads only
  recall [--github-repo o/r] [--author LOGIN] [--wip-branch wip/OWNER] [--plan FILE] [--lock FILE] [--github unix:PATH] [--apply --out FILE]   report the author's open PRs as backed (slice or wip), stale, or unbacked. Uses the current cut and exact served head commits. Dry by default. --apply writes an unsigned order for the stale and unbacked PRs, with their exact heads and comments. It never sends the order, closes a PR, or deletes a branch.
  sync [--onto REF] [--apply]   after a landing: mark the slices REF (default the plan's base) has, by content; once the wip is rebased onto REF (cake stand does that), --apply drops them from the plan (keeping open PRs' branches), re-bases it on REF and re-ices; never touches the wip
  bake [--apply] [--only SLICE] [--gate | --gate-cmd CMD] [--no-gate]   (a gate is one check per line, a shell command or a JSON check scoped to the slice's files or lines (cake_core::gate), each run in the slice's tree with a 120s timeout and never writing to it, CAKE_GATE_TIMEOUT overrides; the first failure names the slice and the command and bake writes nothing) the slice branches from the one wip commit (bake never rewrites it): one commit per slice, stacked from the base in plan order, the slice's title and prose as its message, the wip's author at the base's date (same wip + plan = same commits, and a slice the wip leaves alone keeps its commit); --apply points the local branches, nothing is pushed
  fix [--apply] [--cache-dir D] [--no-cache] [--max-rounds N] [--only SLICE]... [--check-timeout SECS] [--gate | --gate-cmd CMD] [--no-gate]   each slice's own check ([meta] check / a slice's own), in plan order, cached (PASS only) by its tree in D (default <git-common-dir>/cake/checks): the first failure gets a verified `cake move`, repeated up to N times; prints the move(s) a dry run, or applies them and re-ices with --apply (only when fixed: a stuck or partial run writes nothing). --only (repeatable) narrows which slice fix searches a fix for; a move's destination always gets its own check regardless. --check-timeout (default 600s) kills a check's whole process group past the deadline. Exits non-zero unless fixed. Never moves a hunk into or out of the fridge.
  ice --check --github-repo o/r --open pulls.json [--stacks stacks.json]   also fails when GitHub drifted from what the cake derives (bodies, titles, bases, draft, assignees, reviewers, labels, stack)
  crumbs  explain why a cake is not iced: the hunks no slice claims
  crumbs --propose   the draft slices those hunks would be, one per intent record (its slice:<id> tag), as text to add to the plan's end; writes and sends nothing
  pr-words BODY.json --issuer URI --issuer-type human|ai [--targets FILE] [--apply]   check a pr-words record and show its line, title and commit message; who wrote it is always said, never assumed; --apply adds the line to the .qual file that has its intent (docs/derived-prs.md)
  names jsonl <file>   convert a legacy qualifier names registry to JSONL on stdout
  names compare --old <jsonl> --new <jsonl> --base <rev> --wip <rev> [--prefix pay.]
                       compare the changed lines reached by each name
  select <name>   read-only: what the named selector cake/selectors/<name>.toml selects over base..wip: its spans, then each changed line inside them (path:+N on the wip, path:-N on the base) with its text; empty is red (shown, exit 0); reuses cake.lock's resolution when nothing it came from changed
  red <kind> <loc> <msg> [--selector <name>]   record what must become true before the code exists: `qualifier record <kind> <loc> <msg>` in a temporary worktree of the base branch (--base, else the plan's [meta] base, else main; a local branch no checkout has), then ONE local commit onto it holding the .qual alone; --selector also writes cake/selectors/<name>.toml into that commit, finding the item at <loc> (path:N or path:N:M; the innermost definition of the grammar's tags query), so its selection is empty at the base (red); refused, nothing recorded, when it cannot name that item; never pushes
  fridge  list the hunks held back in the fridge with the plan's reason
  release-gate --github-repo o/r --sha COMMIT --check NAME... [--on main] [--github gh]   is this exact commit proven for a release? it is on the branch, and the latest GitHub Actions run of every named check on it succeeded: pending, skipped, cancelled or absent is refused; reads only
  list    every hunk with its id, against the base show, move and ice use (--base, else the plan's [meta] base, else main)
  list --query Q   the hunks the hunk query Q picks (jj-verbs' language: changed(path:\"a.txt\", content:\"x\"), added(..), renamed(..), `|` `&` `~`), with their rebase-stable ids; read-only, the plan's selectors play no part
  plan [--github-repo o/r]   draft a cut file from the wip: one slice per top-level directory, each its own PR on the base, chained only where `cake deps` finds one needs another; iced as written. [meta] repo is --github-repo, else origin's on github.com; on an Empathic one Nix stays in the fridge
  plan --from-intents [--github-repo o/r]   derive it from the wip's intent records: one slice per qual, its id the slug of the intent's quality:<slug> tag and its branch quality/<slug> (pr/<slug> on Empathic repositories; an intent with no such tag, or a tag that is not a slice name, refuses the cut), its take the hunks its names' selectors (the target registry, or .qualifier-names.json at the wip commit) reach, a hunk two quals reach refused, a name that reaches nothing refused; cake/selectors names its selects; unreached hunks in the fridge, listed by file and lines; chained by `cake deps`. With no plan file and no --plan, the verbs that read the plan (ice, show, list, bake, serve pr, deps, status ...) use this derived plan; the ones that edit it (sync, fix, move, toss, undo) need the file
  plan --from-pr-records <dir> [--linear] [--never SEL]...   draft it from PR records (NN-<slug>.md Paths blocks, HOLD.md = fridge); leftovers reported; --linear stacks each on the one before, as pr/cut.sh does
  serve pr --github-repo o/r --dry-run | --github gh | --github http://127.0.0.1:PORT   one PR per slice, one native Stack per chain; gh sends to GitHub through the GitHub CLI (gh's own login, or the account a targets file declares for o/r: see where); push the slice branches first
  serve pr ... --expect-plan SHA256   serve only if the requests hash to SHA256 (the dry run prints it as plan sha256): an approval names exactly what is sent
  serve pr ... --only SLICE   serve just that slice of the whole plan (repeatable); it keeps its n/m place
  serve pr ... --derived-only   serve only the slices whose title and body are derived (no outcome, prose or body in the cut) and name the ones held back, instead of refusing the whole plan; `cake watch` passes it
  serve pr ... --update [--open pulls.json] [--stacks stacks.json] [--remote R] [--bodies]   onto what is already open: keep each slice's open PR (PATCH what differs), name every difference; --remote compares each slice's tree with R/<branch>; titles and bodies are derived from the commits and the cut
  show    the whole cake: every owner with its hunks, each selecting slice's pressure against the lock, and whether it is iced
  move <path#id> <owner|fridge>   send one hunk elsewhere; re-ices, and leaves the plan alone if it would not be iced
  show --foryou | --fridge   the stale slices (oldest first, with land / fridge / toss), or the fridge and how long it has been there
  toss <slice|fridge> [--apply]   throw a slice away on purpose: a dry run says what goes; --apply takes it out of the plan and logs it (cake.oplog)
  undo    put back the last toss
  new --from-pop <dir> [--wip REV] [--out plan.toml] [--github-repo o/r]   a pop's work becomes its own cake: a plan drafted on the pop's stand; refused if it edited a stick file. [meta] repo as `plan` writes it; on an Empathic one Nix stays in the fridge
  (clock: --now <unix seconds> for reproducible output)
every verb but unpin, signed-serve, claims serve, delegation and serve ui takes --json: one JSON value on stdout (the same data the text shows); the exit status is unchanged";

/// Other names for verbs, as (alias, verb): the names the verbs had first, beside the words of
/// the cake flow on `/how`, so both keep working. (`cut` is not here: it is to become today's
/// `bake --apply`, per the design note.)
pub(crate) const VERB_ALIASES: &[(&str, &str)] = &[("pin", "plate"), ("unpin", "unplate")];

/// A wip's live cut file, where `cake where` looks first in the tree: its lock is beside it.
const LIVE_CUT: &str = "cake/live/pr.toml";

/// The cut file `--plan` defaults to, the first that is there of `cake/live/pr.toml` (a wip's
/// live plan), `cake/slice/cut.toml` and its first name `cake/slice/pr.toml`, in the order
/// `cake where` finds them; none there names `cake/slice/cut.toml`. Relative, like every
/// default path, to where cake runs.
fn default_cut() -> &'static str {
    const CUT: &str = "cake/slice/cut.toml";
    const FIRST: &str = "cake/slice/pr.toml";
    [LIVE_CUT, CUT, FIRST]
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())
        .unwrap_or(CUT)
}

/// Why a plan file found in the tree is refused: the plan is derived, never typed.
fn plan_file_refused(path: &str) -> String {
    format!(
        "{path}: plan files are gone, so cake does not read it: delete it, and write the plan as quality quals (an intent record on a name: `qualifier record intent <capability.facet> \"<why>\"`) and their selectors in .qualifier-names.json instead; cake derives every slice from them"
    )
}

/// The lock `--lock` defaults to: `cake.lock`, or `cake/live/cake.lock` beside the live plan when
/// that plan is the one `--plan` defaulted to.
fn default_lock(args: &[String]) -> &'static str {
    if !args.iter().any(|a| a == "--plan") && default_cut() == LIVE_CUT {
        "cake/live/cake.lock"
    } else {
        "cake.lock"
    }
}

/// The cut file's text; one that cannot be read is named, with how to name another.
fn read_plan(plan: impl AsRef<std::path::Path>) -> Result<String> {
    use anyhow::Context;
    let plan = plan.as_ref();
    std::fs::read_to_string(plan).with_context(|| {
        format!(
            "reading the cut file {} (give another with --plan, or run cake where from the wip's checkout)",
            plan.display()
        )
    })
}

/// The GitHub base for a verb whose `--github` defaults to `gh`: the flag, else `CAKE_GITHUB`,
/// else `gh` ([`cake_gh::client::base`]).
fn github_base(args: &[String]) -> String {
    let flag = args
        .iter()
        .position(|a| a == "--github")
        .and_then(|i| args.get(i + 1));
    cake_gh::client::base(flag.map(String::as_str))
}

fn arg(args: &[String], flag: &str, default: &str) -> String {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| default.to_string())
}

/// Refuse `flag` given with nothing after it, or with an empty value (`--expect-plan "$SHA"`
/// with SHA unset). For a flag that gates or narrows a send, [`arg`]'s default is the open
/// position: no `--expect-plan` is "no gate", no `--only` is "every slice". A flag that is there
/// but empty must not read as a flag that is not there.
fn valued(args: &[String], flag: &str) -> Result<()> {
    for (i, a) in args.iter().enumerate() {
        if a == flag && args.get(i + 1).is_none_or(|v| v.is_empty()) {
            bail!("{flag} is given without a value; nothing was done");
        }
    }
    Ok(())
}

/// What the plan bakes each slice to at one wip: cake/slice's tree check (cake-gh proof.rs). A
/// served head passes only when its tree is the one baked here for the slice its trailer names.
struct Bakes {
    repo: PathBuf,
    /// the wip's full commit id
    wip: String,
    baked: Vec<cake_core::bake::Baked>,
}

impl Bakes {
    /// Bake (in the object store only) every slice of the iced plan at `wip`.
    fn new(repo: &std::path::Path, base: &str, wip: &str, cut: &Cut, iced: &lock::Lock) -> Result<Bakes> {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["rev-parse", "--verify", &format!("{wip}^{{commit}}")])
            .output()?;
        if !o.status.success() {
            bail!("the wip {wip} is not a commit in {}", repo.display());
        }
        let wip = String::from_utf8_lossy(&o.stdout).trim().to_string();
        let baked = cake_core::bake::bake(repo, base, &wip, cut, iced, |id| cake_gh::head_of(cut, id), None, None)?;
        Ok(Bakes { repo: repo.to_path_buf(), wip, baked })
    }

    /// The plan at `plan`, iced at `wip`, baked.
    fn of_plan(repo: &std::path::Path, plan: &str, base: Option<&str>, wip: &str) -> Result<Bakes> {
        let text = read_plan(plan)?;
        let cut = Cut::parse(&text)?;
        let base = base.unwrap_or(cut.meta.base.as_deref().unwrap_or("main")).to_string();
        let iced = lock::ice(repo, &base, wip, &text, &cut).map_err(|why| {
            anyhow::anyhow!("the plan is not iced at {wip}, so no head can be checked against it: {}", why.join("; "))
        })?;
        Bakes::new(repo, &base, wip, &cut, &iced)
    }

    /// The head `head`, whose tree is `tree`, against slice `slice`.
    fn check(&self, slice: &str, tree: &str, head: &str) -> cake_gh::proof::Tree {
        use cake_gh::proof::Tree;
        let (slice, wip) = (slice.to_string(), self.wip.clone());
        match self.baked.iter().find(|b| b.slice == slice) {
            None => Tree::NotPlanned { slice, wip },
            Some(b) if b.tree == tree => Tree::Same { slice, wip },
            Some(b) => Tree::Differs { paths: self.paths(&b.tree, tree, head), slice, wip },
        }
    }

    /// What `cake/type` is decided from for a head whose tree check gave `t` (None: the head names
    /// no one slice). The claim is read from the slice's intent in `records` (the wip's quals) first;
    /// only a docs or test claim on a head that is its baked slice is then checked against the
    /// slice's diff, with the registry `target` names.
    fn kind(&self, target: &str, t: Option<&cake_gh::proof::Tree>, records: &Result<Vec<cake_core::qual::Record>, String>) -> cake_gh::proof::Type {
        use cake_gh::proof::{Tree, Type};
        let (slice, same) = match t {
            None => return Type::Unread("its head names no one slice".into()),
            Some(Tree::NotPlanned { slice, .. }) => return Type::Unread(format!("the plan has no slice {slice}")),
            Some(Tree::Same { slice, .. }) => (slice, true),
            Some(Tree::Differs { slice, .. }) => (slice, false),
        };
        let records = match records {
            Ok(r) => r,
            Err(e) => return Type::Unread(format!("the quals could not be read: {e}")),
        };
        let Some(b) = self.baked.iter().find(|b| b.slice == *slice) else {
            return Type::Unread(format!("the plan has no slice {slice}"));
        };
        let units = match cake_core::tree::units(&self.repo, &b.parent, &b.commit) {
            Ok(u) => u,
            Err(e) => return Type::Unread(format!("the slice's diff could not be read: {e:#}")),
        };
        let mut files: Vec<String> = units.iter().map(|u| u.path.clone()).collect();
        files.dedup();
        let Some(claim) = cake_core::qual::slice_claim(slice, &files, records) else {
            return Type::Unread(format!("slice {slice} has no intent"));
        };
        let Some(change) = claim.change.clone() else {
            return Type::NoClaim { intent: claim.intent };
        };
        if cake_core::change::domain_of(&change).is_some() && !same {
            return Type::Unchecked { change, why: "the head is not the baked slice".into() };
        }
        match cake_core::change::prove_units(&self.repo, Some(target), &claim, &b.parent, &b.commit, &units) {
            Ok(proof) => Type::Claimed { change, proof },
            Err(e) => Type::Unchecked { change, why: format!("{e:#}") },
        }
    }

    /// The paths that differ between the baked tree and the head's. The head may not be in this
    /// clone yet: it is fetched from origin (a read). Empty when it cannot be.
    fn paths(&self, want: &str, tree: &str, head: &str) -> Vec<String> {
        let git = |a: &[&str]| {
            std::process::Command::new("git").arg("-C").arg(&self.repo).args(a).output().ok().filter(|o| o.status.success())
        };
        if git(&["cat-file", "-e", &format!("{tree}^{{tree}}")]).is_none() {
            let _ = git(&["fetch", "-q", "--no-tags", "origin", head]);
        }
        git(&["diff-tree", "-r", "--name-only", want, tree])
            .map(|o| String::from_utf8_lossy(&o.stdout).lines().map(str::to_string).collect())
            .unwrap_or_default()
    }
}

/// Prove each pull request (cake-gh proof.rs) against what `bakes` baked, and, unless `dry`, post
/// its `cake/slice` and `cake/type` statuses. One line per status, to `say`; returns how many pull
/// requests failed a proof (a pending `cake/type` is not a failure).
fn prove_prs(
    url: &str,
    repo: &str,
    prs: &[u64],
    dry: bool,
    bakes: &Bakes,
    say: &mut dyn FnMut(&str),
) -> Result<usize> {
    let mut failed = 0;
    // the claims are the wip's intents, read once, before any slice's diff
    let records = cake_core::qual::read(&bakes.repo, &bakes.wip).map_err(|e| format!("{e:#}"));
    for &n in prs {
        let mut seen = None;
        let (p, status) = cake_gh::proof::prove(
            &mut |r| cake_gh::client::send(url, r),
            repo,
            n,
            &mut |slice, tree, head| {
                let t = bakes.check(slice, tree, head);
                seen = Some(t.clone());
                Ok(t)
            },
        )?;
        let typed = cake_gh::proof::status_type(repo, &p.head, &bakes.kind(repo, seen.as_ref(), &records));
        let head = &p.head[..p.head.len().min(12)];
        let posted = if dry { "not posted (dry run)" } else { "posted" };
        let mut fails = false;
        for (context, status) in [(cake_gh::proof::CONTEXT, &status), (cake_gh::proof::TYPE_CONTEXT, &typed)] {
            let state = status.body["state"].as_str().unwrap_or("");
            let why = status.body["description"].as_str().unwrap_or("");
            // cake/slice must succeed; cake/type fails only on a claim the diff breaks
            fails |= if context == cake_gh::proof::CONTEXT { state != "success" } else { state == "failure" };
            if !dry {
                let (code, reply) = cake_gh::client::send(url, status)?;
                if code >= 300 {
                    bail!("{repo}#{n}: posting {context} answered {code}: {reply}");
                }
            }
            say(&format!("{repo}#{n} {head}: {context} {state}: {why} ({posted})"));
        }
        if fails {
            failed += 1;
        }
    }
    Ok(failed)
}

/// Append one line to a file (the op log is append-only).
fn append_line(path: &str, line: &str) -> Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(f, "{line}")?;
    Ok(())
}

/// `origin/main` -> `main`: the branch a remote-tracking ref `r` names, when `refs/remotes/<r>`
/// exists (so `r` is a ref git has, not a branch name GitHub has).
fn remote_branch(repo: &std::path::Path, r: &str) -> Option<String> {
    tree::tree_of(repo, &format!("refs/remotes/{r}"))?;
    r.split_once('/').map(|(_, b)| b.to_string())
}

/// The repository `cake plan` drafts for, written as `[meta] repo`: `--github-repo` when given,
/// else the repository origin's URL names on github.com. `None` when neither names one: the plan
/// then has no repository, and no repository's rule (Empathic's Nix in the fridge) applies.
fn plan_repo(args: &[String], repo: &std::path::Path) -> Option<String> {
    let given = arg(args, "--github-repo", "");
    if !given.is_empty() {
        return Some(given);
    }
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()?;
    if !o.status.success() {
        return None;
    }
    wip_push::github_name(String::from_utf8_lossy(&o.stdout).trim())
}

/// `text` with its slices chained where `cake deps` finds that one needs another
/// ([`cake_core::plan::chain_by_deps`]), until no new edge is found; with the edges made.
fn chain(
    repo: &std::path::Path,
    base: &str,
    wip: &str,
    us: &[cake_core::diff::Unit],
    mut text: String,
) -> Result<(String, Vec<(String, String)>)> {
    let mut chained: Vec<(String, String)> = vec![];
    loop {
        let c = Cut::parse(&text)?;
        let owned = match resolve(us, &c) {
            Ok(o) => o,
            Err(_) => break,
        };
        let ds = lock::dependencies(repo, base, wip, &c, us, &owned)?;
        let (next, made) = cake_core::plan::chain_by_deps(&text, &ds)?;
        if made.is_empty() {
            break;
        }
        text = next;
        chained.extend(made);
    }
    Ok((text, chained))
}

/// The plan of a wip with no plan file: [`cake_core::plan::from_intents`] over base..wip, the
/// wip's intent records and the target's names registry, with selectors resolved at the wip's
/// commit. A `selector:` tag may also name a selector in `cake/selectors/*.toml`.
/// The plan carries `[meta] trunk` on a remote-tracking base and is chained by `cake deps`.
fn derived_plan(
    repo: &std::path::Path,
    base: &str,
    wip: &str,
    gh_repo: Option<&str>,
) -> Result<(String, cake_core::plan::IntentReport, Vec<(String, String)>)> {
    derived_plan_only(repo, base, wip, gh_repo, None)
}

/// [`derived_plan`], or with `only` one quality's: its intent records (tagged `quality:<only>`) and
/// the names they cite, every other record and name left out, so its hunks are what its own
/// selectors reach and everything else is fridge (`cake cut --only`).
fn derived_plan_only(
    repo: &std::path::Path,
    base: &str,
    wip: &str,
    gh_repo: Option<&str>,
    only: Option<&str>,
) -> Result<(String, cake_core::plan::IntentReport, Vec<(String, String)>)> {
    let sha = tree::rev(repo, wip)?;
    let base_sha = tree::rev(repo, base)?;
    let us = tree::units(repo, &base_sha, &sha)?;
    let mut records = cake_core::qual::read(repo, &sha)?;
    if let Some(q) = only {
        let tag = format!("quality:{q}");
        records.retain(|r| r.kind != "intent" || r.tags.iter().any(|t| *t == tag));
        if !records.iter().any(|r| r.kind == "intent") {
            bail!("no intent record carries {tag}");
        }
    }
    let names = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["ls-tree", "--name-only"])
        .arg(format!("{sha}:{}", cake_core::selector::DIR))
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let selectors: Vec<String> = names
        .lines()
        .filter_map(|n| n.strip_suffix(".toml"))
        .map(str::to_string)
        .collect();
    // resolve the target registry's selectors at the commit the plan names
    let (base_names, mut names) = cake_core::names::resolve_for_cut(gh_repo, repo, &base_sha, &sha)?;
    if only.is_some() {
        let cited: Vec<&str> = records
            .iter()
            .filter(|r| r.kind == "intent")
            .map(|r| r.file.as_str())
            .collect();
        names.retain(|n, _| {
            cited
                .iter()
                .any(|c| n == c || n.starts_with(&format!("{c}.")))
        });
    }
    let base_has = |w: &std::collections::BTreeSet<String>| tree::words_at(repo, &base_sha, w);
    let (t, rep) = cake_core::plan::from_intents_at(
        &us,
        &records,
        base,
        gh_repo,
        &selectors,
        &names,
        &base_names,
        &sha,
        &base_has,
    )?;
    let trunk = if base == "main" {
        None
    } else {
        remote_branch(repo, base)
    };
    let text = match trunk {
        Some(branch) => cake_core::plan::set_trunk(&t, base, &branch),
        None => t,
    };
    // a stack the quals declare (`after:`) is kept as declared: `cake deps` does not re-chain it
    let (text, chained) = if rep.stack.is_empty() {
        chain(repo, base, wip, &us, text)?
    } else {
        (text, vec![])
    };
    Ok((text, rep, chained))
}

/// What a dry run of a derived plan says beside it, one line each, to stderr.
fn say_derived(rep: &cake_core::plan::IntentReport, chained: &[(String, String)]) {
    for (id, intents) in &rep.slices {
        eprintln!("slice {id}: from intent {}", intents.join(", "));
    }
    for (s, on) in chained {
        eprintln!("chained: {s} stands on {on} (cake deps: it needs it)");
    }
    for (s, on) in &rep.stack {
        eprintln!("stacked: {s} stands on {on} (after:{on})");
    }
    for (s, l) in &rep.followed {
        eprintln!("followed: {l} to {s} (a new symbol it names)");
    }
    for (s, n, f, a, b) in &rep.regions {
        eprintln!("  {s}: {n} is {f}:{a}-{b}");
    }
    for m in &rep.matches {
        eprintln!(
            "  {} selector {}: {}:{}-{}",
            m.name, m.selector_index, m.file, m.start_line, m.end_line
        );
    }
    for (name, file) in &rep.shared_data {
        eprintln!("  {name}: shared data: {file}");
    }
    for (id, intents) in &rep.no_hunks {
        eprintln!(
            "no hunks: {id} (intent {}): its names' places meet no change",
            intents.join(", ")
        );
    }
    for l in &rep.fridge_lines {
        eprintln!("fridge: {l} (no selector reaches it)");
    }
    for (s, n) in &rep.undefined_selectors {
        eprintln!(
            "selector not defined: {s}: {n} (no {}/{n}.toml)",
            cake_core::selector::DIR
        );
    }
    eprintln!(
        "fridge: {} hunk selector(s) no selector reaches",
        rep.fridge.len()
    );
}

/// The slices whose step tree in the lock is the one before it (the base's, for the first): they
/// add nothing, so they have no PR to open (a slice emptied by `cake move`, say).
fn empty_slices(repo: &std::path::Path, base: &str, iced: &lock::Lock) -> Result<Vec<String>> {
    let mut prev = tree::tree_of(repo, base);
    let mut out = vec![];
    for s in &iced.steps {
        if s.owner == "fridge" {
            continue;
        }
        if prev.as_deref() == Some(s.tree.as_str()) {
            out.push(s.owner.clone());
        }
        prev = Some(s.tree.clone());
    }
    Ok(out)
}

/// The operator's agent names: `agent_names` of every targets file. Words that hold one stay private.
fn agent_names(args: &[String]) -> Result<Vec<String>, String> {
    #[derive(serde::Deserialize)]
    struct Names {
        #[serde(default)]
        agent_names: Vec<String>,
    }
    let mut names = vec![];
    for f in targets_of(args) {
        let t: Option<Names> = std::fs::read_to_string(&f).ok().and_then(|t| toml::from_str(&t).ok());
        let t = t.ok_or_else(|| format!("{}: its agent_names cannot be read", f.display()))?;
        names.extend(t.agent_names.into_iter().filter(|n| !n.trim().is_empty()));
    }
    if names.is_empty() {
        return Err("no agent names to check its words against: the operator's targets file needs `agent_names = [\"...\"]` above its first `[[...]]` table".into());
    }
    Ok(names)
}

/// [`derived_wants`] in a repository with typed words (`cake_core::words`): each slice's title,
/// description and squash message are views of its one checked pull request. Why a slice is held
/// goes to stderr.
fn typed_wants(
    repo: &std::path::Path,
    house: &cake_core::words::House,
    facts: &[cake_core::derive::Facts],
    mut ws: cake_gh::Wants,
    records: &[cake_core::qual::Record],
    args: &[String],
) -> Result<(cake_gh::Wants, Vec<String>)> {
    let names = agent_names(args);
    let mut held = vec![];
    for w in &mut ws.list {
        let f = facts
            .iter()
            .find(|f| f.slice == w.slice)
            .ok_or_else(|| anyhow::anyhow!("{}: no slice tree in the lock", w.slice))?;
        let files: Vec<String> = f.files.iter().map(|f| f.path.clone()).collect();
        let place = cake_core::derive::Place {
            n: w.n,
            m: w.m,
            into: w.base.clone(),
            above: w.above.clone(),
        };
        let made: Result<_, String> = (|| {
            let (text, pins) = house.pinned(repo, &w.slice, &files, records)?;
            if text.names_an_agent(names.as_ref().map_err(String::clone)?) {
                return Err("its words name an agent".into());
            }
            let object = house.pull_request(&w.slice, &text, &place)?;
            Ok((text, pins, object))
        })();
        // GitHub's own labels stay, and `cake` is added
        w.labels = None;
        match made {
            Ok((text, pins, object)) => {
                w.body = cake_core::words::description(&object);
                w.commit = Some(text.commit());
                w.title = text.title;
                w.pins = pins.iter().map(|p| format!("{}@{}", p.id, p.sha)).collect();
                w.object = Some(object);
            }
            Err(why) => {
                eprintln!("held: {}: {why}", w.slice);
                (w.title, w.body) = (String::new(), String::new());
                w.held = Some(why);
                held.push(w.slice.clone());
            }
        }
    }
    Ok((ws, held))
}

/// Every slice's PR, and the slices held (no intent record). A slice with an intent record on its
/// files is rendered from its qualifier records and selectors (`cake_core::qual`); a held one has
/// no title or body, and `serve pr` never sends it.
fn derived_wants(
    repo: &std::path::Path,
    base: &str,
    wip: &str,
    cut: &Cut,
    iced: &lock::Lock,
    args: &[String],
) -> Result<(cake_gh::Wants, Vec<String>)> {
    use cake_core::derive;
    let mut ws = cake_gh::wants(cut)?;
    let mut records = cake_core::qual::read(repo, wip)?;
    let steps: Vec<(String, String)> = iced
        .steps
        .iter()
        .map(|s| (s.owner.clone(), s.tree.clone()))
        .collect();
    let facts = derive::facts(repo, base, wip, &steps)?;
    if let Some(house) = cake_core::words::House::read(repo, base, wip)? {
        return typed_wants(repo, &house, &facts, ws, &records, args);
    }
    // `--intents <map.json>`: each slice's intent from the cycles (its skill-tree node), for the
    // `--github-repo` repo's slices (every repo's without one)
    let map = arg(args, "--intents", "");
    if !map.is_empty() {
        let text = std::fs::read_to_string(&map).map_err(|e| anyhow::anyhow!("read {map}: {e}"))?;
        records.extend(cake_core::qual::from_cycle_map(
            &text,
            &arg(args, "--github-repo", ""),
        )?);
    }
    let mut held: Vec<String> = vec![];
    // a slice that selects shows its selectors and what changed since the last serve: the
    // pressure against the lock on disk (`--lock`), the last iced state
    let (cut, pressure) = if cut.slices.iter().any(|s| !s.selects.is_empty()) {
        let last = std::fs::read_to_string(arg(args, "--lock", default_lock(args)))
            .ok()
            .and_then(|t| lock::Lock::parse(&t).ok());
        let us = tree::units(repo, base, wip)?;
        let cut = selector::attached(cut, repo, base, wip, Some(&us), last.as_ref())?;
        let p = cake_core::pressure::of(&us, &cut, last.as_ref());
        (cut, p)
    } else {
        (
            std::borrow::Cow::Borrowed(cut),
            cake_core::pressure::Pressure::default(),
        )
    };
    let cut: &Cut = &cut;
    for w in &mut ws.list {
        let f = facts
            .iter()
            .find(|f| f.slice == w.slice)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("{}: no slice tree in the lock", w.slice))?;
        let s = cut
            .slices
            .iter()
            .find(|s| s.id == w.slice)
            .expect("wants come from the cut");
        let f = &f;
        // a slice with an intent record is rendered from its qualifier records and selectors
        // alone: no plan text, no commit message
        let place = derive::Place {
            n: w.n,
            m: w.m,
            into: w.base.clone(),
            above: w.above.clone(),
        };
        let mut sel = cake_core::qual::Selected {
            selectors: vec![],
            matches: cut.matches.get(&w.slice).cloned().unwrap_or_default(),
            pressure: pressure
                .rows
                .iter()
                .filter(|r| r.slice == w.slice)
                .cloned()
                .collect(),
        };
        for n in &s.selects {
            if let Some(x) = cut.selections.get(n) {
                let file = selector::Selector::load(&selector::dir(repo), n)?;
                sel.selectors.push((file, x.resolution.clone()));
            }
        }
        if let Some(r) = cake_core::qual::render(&w.slice, &s.take, &sel, f, &place, &records) {
            // every qual it is derived from is cited as (record id, full commit id), checked
            // against that commit: a derivation is never re-resolved against a moved record
            cake_core::qual::verify_pins(repo, &r.pins)
                .map_err(|e| anyhow::anyhow!("{}: {e:#}", w.slice))?;
            w.title = r.title;
            // The body cites the first intent by short record id and pin. Keep the full pins
            // alongside the signed body for verification.
            w.body = derive::sign(r.body);
            w.pins = r.pins.iter().map(|p| format!("{}@{}", p.id, p.sha)).collect();
            w.labels = Some(r.labels);
            continue;
        }
        // no intent record: nothing to derive its fields from, so it has none and is never sent
        // (no plan text, no commit message stands in)
        held.push(w.slice.clone());
        w.title = String::new();
        w.body = String::new();
    }
    Ok((ws, held))
}

/// The void list read now, with its path (`CAKE_VOID_APPROVALS`, default
/// `~/.lobby/ops/cake-home/VOID_APPROVALS`); one that cannot be read refuses (`accept::void_list`).
fn approval_void_list() -> Result<(String, String)> {
    let named = std::env::var("CAKE_VOID_APPROVALS").ok();
    let path = named.clone().unwrap_or_else(|| {
        format!(
            "{}/.lobby/ops/cake-home/VOID_APPROVALS",
            std::env::var("HOME").unwrap_or_default()
        )
    });
    let void = accept::void_list(&path, named.is_some())?;
    Ok((path, void))
}

/// Every program and file a pay push uses, fixed here and nowhere else, from the password
/// database and fixed directories only: no environment variable (HOME, PATH, XDG_*, CHITIN_*,
/// CAKE_*) moves any of them.
struct PayPlaces {
    /// the login's home, from the password database
    home: PathBuf,
    git: PathBuf,
    ssh: PathBuf,
    chitin: PathBuf,
    ssh_config: PathBuf,
    known_hosts: PathBuf,
    /// chitin's default state directory under that home, passed to chitin explicitly
    chitin_state: PathBuf,
    /// the default void list; a missing one is an empty list, as when no path is named
    void_list: PathBuf,
    /// where each push's private repository is made, mode 0700
    scratch: PathBuf,
}

impl PayPlaces {
    fn resolve() -> Result<Self> {
        let (home, _user) = passwd_home()?;
        let tool = |name: &str| pinned_tool(&home, name);
        Ok(PayPlaces {
            git: tool("git")?,
            ssh: tool("ssh")?,
            chitin: tool("chitin")?,
            ssh_config: home.join(".ssh/config"),
            known_hosts: home.join(".ssh/known_hosts"),
            chitin_state: home.join(".local/state/chitin"),
            void_list: home.join(".lobby/ops/cake-home/VOID_APPROVALS"),
            scratch: home.join(".cache/cake/box-push"),
            home,
        })
    }

    fn describe(&self) -> String {
        format!(
            "git {}, ssh {} -F {} with known hosts {}, chitin {} with HOME {} and state {}, void list {}, scratch {}",
            self.git.display(),
            self.ssh.display(),
            self.ssh_config.display(),
            self.known_hosts.display(),
            self.chitin.display(),
            self.home.display(),
            self.chitin_state.display(),
            self.void_list.display(),
            self.scratch.display()
        )
    }
}

/// The login's home directory and user name from the password database (`getpwuid_r` for the
/// real uid), never from `HOME` or `USER`.
fn passwd_home() -> Result<(PathBuf, String)> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    // SAFETY: getuid has no preconditions
    let uid = unsafe { libc::getuid() };
    // SAFETY: an all-zero passwd is a valid value of a plain C struct; getpwuid_r fills it
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    let mut buf = vec![0 as libc::c_char; 64 * 1024];
    // SAFETY: pw, buf (of the length given) and found outlive the call
    let rc = unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut found) };
    anyhow::ensure!(
        rc == 0 && !found.is_null() && !pw.pw_dir.is_null() && !pw.pw_name.is_null(),
        "uid {uid} has no password entry (getpwuid_r returned {rc}); a pay push finds nothing from HOME"
    );
    // SAFETY: getpwuid_r succeeded, so both are NUL-terminated strings inside buf
    let (dir, name) = unsafe { (CStr::from_ptr(pw.pw_dir), CStr::from_ptr(pw.pw_name)) };
    let home = PathBuf::from(OsStr::from_bytes(dir.to_bytes()));
    anyhow::ensure!(
        home.is_absolute(),
        "uid {uid}'s home {} is not an absolute path",
        home.display()
    );
    let user = name
        .to_str()
        .context("the login name is not UTF-8")?
        .to_string();
    anyhow::ensure!(
        !user.is_empty() && !user.contains('/'),
        "uid {uid}'s login name {user:?} cannot name a directory"
    );
    Ok((home, user))
}

/// `name` at one exact path, `<home>/.nix-profile/bin/<name>` (the home from the password
/// database), canonicalized so the run holds the program itself rather than a link that could be
/// repointed mid-run. There is no list and no fallback, and PATH is never read: a missing one is
/// refused. On macOS `/usr/bin/git` is the Xcode shim, which picks a git at run time, so no system
/// directory stands in. These run on this machine; the box's side of the push is its own git.
fn pinned_tool(home: &std::path::Path, name: &str) -> Result<PathBuf> {
    let p = home.join(".nix-profile/bin").join(name);
    anyhow::ensure!(
        p.is_file(),
        "no {name} at {}; a pay push takes no other place and looks nothing up on PATH",
        p.display()
    );
    p.canonicalize()
        .with_context(|| format!("cannot resolve {}", p.display()))
}

/// The approval `id`, refused when it is in the void list (`CAKE_VOID_APPROVALS`, default
/// `~/.lobby/ops/cake-home/VOID_APPROVALS`: one id prefix per line, `#` comments) before and after
/// it resolves: an approval given by mistake or superseded lands nothing, though its signature verifies.
/// A list that cannot be read refuses every approval (`accept::void_list`).
fn approval(
    chitin: &str,
    state: &std::path::Path,
    id: &str,
    signers: &[&str],
) -> Result<accept::Approval> {
    let (path, void) = approval_void_list()?;
    accept::not_void(&void, &path, id)?;
    let ap = accept::approval(chitin, state, id, signers)?;
    accept::not_void(&void, &path, &ap.msg_id)?;
    Ok(ap)
}

/// After a squash landed `landed_to`: the PRs above it in the chain, each put back on the one
/// below it (the trunk for the first) as itself (`tree::reparent_onto`), pushed with a lease to
/// `--remote` (default origin). GitHub merges a retargeted PR against the pre-squash base, so a
/// slice editing the lines the landed one edited conflicts though nothing differs (home #895,
/// 2026-10-29). Stops at the first PR whose parent's tree is not the one below's: that is the
/// author's rebase. Plan shas and approvals do not move: they never name commit ids. GitHub is
/// asked through `client` (the landing's).
fn restack_after(
    repo: &std::path::Path,
    args: &[String],
    client: &cake_gh::client::Client,
    trunk: &str,
    open: &[cake_gh::Pr],
    steps: &[cake_gh::land::Step],
    landed_to: Option<u64>,
) -> Result<usize> {
    use cake_core::tree::{reparent_onto, rev};
    let remote = arg(args, "--remote", "origin");
    let above: Vec<&cake_gh::Pr> = steps
        .iter()
        .skip_while(|s| s.pr != landed_to)
        .skip(1)
        .map_while(|s| open.iter().find(|p| Some(p.number) == s.pr))
        .collect();
    if above.is_empty() {
        return Ok(0);
    }
    let git = |a: &[&str]| -> Result<()> {
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(a)
            .status()?;
        if !st.success() {
            bail!("git {}", a.join(" "));
        }
        Ok(())
    };
    let mut refs = vec![format!("+refs/heads/{trunk}:refs/remotes/{remote}/{trunk}")];
    refs.extend(
        above
            .iter()
            .map(|p| format!("+refs/heads/{0}:refs/remotes/{remote}/{0}", p.head)),
    );
    let mut fetch = vec!["fetch", "-q", remote.as_str()];
    fetch.extend(refs.iter().map(String::as_str));
    git(&fetch)?;
    let mut onto = rev(repo, &format!("{remote}/{trunk}"))?;
    // the trunk as GitHub names it now, read before anything is pushed: unread, nothing is
    let default = client.default_branch(&arg(args, "--github-repo", ""))?;
    let trunks = cake_core::trunk::trunks(repo, &remote, trunk, &default)?;
    let mut moved = 0;
    for p in above {
        let Some(new) = reparent_onto(repo, &onto, &p.head_sha)? else {
            if rev(repo, &format!("{}^", p.head_sha)).ok().as_deref() == Some(onto.as_str()) {
                onto = p.head_sha.clone();
                continue;
            }
            eprintln!(
                "restack: #{} is not on what landed below it: the author rebases",
                p.number
            );
            break;
        };
        let push = cake_core::trunk::push_args(
            &format!("restack #{}", p.number),
            &cake_core::trunk::Push {
                remote: &remote,
                branch: &p.head,
                lease: &p.head_sha,
                source: &new,
            },
            &trunks,
        )?;
        git(&push.iter().map(String::as_str).collect::<Vec<_>>())?;
        println!(
            "restacked #{} ({}): {} -> {}",
            p.number,
            p.head,
            &p.head_sha[..7.min(p.head_sha.len())],
            &new[..7]
        );
        onto = new;
        moved += 1;
    }
    Ok(moved)
}

/// The pins (`--pins`, default `cake.pins`).
fn pins_now(args: &[String]) -> Result<cake_core::pins::Pins> {
    cake_core::pins::Pins::load(&arg(args, "--pins", "cake.pins"))
}

/// Every slice's branch name.
fn heads_of(cut: &Cut) -> Vec<String> {
    cut.slices
        .iter()
        .map(|s| cake_gh::head_of(cut, &s.id))
        .collect()
}

/// The targets files: every `--targets FILE`, else `$CAKE_TARGETS`, else the serving job's own.
fn targets_of(args: &[String]) -> Vec<PathBuf> {
    let targets: Vec<PathBuf> = args
        .windows(2)
        .filter(|w| w[0] == "--targets")
        .map(|w| PathBuf::from(&w[1]))
        .collect();
    if targets.is_empty() {
        locate::default_targets()
    } else {
        targets
    }
}

/// The client a verb sends with for `gh_repo` through `url` (`--github`): with `gh` and an account
/// declared for the repository in a targets file (account.rs), one that acts as that account, its
/// line on stderr; else gh's own login, or the fakehub. A declared account cake has no token for
/// is an error, never gh's own login.
fn github_client(args: &[String], url: &str, gh_repo: &str) -> Result<cake_gh::client::Client> {
    if url != "gh" || gh_repo.is_empty() {
        return Ok(cake_gh::client::Client::ambient(url));
    }
    let Some(d) = account::declared(gh_repo, &targets_of(args))? else {
        return Ok(cake_gh::client::Client::ambient(url));
    };
    let acting = account::resolve(gh_repo, &d, &account::Stores)?;
    eprintln!("{}", acting.line());
    acting.client()
}

/// One GET through `client` (gh, or a fakehub): the JSON body of a 2xx.
fn gh_get(client: &cake_gh::client::Client, path: &str) -> Result<serde_json::Value> {
    let (st, v) = client.send(
        &cake_gh::Request {
            method: "GET".into(),
            path: path.into(),
            body: serde_json::Value::Null,
            slice: None,
        },
    )?;
    if st >= 300 {
        bail!("GET {path} -> {st}: {v}");
    }
    Ok(v)
}

/// Stop unless GitHub says that `gh_repo` does not ask for typed words on its `trunk`: neither `wip` nor
/// its base is known here to ask. What GitHub does not answer is not a no.
fn untyped_on_github(client: &cake_gh::client::Client, gh_repo: &str, trunk: &str, wip: &str) -> Result<()> {
    let config = cake_core::words::CONFIG;
    let path = format!("/repos/{gh_repo}/contents/{config}?ref={}", cake_gh::read::enc(trunk));
    let answer = client.send_fresh(
        &cake_gh::Request {
            method: "GET".into(),
            path: path.clone(),
            body: serde_json::Value::Null,
            slice: None,
        },
    );
    let said = match answer {
        // a trunk GitHub does not have is a 404 too, with another message
        Ok((404, v)) if v["message"] == "Not Found" => return Ok(()),
        Ok((200..=299, _)) => bail!(
            "{gh_repo} asks for typed words ({config} on {trunk} on GitHub), and {wip} here does not show it: fetch, stand the wip and land from it; nothing was sent"
        ),
        Ok((st, v)) => format!("{st}: {v}"),
        Err(e) => format!("{e:#}"),
    };
    bail!(
        "GitHub gave no answer on whether {gh_repo} asks for typed words, so nothing was sent. This is not about the pull request's own text: try again (GET {path} -> {said})"
    )
}

/// Whether the wip that was iced changes something for `slice`: its step is not the step below it. A plan
/// that takes a path ices on a wip where that path is the base's.
fn has_slice(repo: &std::path::Path, iced: &lock::Lock, slice: &str) -> bool {
    let Some(i) = iced.steps.iter().position(|s| s.owner == slice) else {
        return false;
    };
    let below = match i.checked_sub(1) {
        Some(b) => Some(iced.steps[b].tree.clone()),
        None => tree::tree_of(repo, &iced.base),
    };
    below.is_some_and(|b| b != iced.steps[i].tree)
}

/// Ask the people a slice names only while its open PR's checks pass right now: for each want whose
/// PR is open, ready and has green checks on its head (the branch's required checks included), stop
/// holding its people back. A want with no such PR, or a read with no client (recorded replies),
/// keeps them held, so a PR that is new, pending or failing pings nobody.
fn clear_defer_where_green(
    ws: &mut cake_gh::Wants,
    open: &[cake_gh::Pr],
    client: Option<&cake_gh::client::Client>,
    gh_repo: &str,
    trunk: &str,
) -> Result<()> {
    let Some(c) = client else { return Ok(()) };
    let mut required: Option<Vec<String>> = None;
    for w in ws.list.iter_mut() {
        let Some(p) = open
            .iter()
            .find(|p| p.head == w.head && p.state == "open" && !p.draft && !p.head_sha.is_empty())
        else {
            continue;
        };
        if required.is_none() {
            required = Some(cake_gh::read::required_checks(&serde_json::Value::Array(
                cake_gh::read::get_all(
                    &mut |q: &str| gh_get(c, q),
                    &format!("/repos/{gh_repo}/rules/branches/{}", cake_gh::read::enc(trunk)),
                    None,
                )?,
            )));
        }
        let v = cake_gh::land::check_runs(
            &mut |q: &str| gh_get(c, q),
            &format!("/repos/{gh_repo}/commits/{}/check-runs", p.head_sha),
        )?;
        let checks = cake_gh::land::Checks::from_github(&v)?
            .requiring(&v, required.as_deref().unwrap_or(&[]))?;
        if matches!(checks, cake_gh::land::Checks::Green) {
            w.defer_people = false;
        }
    }
    Ok(())
}

/// One GraphQL read through `client` (as [`gh_get`]): the reply's `data`; a reply with `errors`
/// (GitHub answers those with a 200) is an error.
fn gh_graphql(
    client: &cake_gh::client::Client,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    let (st, v) = client.send(
        &cake_gh::Request {
            method: "POST".into(),
            path: "/graphql".into(),
            body: body.clone(),
            slice: None,
        },
    )?;
    if st >= 300 || v.get("errors").is_some_and(|e| !e.is_null()) {
        bail!("POST /graphql -> {st}: {v}");
    }
    Ok(v["data"].clone())
}

/// One GraphQL read of `cake shop`'s repos through `client` (as [`gh_graphql`]): a reply whose only
/// errors are repos not found still gives its `data` ([`cake_gh::shop::heads_data`]).
fn gh_graphql_heads(
    client: &cake_gh::client::Client,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    let (st, v) = client.send(&cake_gh::Request {
        method: "POST".into(),
        path: "/graphql".into(),
        body: body.clone(),
        slice: None,
    })?;
    if st >= 300 {
        bail!("POST /graphql -> {st}: {v}");
    }
    cake_gh::shop::heads_data(&v)
}

/// What is open on GitHub: recorded replies (`--open`: GET .../pulls?state=open, `--stacks`: GET
/// .../stacks) or, without them, read through `client` (`--github`: gh, or a fakehub) for the
/// branches `heads`. `None` when neither is given.
fn github_state(
    args: &[String],
    client: Option<&cake_gh::client::Client>,
    gh_repo: &str,
    heads: &[String],
) -> Result<Option<(Vec<cake_gh::Pr>, Vec<cake_gh::Stack>)>> {
    let read_json = |flag: &str| -> Result<Option<serde_json::Value>> {
        match arg(args, flag, "").as_str() {
            "" => Ok(None),
            f => Ok(Some(serde_json::from_str(&std::fs::read_to_string(f)?)?)),
        }
    };
    // read from GitHub (gh) or a fakehub (cake_gh::read::fetch)
    let (open, stacks) = match (read_json("--open")?, client) {
        (Some(v), _) => (
            v,
            read_json("--stacks")?.unwrap_or_else(|| serde_json::json!([])),
        ),
        (None, Some(c)) => {
            let (o, s) = cake_gh::read::fetch(&mut |p| gh_get(c, p), gh_repo, heads)?;
            (serde_json::Value::Array(o), serde_json::Value::Array(s))
        }
        (None, None) => return Ok(None),
    };
    let open = cake_gh::flatten(&open)
        .into_iter()
        .map(cake_gh::Pr::from_github)
        .collect::<Result<Vec<_>>>()?;
    let stacks = cake_gh::flatten(&stacks)
        .into_iter()
        .map(cake_gh::Stack::from_github)
        .collect::<Result<Vec<_>>>()?;
    Ok(Some((open, stacks)))
}

fn box_command(args: &[String]) -> Result<()> {
    use anyhow::Context;
    use cake_core::cake_box;

    let words: Vec<_> = args[1..].iter().map(String::as_str).collect();
    if args[0] == "__box-worker" {
        let home = std::env::var_os("HOME").context("cake-box worker needs HOME")?;
        if let Some(status) = cake_box::worker(&PathBuf::from(home).join("out"), &words)? {
            println!("{status}");
        }
        return Ok(());
    }
    if matches!(words.as_slice(), ["--help" | "-h"]) {
        println!("usage: {}", cake_box::USAGE);
        return Ok(());
    }
    let plan = cake_box::plan(&words)?;
    if plan.is_dry_run() {
        println!("{}", serde_json::to_string(plan.argv())?);
        if plan.pay().is_some() {
            match PayPlaces::resolve() {
                Ok(places) => eprintln!("an --apply would use: {}", places.describe()),
                Err(e) => eprintln!("an --apply would refuse: {e:#}"),
            }
        }
    }
    if plan.pay().is_some() && !plan.is_dry_run() {
        // fixed: this directory, the cake-box, Bobby, and the programs and files of
        // PayPlaces; no flag or environment variable changes any of them
        let places = PayPlaces::resolve()?;
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&places.scratch)
                .with_context(|| format!("cannot make {}", places.scratch.display()))?;
        }
        let repo = std::env::current_dir().context("cannot read the current directory")?;
        let tools = cake_box::PayTools {
            git: &places.git,
            ssh: &places.ssh,
            chitin: &places.chitin,
            ssh_config: &places.ssh_config,
            known_hosts: &places.known_hosts,
        };
        let clock = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(u64::MAX, |d| d.as_secs())
        };
        let remote = cake_box::pay_remote();
        let env = cake_box::PayEnv {
            repo: &repo,
            remote: &remote,
            tools: &tools,
            home: &places.home,
            chitin_state: &places.chitin_state,
            scratch: &places.scratch,
            signer: approvers::BOBBY,
            clock: &clock,
        };
        let void_path = places
            .void_list
            .to_str()
            .context("the void list's path is not UTF-8")?;
        let not_void = |id: &str| -> Result<()> {
            let void = accept::void_list(void_path, false)?;
            accept::not_void(&void, void_path, id)
        };
        println!("{}", cake_box::apply_pay_push(&plan, &env, &not_void)?);
        return Ok(());
    }
    plan.execute(|argv| {
        let status = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .status()
            .with_context(|| format!("start {}", argv[0]))?;
        anyhow::ensure!(status.success(), "{} finished with {status}", argv[0]);
        Ok(())
    })
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("box" | "__box-worker")) {
        return box_command(&args);
    }
    let as_json = args.iter().any(|a| a == "--json");
    let repo = PathBuf::from(arg(&args, "--repo", "."));
    let wip = arg(&args, "--wip", "HEAD");
    // the cut file: cake/live/pr.toml, cake/slice/cut.toml or its first name cake/slice/pr.toml, the first there
    let plan = arg(&args, "--plan", default_cut());
    // no `--plan` and no plan file: the plan is derived from the wip's intent records, for the
    // verbs that read it; the ones that edit it (sync, fix, move, toss, undo) still need the file
    let derive = !args.iter().any(|a| a == "--plan");
    let plan_text = {
        let (args, repo, wip, plan) = (args.clone(), repo.clone(), wip.clone(), plan.clone());
        move || -> Result<String> {
            if !derive {
                return read_plan(&plan);
            }
            // a plan file in the tree is a plan typed by hand: refused, never read
            if std::path::Path::new(&plan).is_file() {
                bail!("{}", plan_file_refused(&plan));
            }
            let base = arg(&args, "--base", "main");
            let (text, rep, _) =
                derived_plan(&repo, &base, &wip, plan_repo(&args, &repo).as_deref())?;
            if rep.slices.is_empty() {
                bail!(
                    "no cut file at {plan} and no intent record citing a registry name to derive one from (give one with --plan, record an intent on a registry name with `qualifier record intent <name> \"<why>\"`, or run cake where from the wip's checkout)"
                );
            }
            eprintln!(
                "no plan file: {} slice(s) derived from the wip's intent records (cake plan --from-intents shows how)",
                rep.slices.len()
            );
            Ok(text)
        }
    };
    // a plan file is refused when it carries a static PR value (Cut::load); a derived plan's
    // fields come from the intent records, so it is only parsed
    let cut_of = move |text: &str| -> Result<Cut> { if derive { Cut::parse(text) } else { Cut::load(text) } };
    let load = || -> Result<Cut> { cut_of(&plan_text()?) };
    let base_of = |c: &Cut| arg(&args, "--base", c.meta.base.as_deref().unwrap_or("main"));
    let show = |v: serde_json::Value| println!("{v}");
    // the clock: --now <unix seconds> (tests, reproducible output) or the system time
    let ts: u64 = match args.iter().position(|a| a == "--now") {
        Some(i) => args
            .get(i + 1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| anyhow::anyhow!("--now takes unix seconds"))?,
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs(),
    };
    let lock_file = arg(&args, "--lock", default_lock(&args));
    let prev_lock = || -> Option<lock::Lock> {
        std::fs::read_to_string(&lock_file)
            .ok()
            .and_then(|t| lock::Lock::parse(&t).ok())
    };
    let verb = args
        .first()
        .map(|v| VERB_ALIASES.iter().find(|(a, _)| a == v).map_or(v.as_str(), |(_, to)| to));
    // a verb that changes what GitHub shows asks for a fresh shop snapshot when it ends
    let _ask_shop = shop_refresh::AskOnExit::for_verb(verb, &args);
    match verb {
        Some("batter") if args.get(1).is_some_and(|s| s == "absorb") => {
            let recipe = arg(&args, "--recipe", "absorb.toml");
            let push = arg(&args, "--push-to", "");
            branch_maintenance::absorb(
                &repo, std::path::Path::new(&recipe),
                (!push.is_empty()).then(|| std::path::Path::new(&push)),
                args.iter().any(|a| a == "--apply"), as_json,
            )?;
        }
        Some("tidy") if args.get(1).is_some_and(|s| s == "branches") => {
            branch_maintenance::tidy(&repo, &args, as_json)?;
        }
        Some("pin-ref") => {
            // the commit to keep: the argument right after the verb, else the wip
            let rev = args
                .get(1)
                .filter(|a| !a.starts_with("--"))
                .cloned()
                .unwrap_or_else(|| wip.clone());
            let sha = tree::rev(&repo, &rev)?;
            let remote = arg(&args, "--remote", "origin");
            let r = cake_core::pinref::keep(&repo, &remote, &sha)?;
            if as_json {
                show(json!({"sha": sha, "ref": r, "remote": remote}));
            } else {
                println!("{r} on {remote} keeps {sha}");
            }
        }
        Some("ice") => {
            let text = plan_text()?;
            let cut = cut_of(&text)?;
            let base = base_of(&cut);
            let check = args.iter().any(|a| a == "--check");
            let lock_path = arg(&args, "--lock", default_lock(&args));
            // --check on a wip that only adds commits touching `[fridge] never` paths (the lock
            // committed on top of the wip it names) checks the wip the lock recorded: a lock
            // cannot name the commit that holds it
            let recorded = if check {
                std::fs::read_to_string(&lock_path)
                    .ok()
                    .and_then(|t| lock::Lock::parse(&t).ok())
                    .and_then(|d| lock::iced_below(&repo, &cut, &d, &wip))
            } else {
                None
            };
            let wip = recorded.clone().unwrap_or(wip);
            // named selectors: re-iced, a resolution whose inputs did not change reuses the lock's
            // record; the --check gate re-resolves every one and compares
            let prev = if check { None } else { prev_lock() };
            // the pressure, when a slice selects: each selection against the lock on disk (under
            // --check too); information, except overlap, which resolve refuses as a contest
            let selects = cut.slices.iter().any(|s| !s.selects.is_empty());
            let us = if selects {
                tree::units(&repo, &base, &wip).ok()
            } else {
                None
            };
            let attached =
                selector::attached(&cut, &repo, &base, &wip, us.as_deref(), prev.as_ref());
            let pressure = match (&us, &attached) {
                (Some(us), Ok(c)) => Some(cake_core::pressure::of(us, c, prev_lock().as_ref())),
                _ => None,
            };
            // a refusal: the pressure on stdout and the reasons on stderr, or one JSON object
            let refused = |why: &Vec<String>| {
                if as_json {
                    let mut v = json!({"iced": false, "reasons": why, "written": false});
                    if let Some(p) = &pressure {
                        v["pressure"] = json!(p.rows);
                    }
                    show(v);
                } else {
                    if let Some(p) = &pressure {
                        print!("{}", p.table());
                    }
                    for x in why {
                        eprintln!("{x}");
                    }
                }
            };
            let iced = attached
                .map_err(|e| vec![format!("{e:#}")])
                .and_then(|c| lock::ice(&repo, &base, &wip, &text, &c).map(|l| (c, l)));
            let (cut, now) = match iced {
                Ok(x) => x,
                Err(why) => {
                    refused(&why);
                    bail!("not iced: {} problem(s) (see `cake crumbs`)", why.len());
                }
            };
            if check {
                let disk = std::fs::read_to_string(&lock_path)
                    .map_err(|e| anyhow::anyhow!("not iced: no {lock_path} ({e})"))
                    .and_then(|t| lock::Lock::parse(&t));
                let why = match disk {
                    Ok(d) => lock::stale(&d, &now),
                    Err(e) => vec![e.to_string()],
                };
                if !why.is_empty() {
                    refused(&why);
                    bail!("not iced: {lock_path} is stale or missing (run `cake ice` to re-ice)");
                }
                // pinned slices hold still: same tree, same PR body, until unpinned
                let pins = pins_now(&args)?;
                if !pins.pins.is_empty() {
                    let (ws, _) = derived_wants(&repo, &base, &wip, &cut, &now, &args)?;
                    let held: Vec<(String, String, String)> = ws
                        .list
                        .iter()
                        .map(|w| {
                            let tree = now
                                .steps
                                .iter()
                                .find(|s| s.owner == w.slice)
                                .map(|s| s.tree.clone())
                                .unwrap_or_default();
                            (w.slice.clone(), tree, w.body.clone())
                        })
                        .collect();
                    let why = pins.moved(&held);
                    if !why.is_empty() {
                        for x in &why {
                            eprintln!("{x}");
                        }
                        bail!("a pinned slice moved: {} problem(s)", why.len());
                    }
                }
                // --github-repo with --open (or --github): the served PRs must be what the plan and
                // the repo derive (bodies, titles, bases, draft, assignees, reviewers, labels, stack)
                let gh_repo = arg(&args, "--github-repo", "");
                let url = arg(&args, "--github", "");
                let client = if url.is_empty() || gh_repo.is_empty() {
                    None
                } else {
                    Some(github_client(&args, &url, &gh_repo)?)
                };
                if !gh_repo.is_empty()
                    && let Some((open, stacks)) =
                        github_state(&args, client.as_ref(), &gh_repo, &heads_of(&cut))?
                {
                    let (mut ws, _) =
                        derived_wants(&repo, &base, &wip, &cut, &now, &args)?;
                    cake_gh::render_stack_lines(&mut ws, &open, false);
                    clear_defer_where_green(&mut ws, &open, client.as_ref(), &gh_repo, cut.trunk())?;
                    let drift =
                        cake_gh::plan_update_with(&ws, &gh_repo, &open, &stacks)?.differences;
                    if !drift.is_empty() {
                        if as_json {
                            show(json!({"iced": true, "drift": drift, "written": false}));
                        } else {
                            for d in &drift {
                                eprintln!("drift: {d}");
                            }
                        }
                        bail!(
                            "iced, but GitHub has drifted from the cake: {} difference(s) (`cake serve pr --update` settles them)",
                            drift.len()
                        );
                    }
                }
            } else {
                // a slice keeps the age it had in the last lock; a new one starts now
                let mut stamped = now.clone();
                lock::stamp(&mut stamped, prev_lock().as_ref(), ts);
                std::fs::write(&lock_path, stamped.to_toml())?;
            }
            // slices that cannot both land as they are: a warning, since either may land first
            let mut unchecked = None;
            let clashes = lock::github_conflicts(&repo, &base, &wip, &cut).unwrap_or_else(|e| {
                eprintln!("warning: not checked whether the slices conflict on GitHub: {e:#}");
                unchecked = Some(format!("{e:#}"));
                vec![]
            });
            if !as_json {
                for c in &clashes {
                    eprintln!("{c}");
                }
            }
            if as_json {
                let mut v = json!({
                    "iced": true,
                    "written": !check,
                    "lock": lock_path,
                    "steps": now.steps,
                    "final_tree": now.final_tree,
                });
                if !now.selectors.is_empty() {
                    v["selectors"] = json!(now.selectors);
                }
                if let Some(r) = &recorded {
                    v["lock_iced_on"] = json!(r);
                }
                if let Some(p) = &pressure {
                    v["pressure"] = json!(p.rows);
                }
                if !clashes.is_empty() {
                    v["github_conflicts"] = json!(clashes);
                }
                if let Some(why) = &unchecked {
                    v["github_conflicts_unchecked"] = json!(why);
                }
                show(v);
            } else {
                // each selection, an empty one shown red
                for (name, s) in &cut.selections {
                    println!("selector {name}: {}; {}", s.summary(), s.how());
                }
                if let Some(p) = &pressure {
                    print!("{}", p.table());
                }
                match &recorded {
                    Some(r) => println!(
                        "iced: {} steps (slices + fridge); lock iced on {r}; later commits touch only never paths; {lock_path} matches",
                        now.steps.len()
                    ),
                    None => println!(
                        "iced: {} steps (slices + fridge); tree identical to {wip}; {lock_path} {}",
                        now.steps.len(),
                        if check { "matches" } else { "written" }
                    ),
                }
            }
        }
        Some("crumbs") => {
            let cut = load()?;
            let base = base_of(&cut);
            let us = tree::units(&repo, &base, &wip)?;
            let cut =
                selector::attached(&cut, &repo, &base, &wip, Some(&us), prev_lock().as_ref())?;
            if args.iter().any(|a| a == "--propose") {
                // plan text only: the plan is not written and nothing is served
                let records = cake_core::qual::read(&repo, &wip)?;
                let p = cake_core::unclaimed::propose(&cut, &us, &records);
                if as_json {
                    show(json!(p));
                } else {
                    print!("{}", p.plan);
                    for l in &p.left {
                        eprintln!("left unclaimed: {l}");
                    }
                }
                return Ok(());
            }
            let probs = resolve(&us, &cut).err().unwrap_or_default();
            let crumbs: Vec<String> = probs
                .iter()
                .filter(|p| matches!(p, Problem::Unassigned { .. }))
                .map(|c| c.to_string())
                .collect();
            if as_json {
                show(json!({ "crumbs": crumbs }));
            } else {
                for c in &crumbs {
                    println!("{c}");
                }
            }
            if !crumbs.is_empty() {
                bail!("{} crumb(s)", crumbs.len());
            }
            if !as_json {
                println!("no crumbs");
            }
        }
        Some("names") => match args.as_slice() {
            [_, verb, file] if verb == "jsonl" => {
                let source =
                    std::fs::read_to_string(file).with_context(|| format!("read {file}"))?;
                print!("{}", cake_core::names::to_jsonl(&source)?);
            }
            [_, verb, flags @ ..] if verb == "compare" => {
                let mut values = std::collections::BTreeMap::new();
                for pair in flags.chunks(2) {
                    let [flag, value] = pair else {
                        bail!("{} needs a value", pair[0]);
                    };
                    anyhow::ensure!(
                        matches!(
                            flag.as_str(),
                            "--old" | "--new" | "--base" | "--wip" | "--prefix" | "--repo"
                        ) && !value.starts_with("--")
                            && values.insert(flag.as_str(), value.as_str()).is_none(),
                        "invalid or repeated names compare option {flag}"
                    );
                }
                let required = |flag| {
                    values
                        .get(flag)
                        .copied()
                        .with_context(|| format!("names compare requires {flag}"))
                };
                let results = cake_core::names::compare(
                    &repo,
                    std::path::Path::new(required("--old")?),
                    std::path::Path::new(required("--new")?),
                    required("--base")?,
                    required("--wip")?,
                    values.get("--prefix").copied().unwrap_or(""),
                )?;
                let mut differs = false;
                for (name, (old_only, new_only)) in results {
                    if old_only.is_empty() && new_only.is_empty() {
                        println!("{name}: same");
                    } else {
                        differs = true;
                        println!("{name}:");
                        for range in old_only {
                            println!("  old only {range}");
                        }
                        for range in new_only {
                            println!("  new only {range}");
                        }
                    }
                }
                if differs {
                    std::process::exit(1);
                }
            }
            _ => bail!(
                "usage: cake names jsonl <file> | cake names compare --old <jsonl> --new <jsonl> --base <rev> --wip <rev> [--prefix pay.]"
            ),
        },
        Some("select") => {
            // read-only: what one named selector selects over base..wip; empty is red, not an error
            let name = match args.get(1) {
                Some(n) if !n.starts_with("--") => n,
                _ => bail!("usage: cake select <name>"),
            };
            let base = if std::path::Path::new(&plan).exists() {
                base_of(&load()?)
            } else {
                arg(&args, "--base", "main")
            };
            let s = selector::Selector::load(&selector::dir(&repo), name)?;
            let us = tree::units(&repo, &base, &wip)?;
            let prev = prev_lock();
            let rec = prev
                .as_ref()
                .and_then(|l| l.selectors.iter().find(|r| r.name == s.name));
            let sel = selector::resolve(&repo, &base, &wip, &us, &s, rec)?;
            if as_json {
                let atoms: Vec<_> = sel
                    .atoms
                    .iter()
                    .map(|a| json!({"line": a.to_string(), "text": a.text}))
                    .collect();
                show(json!({
                    "name": s.name,
                    "record": s.record,
                    "side": s.side.name(),
                    "empty": sel.is_empty(),
                    "cached": sel.cached,
                    "spans": sel.resolution.spans,
                    "lines": sel.lines(),
                    "atoms": atoms,
                    "resolution": sel.resolution,
                }));
            } else {
                print!("{}", selector::render(&s, &sel));
            }
        }
        Some("red") => {
            // record on the base, in a worktree of the base branch: one local commit holding the
            // .qual alone (and, with --selector, the selector beside it); nothing is pushed
            let usage = "usage: cake red <kind> <loc> <msg> [--selector <name>]";
            let (kind, loc, msg) = match args.get(1..4) {
                Some([k, l, m]) if ![k, l, m].iter().any(|a| a.starts_with("--")) => (k, l, m),
                _ => bail!("{usage}"),
            };
            let sel = match args.iter().position(|a| a == "--selector") {
                Some(i) => match args.get(i + 1) {
                    Some(n) if !n.starts_with("--") => Some(n.as_str()),
                    _ => bail!("{usage}: --selector takes a name"),
                },
                None => None,
            };
            let base = if std::path::Path::new(&plan).exists() {
                base_of(&load()?)
            } else {
                arg(&args, "--base", "main")
            };
            let r = cake_core::red::red(&repo, &base, kind, loc, msg, sel, "qualifier")?;
            if as_json {
                show(json!(r));
            } else {
                print!("{}", r.text());
            }
        }
        // the cut over two source trees, for a sandboxed build (cut_trees.rs)
        Some("cut") => cut_trees::run(&args)?,
        Some("apply") => cut_trees::apply(&args)?,
        Some("tidy") => cut_trees::tidy(&args)?,
        Some("tidy-apply") => cut_trees::tidy_apply(&args)?,
        Some("fridge") => {
            let cut = load()?;
            if as_json {
                show(json!({"why": cut.fridge.why, "take": cut.fridge.take}));
            } else {
                println!(
                    "why: {}",
                    cut.fridge.why.as_deref().unwrap_or("(none given)")
                );
                for t in &cut.fridge.take {
                    println!("{t}");
                }
            }
        }
        Some("slice") => {
            let cut = load()?;
            let out = PathBuf::from(arg(&args, "--out", "cake-out"));
            let made = tree::slice(&repo, &base_of(&cut), &wip, &cut, &out)?;
            if as_json {
                show(json!(
                    made.iter()
                        .map(|(o, t)| json!({"owner": o, "tree": t}))
                        .collect::<Vec<_>>()
                ));
            } else {
                for (id, tree) in &made {
                    println!("{id}\t{tree}");
                }
            }
        }
        Some("list") => {
            // --query Q: the hunk query language (jj-verbs, hunks/query.rs) over base..wip, read-only.
            // The ids are jj-verbs' (`lines_id`, stable across rebases), not the `path#id` of the
            // plan's selectors: nothing in the plan, ice or the lock reads this path yet.
            // the base show, move and ice diff against: --base, else the plan's [meta] base, else
            // main; with no plan file, --base or main
            let base = if std::path::Path::new(&plan).exists() {
                base_of(&load()?)
            } else {
                arg(&args, "--base", "main")
            };
            let q = arg(&args, "--query", "");
            if !q.is_empty() {
                let base = tree::rev(&repo, &base)?;
                let wip = tree::rev(&repo, &wip)?;
                let query = jj_verbs::hunks::query::Query::parse(&q)?;
                let found = jj_verbs::Jj::open(&repo)?.list(&base, &wip, &query)?;
                if as_json {
                    show(serde_json::to_value(&found)?);
                } else {
                    for h in &found {
                        let first = h
                            .hunk
                            .added
                            .lines()
                            .next()
                            .map(|l| format!("+{l}"))
                            .or_else(|| h.hunk.removed.lines().next().map(|l| format!("-{l}")))
                            .unwrap_or_default();
                        println!(
                            "{}\t{}\t{}",
                            h.path,
                            h.lines_id,
                            first.chars().take(60).collect::<String>()
                        );
                    }
                }
                return Ok(());
            }
            let hunks: Vec<_> = tree::units(&repo, &base, &wip)?
                .into_iter()
                .map(|u| {
                    let first = u
                        .body
                        .lines()
                        .nth(1)
                        .unwrap_or("")
                        .chars()
                        .take(60)
                        .collect::<String>();
                    (u.path, u.id, first)
                })
                .collect();
            if as_json {
                show(json!(
                    hunks
                        .iter()
                        .map(|(p, i, f)| json!({"path": p, "id": i, "first": f}))
                        .collect::<Vec<_>>()
                ));
            } else {
                for (p, i, f) in &hunks {
                    println!("{p}#{i}\t{f}");
                }
            }
        }
        Some(verb @ ("plate" | "unplate")) => {
            let Some(slice) = args.get(1).filter(|s| !s.starts_with("--")).cloned() else {
                bail!("usage: cake {verb} <slice>");
            };
            let text = plan_text()?;
            let cut = cut_of(&text)?;
            if !cut.slices.iter().any(|s| s.id == slice) {
                bail!("{slice} is not a slice of {plan}");
            }
            let path = arg(&args, "--pins", "cake.pins");
            let mut pins = cake_core::pins::Pins::load(&path)?;
            if verb == "unplate" {
                if !pins.unpin(&slice) {
                    bail!("{slice} is not plated");
                }
                pins.save(&path)?;
                println!(
                    "{slice}: unplated; free to change (its PR stays ready; on an Empathic repo its people are held back again on the next serve)"
                );
                return Ok(());
            }
            let base = base_of(&cut);
            let iced = match lock::ice(&repo, &base, &wip, &text, &cut) {
                Ok(l) => l,
                Err(why) => {
                    for x in &why {
                        eprintln!("{x}");
                    }
                    bail!("not iced: a slice is plated only from an iced cake");
                }
            };
            let tree = iced
                .steps
                .iter()
                .find(|s| s.owner == slice)
                .map(|s| s.tree.clone())
                .unwrap_or_default();
            // the body is derived as pinned (its glance says so), then recorded
            pins.pin(&slice, &tree, "");
            let (ws, _) = derived_wants(&repo, &base, &wip, &cut, &iced, &args)?;
            if ws.list.iter().any(|w| w.slice == slice && w.held.is_some()) {
                bail!("{slice}: it is held, so there is no text to hold still; not plated");
            }
            let body = ws
                .list
                .iter()
                .find(|w| w.slice == slice)
                .map(|w| w.body.clone())
                .unwrap_or_default();
            pins.pin(&slice, &tree, &body);
            pins.save(&path)?;
            if as_json {
                show(
                    json!({"pinned": slice, "tree": tree, "body_sha256": cake_core::pins::sha256(&body)}),
                );
            } else {
                println!(
                    "{slice}: plated at tree {tree}; serve marks its PR ready; ice --check holds it still until `cake unplate {slice}`"
                );
            }
        }
        Some("claims") => {
            // which seat is on which pull request, said to cake's chitin seat (see claims.rs)
            let state = PathBuf::from(arg(&args, "--state", ""));
            if state.as_os_str().is_empty() {
                bail!("usage: cake claims [list] --state <dir> [--json] | cake claims serve --state <dir> [--as {}]", claims::TITLE);
            }
            match args.get(1).map(String::as_str) {
                Some("serve") => {
                    let title = arg(&args, "--as", claims::TITLE);
                    let chitin = std::env::var("CAKE_CHITIN").unwrap_or_else(|_| "chitin".into());
                    claims::serve_once(&chitin, &title, &state)?;
                }
                Some("list") | None => {}
                Some(w) if w.starts_with("--") => {}
                Some(w) => bail!("cake claims {w}: not a claims verb (list, serve)"),
            }
            if args.get(1).map(String::as_str) != Some("serve") {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
                let live = claims::live(&claims::load(&state)?, now);
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&live)?);
                } else if live.is_empty() {
                    println!("no pull request is claimed");
                } else {
                    for l in live {
                        let left = l.expires_at.saturating_sub(now) / 60;
                        println!("{}#{} {} at {} ({left}m left)", l.repo, l.number, l.holder, &l.head[..l.head.len().min(7)]);
                    }
                }
            }
        }
        Some("signed-serve") => {
            // send on Bobby's signature (see signed.rs): --targets <toml> --as <chitin title>
            let mut targets: signed::Targets =
                toml::from_str(&std::fs::read_to_string(arg(&args, "--targets", ""))?)?;
            // a wip branch is not read here: each order names its commit
            let plans = signed_plan::pin(&mut targets, signed_plan::Wip::Order)?;
            let title = arg(&args, "--as", "cake-serve");
            let state = PathBuf::from(arg(&args, "--state", ""));
            if state.as_os_str().is_empty() {
                bail!("usage: cake signed-serve --targets <toml> --state <dir> [--as cake-serve] [--hub http://127.0.0.1:PORT]");
            }
            // a standing delegation in the state dir (signed_delegated.rs): checked and receipted
            // for an unlisted sender's order; carried out only with --apply-delegated
            targets.delegation = Some(signed::Delegated::under(
                &state,
                args.iter().any(|a| a == "--apply-delegated"),
            ));
            // the cake hub a stand-push goes through (loopback; CAKE_HUB_KEY_FILE names its key)
            targets.hub = Some(arg(&args, "--hub", "")).filter(|h| !h.is_empty());
            let me = std::env::current_exe()?;
            let chitin = std::env::var("CAKE_CHITIN").unwrap_or_else(|_| "chitin".into());
            signed::serve_once(&me.to_string_lossy(), &chitin, &title, &targets, &state, &plans)?;
        }
        Some("delegation") => {
            // Bobby's standing delegation for cake serve orders (cake-sign `delegation`). Every
            // word but `propose --apply` (one Touch ID prompt) and `revoke --apply` only reads.
            use anyhow::Context;
            use cake_sign::delegation as dl;
            const USAGE: &str = "usage: cake delegation [status] --state D | cake delegation propose --state D --from SEAT... --repo OWNER[/REPO]... --act ACT... [--days 1..30] [--apply] | cake delegation revoke <id> --state D [--apply]";
            let state = PathBuf::from(arg(&args, "--state", ""));
            if state.as_os_str().is_empty() {
                bail!("{USAGE}");
            }
            let (root, floor, now) = (cake_sign::root_spki(), dl::delegation_not_before(), cake_sign::now());
            let (file, revoked) = (dl::file(&state), dl::revoked_file(&state));
            let apply = args.iter().any(|a| a == "--apply");
            let list = |flag: &str| -> Vec<String> {
                args.windows(2).filter(|w| w[0] == flag).map(|w| w[1].clone()).collect()
            };
            match args.get(1).map(String::as_str).filter(|a| !a.starts_with("--")) {
                None | Some("status") => match dl::read(&file) {
                    None => println!(
                        "No delegation in {}: every serve order needs bobby's own signature.",
                        file.display()
                    ),
                    Some(d) => match d.verify(&root, now, floor, &dl::revoked(&revoked)) {
                        Ok(()) => println!(
                            "Delegation {} counts until {} UTC ({} days left): {}",
                            d.id(),
                            cake_sign::stamp(d.expires),
                            d.expires.saturating_sub(now) / 86_400,
                            d.text()
                        ),
                        Err(e) => println!("Delegation {} does not count: {e:#}. Its text: {}", d.id(), d.text()),
                    },
                },
                Some("propose") => {
                    let days: u64 = arg(&args, "--days", "30").parse().context("--days takes a number")?;
                    let mut acts = vec![];
                    for a in list("--act") {
                        let Some(act) = dl::Act::parse(&a) else {
                            bail!("{a}: not an act; the delegable ones are push-slices, open-prs, edit-prs, mark-ready, labels, stacks");
                        };
                        acts.push(act);
                    }
                    let d = dl::propose(&list("--from"), &list("--repo"), &acts, now, days)?;
                    if !apply {
                        println!(
                            "Dry run: nothing was asked or written. With --apply, cake asks Touch ID once for exactly this text and writes {}:\n{}",
                            file.display(),
                            d.text()
                        );
                    } else {
                        let Some(signer) = cake_sign::Config::load().signer else {
                            bail!("not delegated: there is no Touch ID signer on this machine; nothing changed");
                        };
                        eprintln!(
                            "cake asks for Touch ID. Read what you sign in the Touch ID prompt itself, not on this line, which any program could have printed. Check that the time after \"From now\" is this minute in UTC ({}). The prompt should say this, whole: {}",
                            &cake_sign::stamp(d.issued)[..16],
                            d.text()
                        );
                        let d = dl::sign(&signer, &root, d)?;
                        dl::write(&file, &d)?;
                        println!(
                            "Delegated as {} until {} UTC: {} Revoke it with `cake delegation revoke {} --state {} --apply`, or the chitin text `cake revoke delegation {}` to cake-serve.",
                            d.id(),
                            cake_sign::stamp(d.expires),
                            d.text(),
                            d.id(),
                            state.display(),
                            d.id()
                        );
                    }
                }
                Some("revoke") => {
                    let id = args.get(2).cloned().unwrap_or_default();
                    if !cake_sign::valid_id(&id) {
                        bail!("{USAGE}");
                    }
                    if !apply {
                        println!(
                            "Dry run: with --apply, {id} is added to {} and no order is carried out under it again.",
                            revoked.display()
                        );
                    } else {
                        dl::revoke(&revoked, &id)?;
                        println!("Revoked {id}: no order is carried out under it again.");
                    }
                }
                _ => bail!("{USAGE}"),
            }
        }
        Some("signed-orders") => {
            // --stand-push: the one order that force-pushes a flattened wip (signed.rs, StandPush)
            if args.iter().any(|a| a == "--stand-push") {
                let (repo, wip) = (arg(&args, "--repo", ""), arg(&args, "--wip", ""));
                let (lease, tip) = (arg(&args, "--lease", ""), arg(&args, "--tip", ""));
                // --merge: main was merged into the wip; the line says what changed, so it is made
                // in the target's clone by the checks signed-serve makes (signed_stand_merge.rs)
                if args.iter().any(|a| a == "--merge") {
                    let t = arg(&args, "--targets", "");
                    if [&t, &repo, &wip, &lease, &tip].iter().any(|v| v.is_empty()) {
                        bail!(
                            "usage: cake signed-orders --stand-push --merge --targets <toml> --repo owner/name --wip wip/<name> --lease <full commit origin holds> --tip <full merge commit>"
                        );
                    }
                    let targets: signed::Targets = toml::from_str(&std::fs::read_to_string(&t)?)?;
                    let Some(target) = targets.targets.iter().find(|x| x.repo.eq_ignore_ascii_case(&repo)) else {
                        bail!("{repo}: not a target of {t}, so there is no order");
                    };
                    for l in signed::stand_merge::list(target, &repo, &wip, &lease, &tip)? {
                        println!("{l}");
                    }
                    return Ok(());
                }
                let line = format!("cake stand-push {repo} {wip} {lease} {tip}");
                if !matches!(signed::parse(&line), Some(signed::Order::StandPush { .. })) {
                    bail!(
                        "usage: cake signed-orders --stand-push --repo owner/name --wip wip/<name> --lease <full commit origin holds> --tip <full flattened commit>"
                    );
                }
                println!(
                    "# force-pushes {wip} on {repo} from {lease} to {tip}, leased on {lease}, which the serving clone keeps on a backup branch"
                );
                println!(
                    "# signed-serve refuses it, nothing sent, unless origin holds {lease}, {tip} is one unsigned commit whose parent is origin's default branch, and its tree is {lease}'s"
                );
                println!("{line}");
                return Ok(());
            }
            // the exact lines to queue for Bobby's signature (signed.rs): --targets <toml> [--repo o/r] [--slice S | --plan-order]
            let t = arg(&args, "--targets", "");
            if t.is_empty() {
                bail!(
                    "usage: cake signed-orders --targets <toml> [--repo owner/name] [--slice ID | --plan-order]"
                );
            }
            let mut targets: signed::Targets = toml::from_str(&std::fs::read_to_string(&t)?)?;
            let (repo, slice) = (arg(&args, "--repo", ""), arg(&args, "--slice", ""));
            // only the targets --repo names are listed, so only theirs are read (and fetched from a box)
            if !repo.is_empty() {
                targets.targets.retain(|t| t.repo == repo);
            }
            // a wip branch is read at origin's head now, and every order names that commit
            let plans = signed_plan::pin(&mut targets, signed_plan::Wip::Head)?;
            // --wip <commit>: a target whose wip is a branch is listed at that commit instead of
            // origin's head (a cut not pushed yet, in the serving clone): its plan order names it,
            // and carrying the order out pushes it to the branch first (signed.rs, wip_of)
            let named = arg(&args, "--wip", "");
            if !named.is_empty() {
                if repo.is_empty() {
                    bail!("signed-orders: --wip names one target's wip commit; give --repo too");
                }
                for t in targets.targets.iter_mut() {
                    if t.wip_branch.is_none() {
                        bail!(
                            "signed-orders: {} pins its wip to {}; --wip is for a target whose wip is a branch",
                            t.repo,
                            t.wip
                        );
                    }
                    if let Some(at) = signed_plan::at_order(t, Some(&named), &plans)? {
                        *t = at;
                    }
                }
            }
            let me = std::env::current_exe()?;
            // --plan-order: one order per target that covers its whole plan, after `#` lines
            // listing what that one signature causes
            let plan_order = args.iter().any(|a| a == "--plan-order");
            if plan_order && !slice.is_empty() {
                bail!(
                    "signed-orders: --plan-order covers every slice of a plan; it does not take --slice"
                );
            }
            // --out DIR (with --plan-order): each target's plan order, its `#` lines and the time it was read, to
            // DIR/<owner>-<name>.json (written whole, then renamed). A snapshot for readers that make no network read
            // (cake serve): planning reads origin, GitHub (gets only) and may bake. Nothing is queued or sent.
            let out = arg(&args, "--out", "");
            if !out.is_empty() {
                if !plan_order {
                    bail!("signed-orders: --out writes plan orders; it needs --plan-order");
                }
                if args.iter().any(|a| a == "--queue") {
                    bail!("signed-orders: --out only records the plan orders; queue them without --out");
                }
                std::fs::create_dir_all(&out)?;
                let mut every = true;
                for t in &targets.targets {
                    let (lines, all) = signed::plan_orders(&me.to_string_lossy(), &targets, Some(t.repo.as_str()))?;
                    let (lines, all) = signed::ready::call_out(&me.to_string_lossy(), &targets, lines, all);
                    every &= all;
                    let file = std::path::Path::new(&out).join(format!("{}.json", t.repo.replace('/', "-")));
                    let snap = json!({
                        "repo": t.repo,
                        "at": ts,
                        "order": lines.iter().find(|l| !l.starts_with('#')),
                        "comments": lines.iter().filter(|l| l.starts_with('#')).collect::<Vec<_>>(),
                        "all": all,
                    });
                    let tmp = file.with_extension("json.tmp");
                    std::fs::write(&tmp, format!("{snap}\n"))?;
                    std::fs::rename(&tmp, &file)?;
                    println!("{} {}", t.repo, file.display());
                }
                if !every {
                    bail!("a plan cannot be served whole (its snapshot's `#` lines say why)");
                }
                return Ok(());
            }
            let (lines, all) = if plan_order {
                signed::plan_orders(
                    &me.to_string_lossy(),
                    &targets,
                    Some(repo.as_str()).filter(|s| !s.is_empty()),
                )?
            } else {
                signed::orders(
                    &me.to_string_lossy(),
                    &targets,
                    Some(repo.as_str()).filter(|s| !s.is_empty()),
                    Some(slice.as_str()).filter(|s| !s.is_empty()),
                )?
            };
            let (lines, all) = signed::ready::call_out(&me.to_string_lossy(), &targets, lines, all);
            if as_json {
                // with --plan-order the `#` lines are also the list of what a signature causes
                let comments = if plan_order { "comments" } else { "refused" };
                show(json!({"orders": lines.iter().filter(|l| !l.starts_with('#')).collect::<Vec<_>>(),
                            comments: lines.iter().filter(|l| l.starts_with('#')).collect::<Vec<_>>(), "all": all}));
            } else {
                for l in &lines {
                    println!("{l}");
                }
            }
            if !all && plan_order {
                bail!(
                    "a plan cannot be served whole (its `#` line says why); queue only the lines without `#`"
                );
            }
            if !all {
                bail!("some slices cannot be served (the `#` lines say why); queue only the lines without `#`");
            }
            // --queue: every order printed above, for Bobby's signature, its `#` lines the effect he reads
            if args.iter().any(|a| a == "--queue") {
                let chitin = std::env::var("CAKE_CHITIN").unwrap_or_else(|_| "chitin".into());
                for said in signed::queue::queue(&chitin, &arg(&args, "--as", "cake-serve"), &lines)? {
                    eprintln!("{said}");
                }
            }
        }
        Some("hook") => {
            // log-only (hook.rs): one Claude Code PreToolUse event on stdin; a line per git, gh or jj write
            // verb of a Bash call goes to the log. Nothing is printed and nothing here fails the caller: an
            // event that does not parse, or a log that cannot be written, is dropped.
            if args.get(1).map(String::as_str) != Some("pre-tool-use") {
                bail!("usage: cake hook pre-tool-use [--log FILE] [--reads-log FILE]");
            }
            let mut event = String::new();
            let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut event);
            let log = match arg(&args, "--log", "").as_str() {
                "" => hook::default_log(),
                f => Some(PathBuf::from(f)),
            };
            if let Some(log) = &log {
                let _ = hook::append(log, &hook::lines(&event, ts));
            }
            // the gh calls that read GitHub go to their own file: each spends the hourly limits
            // every session shares, and this is how the raw readers are counted
            let reads = match arg(&args, "--reads-log", "").as_str() {
                // beside the write log, wherever that is
                "" => log.as_deref().map(hook::reads_log_beside),
                f => Some(PathBuf::from(f)),
            };
            if let Some(reads) = reads {
                let _ = hook::append(&reads, &hook::read_lines(&event, ts));
            }
        }
        Some("gh") => {
            // read-only, for jobs (gh_read.rs): many pull requests in one query, under budget's rule
            let code = gh_read::main(&args, ts, as_json)?;
            if code != 0 {
                std::process::exit(code);
            }
        }
        Some("recall") => recall::run(&args, &repo, ts, as_json)?,
        Some("budget") => {
            // read-only (budget.rs): what is left of GitHub's hourly limits, and whether this
            // caller may spend it. `GET /rate_limit` is outside the hourly limits. Exit 0: go;
            // 1: wait; 2: could not read (so a caller that waits on 1 never loops on a bad login).
            let who = match arg(&args, "--for", "background").as_str() {
                "background" => budget::Caller::Background,
                "key-run" => budget::Caller::KeyRun,
                other => bail!("--for takes `background` or `key-run`, not {other:?}"),
            };
            let only = arg(&args, "--pool", "");
            if !["", "rest", "graphql"].contains(&only.as_str()) {
                bail!("--pool takes `rest` or `graphql`, not {only:?}");
            }
            let pools = match budget::read(&github_base(&args)) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("could not read GitHub's limits: {e:#}");
                    std::process::exit(2);
                }
            };
            let pools: Vec<budget::Pool> =
                pools.into_iter().filter(|p| only.is_empty() || p.name == only).collect();
            let go = pools.iter().all(|p| budget::verdict(p, who) == budget::Verdict::Go);
            if as_json {
                show(json!({
                    "for": if who == budget::Caller::KeyRun { "key-run" } else { "background" },
                    "go": go,
                    "pools": pools.iter().map(|p| json!({
                        "name": p.name,
                        "limit": p.limit,
                        "remaining": p.remaining,
                        "reset": p.reset,
                        "reserve": budget::reserve_of(p),
                        "go": budget::verdict(p, who) == budget::Verdict::Go,
                    })).collect::<Vec<_>>(),
                }));
            } else {
                for p in &pools {
                    println!("{}", budget::line(p, who, ts));
                }
            }
            if !go {
                std::process::exit(1);
            }
        }
        Some("pr") if args.get(1).map(String::as_str) == Some("open") => {
            for f in [
                "--github-repo",
                "--head",
                "--base",
                "--title",
                "--body-file",
                "--repo",
                "--remote",
                "--github",
                "--hold-exception",
            ] {
                valued(&args, f)?;
            }
            let (gh_repo, head, title, body_file) = (
                arg(&args, "--github-repo", ""),
                arg(&args, "--head", ""),
                arg(&args, "--title", ""),
                arg(&args, "--body-file", ""),
            );
            if gh_repo.is_empty() || head.is_empty() || title.is_empty() || body_file.is_empty() {
                bail!(
                    "usage: cake pr open --github-repo o/r --head B --title T --body-file F [--base main] [--repo R] [--remote origin] [--github gh] [--hold-exception INTENT] [--apply]"
                );
            }
            let body = std::fs::read_to_string(&body_file)
                .map_err(|e| anyhow::anyhow!("--body-file {body_file}: {e}"))?;
            let (repo, base, remote, github) = (
                arg(&args, "--repo", "."),
                arg(&args, "--base", "main"),
                arg(&args, "--remote", "origin"),
                github_base(&args),
            );
            let hold = arg(&args, "--hold-exception", "");
            let apply = args.iter().any(|a| a == "--apply");
            let out = pr_open::run(&pr_open::Opts {
                repo: std::path::Path::new(&repo),
                remote: &remote,
                github_repo: &gh_repo,
                github: &github,
                head: &head,
                base: &base,
                title: &title,
                body: &body,
                apply,
                push_policy: None,
                hold_exception: (!hold.is_empty()).then_some(hold.as_str()),
            })?;
            let pushed = if apply { "pushed" } else { "would push" };
            if let Some(a) = &out.staging_push {
                println!("{pushed} (staging base): git -C {repo} {}", a.join(" "));
            }
            match &out.push {
                Some(a) => println!("{pushed}: git -C {repo} {}", a.join(" ")),
                None => println!("nothing to push: {remote} already holds {head}"),
            }
            match &out.opened {
                Some((n, link)) => println!("opened #{n} (ready): {link}"),
                None => {
                    println!(
                        "would open (ready, no reviewers or assignees): POST /repos/{gh_repo}/pulls {}",
                        out.pr
                    );
                    let quoted: Vec<String> = args
                        .iter()
                        .map(|a| {
                            if a.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@".contains(c)) {
                                a.clone()
                            } else {
                                format!("'{}'", a.replace('\'', "'\\''"))
                            }
                        })
                        .collect();
                    println!("dry run. To act: cake {} --apply", quoted.join(" "));
                }
            }
        }
        Some("prove") => {
            // cake/slice (cake-gh proof.rs): every commit of each pull request names one slice, and the
            // head's tree is that slice baked at the wip; the status goes on its head. --dry-run reads
            // and prints, posts nothing.
            valued(&args, "--github-repo")?;
            let gh_repo = arg(&args, "--github-repo", "");
            if gh_repo.is_empty() {
                bail!("prove needs --github-repo owner/name and one --pr N or more");
            }
            let prs: Vec<u64> = args
                .windows(2)
                .filter(|w| w[0] == "--pr")
                .map(|w| w[1].parse().map_err(|_| anyhow::anyhow!("--pr {}: not a number", w[1])))
                .collect::<Result<_>>()?;
            if prs.is_empty() {
                bail!("prove needs one --pr N or more");
            }
            let url = github_base(&args);
            let dry = args.iter().any(|a| a == "--dry-run");
            // the trees the heads must have: the plan baked at the wip this checkout stands on
            let base = arg(&args, "--base", "");
            let bakes = Bakes::of_plan(&repo, &plan, (!base.is_empty()).then_some(base.as_str()), &wip)?;
            let failed = prove_prs(&url, &gh_repo, &prs, dry, &bakes, &mut |l| println!("{l}"))?;
            if failed > 0 {
                std::process::exit(1);
            }
        }
        Some("hub") => {
            // `cake hub proxy` (cake-gh src/hub): the GitHub network proxy. Lets in only what its
            // guards do (the key on TCP, a Host of this machine, no browser), names the caller,
            // keeps the reserve for key runs, refuses loops, answers repeat reads from its cache,
            // logs what each call spent, passes it on. Serves until stopped.
            use cake_gh::hub;
            // `cake hub gh-config` (hub_gh_config.rs): a gh config directory that sends gh's calls
            // to the hub; changes no caller
            if args.get(1).map(String::as_str) == Some("gh-config") {
                let code = hub_gh_config::run(&args)?;
                if code != 0 {
                    std::process::exit(code);
                }
                return Ok(());
            }
            if args.get(1).map(String::as_str) != Some("proxy") {
                bail!(
                    "usage: cake hub proxy [--socket PATH] [--listen 127.0.0.1:PORT] [--upstream URL] [--upstream-timeout SECS] [--log FILE] [--loop-limit N] [--on-reserve CMD] [--no-cache] [--graphql-ttl TTL] [--passthrough] [--stale-max SECS] [--pool-token-cmd OWNER=PROGRAM]"
                );
            }
            let socket = match arg(&args, "--socket", "").as_str() {
                "" => hub::default_socket(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"))
                    .ok_or_else(|| anyhow::anyhow!("no --socket given, and neither XDG_STATE_HOME nor HOME is set"))?,
                s => PathBuf::from(s),
            };
            let listen = match arg(&args, "--listen", "").as_str() {
                "" => None,
                a => Some(
                    a.parse::<std::net::SocketAddr>()
                        .map_err(|_| anyhow::anyhow!("--listen takes a loopback address and port, as in 127.0.0.1:8787, not {a:?}"))?,
                ),
            };
            let log = match arg(&args, "--log", "").as_str() {
                "" => hub::default_log(&socket),
                f => PathBuf::from(f),
            };
            let upstream = arg(&args, "--upstream", hub::GITHUB);
            let upstream_timeout = match arg(&args, "--upstream-timeout", "").as_str() {
                "" => hub::UPSTREAM_TIMEOUT,
                s => std::time::Duration::from_secs(
                    s.parse::<u64>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or_else(|| anyhow::anyhow!("--upstream-timeout takes whole seconds, more than 0, not {s:?}"))?,
                ),
            };
            let loop_limit = match arg(&args, "--loop-limit", "").as_str() {
                "" => hub::LOOP_LIMIT,
                n => n
                    .parse::<usize>()
                    .map_err(|_| anyhow::anyhow!("--loop-limit takes a whole number (0 turns it off), not {n:?}"))?,
            };
            // a program and its first words, split on whitespace (no shell); the hub appends the
            // pool's name, remaining and reset
            let on_reserve: Vec<String> = arg(&args, "--on-reserve", "").split_whitespace().map(str::to_string).collect();
            let graphql_ttl = match arg(&args, "--graphql-ttl", "").as_str() {
                "" => hub::GRAPHQL_TTL,
                n => std::time::Duration::from_secs(n.parse::<u64>().map_err(|_| {
                    anyhow::anyhow!("--graphql-ttl takes whole seconds (0 turns the GraphQL cache off), not {n:?}")
                })?),
            };
            let stale_max = match arg(&args, "--stale-max", "").as_str() {
                "" => hub::STALE_MAX,
                n => std::time::Duration::from_secs(n.parse::<u64>().map_err(|_| {
                    anyhow::anyhow!("--stale-max takes whole seconds (0 turns serve-stale off), not {n:?}")
                })?),
            };
            // OWNER=PROGRAM, repeatable: a GitHub App read pool for OWNER, its token minted by
            // PROGRAM (split on whitespace, no shell) run with OWNER appended
            let mut pools: hub::PoolCommands = Vec::new();
            for w in args.windows(2).filter(|w| w[0] == "--pool-token-cmd") {
                let (owner, program) = w[1]
                    .split_once('=')
                    .ok_or_else(|| anyhow::anyhow!("--pool-token-cmd takes OWNER=PROGRAM, not {:?}", w[1]))?;
                let owner = owner.trim();
                let ok_owner = !owner.is_empty()
                    && owner.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
                let command: Vec<String> = program.split_whitespace().map(str::to_string).collect();
                if !ok_owner || command.is_empty() {
                    bail!("--pool-token-cmd takes OWNER=PROGRAM (OWNER of A-Z a-z 0-9 . _ -), not {:?}", w[1]);
                }
                pools.push((owner.to_string(), command));
            }
            let cache = hub::CacheOptions {
                on: !args.iter().any(|a| a == "--no-cache"),
                graphql_ttl,
                stale_max,
                ..hub::CacheOptions::default()
            };
            // `--passthrough`: each caller's own Authorization goes on and the hub holds no token; no
            // key runs either, as every caller spends its own token's pools
            let passthrough = args.iter().any(|a| a == "--passthrough");
            let opts = hub::Options {
                key: Some(hub::default_key(&socket)),
                leases: (!passthrough).then(|| hub::default_leases(&socket)),
                socket: Some(socket),
                listen,
                upstream: upstream.clone(),
                token: if passthrough { None } else { Some(hub::token()?) },
                log: Some(log),
                upstream_timeout,
                loop_limit,
                on_reserve: (!on_reserve.is_empty()).then_some(on_reserve),
                cache,
                pace: hub::PaceOptions::default(),
                passthrough,
                pools,
            };
            hub::serve(opts, |h| eprintln!("{}", h.describe(&upstream)))?;
        }
        Some("wip-on-base") => {
            // read-only (cake-core wip_on_base.rs): the wip is one commit on the base, or exit 1 naming both
            valued(&args, "--wip")?;
            valued(&args, "--base")?;
            let (wip, base) = (arg(&args, "--wip", ""), arg(&args, "--base", ""));
            if wip.is_empty() || base.is_empty() {
                bail!("usage: cake wip-on-base [--repo R] --wip W --base B [--exact]");
            }
            let how = if args.iter().any(|a| a == "--exact") {
                cake_core::wip_on_base::Base::Exactly
            } else {
                cake_core::wip_on_base::Base::OnOrBelow
            };
            let parent = cake_core::wip_on_base::check(&repo, &wip, &base, how)?;
            println!("{wip} is one commit on {base} (its parent {parent})");
        }
        Some("where") => {
            // read-only (locate.rs): is this directory served, where is the plan, what is the wip, the next command
            let rep = locate::report(&repo, &targets_of(&args))?;
            if as_json {
                show(serde_json::to_value(&rep)?);
            } else {
                print!("{}", rep.text());
            }
        }
        Some("watch") => {
            // serve every wip that moved (watch.rs): --targets <toml> --state <dir> [--land]
            let file = arg(&args, "--targets", "");
            let mut targets: watch::Targets = toml::from_str(&std::fs::read_to_string(&file)?)?;
            for w in &mut targets.wips {
                w.no_gate = args.iter().any(|a| a == "--no-gate");
            }
            let state = PathBuf::from(arg(&args, "--state", ""));
            if state.as_os_str().is_empty() {
                bail!("usage: cake watch --targets <toml> --state <dir> [--land]");
            }
            let me = std::env::current_exe()?;
            let land = args.iter().any(|a| a == "--land");
            // absolute: the cakes it starts run in each wip's clone
            let file = std::fs::canonicalize(&file)?;
            let out = watch::watch_once(&me.to_string_lossy(), &targets, &file, &state, land)?;
            if as_json {
                show(json!(out));
            } else {
                for o in &out {
                    println!(
                        "{} {} {}: {}",
                        o.state,
                        o.branch,
                        &o.head.get(..12).unwrap_or(""),
                        o.detail
                    );
                }
            }
        }
        Some("fetch") => {
            // the one GitHub reader: the plan's slices' open PRs (and their stacks) as the raw
            // `GET …/pulls?state=open` / `…/stacks` arrays `ice --check --open` and
            // `serve pr --update --open` read. --out FILE (else stdout); --stacks FILE
            let cut = load()?;
            let gh_repo = arg(&args, "--github-repo", "");
            if gh_repo.is_empty() {
                bail!(
                    "usage: cake fetch --github-repo owner/name [--github gh|http://127.0.0.1:PORT] [--out pulls.json] [--stacks stacks.json]"
                );
            }
            let client = github_client(&args, &github_base(&args), &gh_repo)?;
            let (open, stacks) = cake_gh::read::fetch(
                &mut |p| gh_get(&client, p),
                &gh_repo,
                &heads_of(&cut),
            )?;
            // atomic: a reader (serve --update, ice --check) sees the old file or the new, never half
            let write = |path: &str, v: &[serde_json::Value]| -> Result<()> {
                let tmp = format!("{path}.tmp{}", std::process::id());
                std::fs::write(&tmp, format!("{}\n", serde_json::to_string_pretty(v)?))?;
                std::fs::rename(&tmp, path).inspect_err(|_| {
                    let _ = std::fs::remove_file(&tmp);
                })?;
                Ok(())
            };
            let out_path = arg(&args, "--out", "");
            let stacks_path = arg(&args, "--stacks", "");
            if !stacks_path.is_empty() {
                write(&stacks_path, &stacks)?;
            }
            if out_path.is_empty() {
                println!("{}", serde_json::to_string_pretty(&open)?);
            } else {
                write(&out_path, &open)?;
                if as_json {
                    show(json!({"pulls": open.len(), "stacks": stacks.len(), "out": out_path}));
                } else {
                    println!("wrote {out_path}: {} open PR(s)", open.len());
                }
            }
        }
        Some("status") => {
            // per slice: its open PR's state, draft, mergeability, checks (required or not) and
            // review decision, read through cake-gh
            let cut = load()?;
            let gh_repo = arg(&args, "--github-repo", "");
            if gh_repo.is_empty() {
                bail!(
                    "usage: cake status --github-repo owner/name [--github gh|http://127.0.0.1:PORT] [--json]"
                );
            }
            let client = github_client(&args, &github_base(&args), &gh_repo)?;
            let slices: Vec<(String, String)> = cut
                .slices
                .iter()
                .map(|s| (s.id.clone(), cake_gh::head_of(&cut, &s.id)))
                .collect();
            let heads: Vec<String> = slices.iter().map(|(_, h)| h.clone()).collect();
            let get = &mut |p: &str| gh_get(&client, p);
            let (open, _) = cake_gh::read::fetch(get, &gh_repo, &heads)?;
            let rows = cake_gh::read::status(get, &gh_repo, &slices, &open)?;
            // each slice's derived state; without the wip's records no failure counts as expected
            let records = cake_core::qual::read(&repo, &wip).unwrap_or_else(|e| {
                eprintln!("cake: the wip's records were not read ({e})");
                vec![]
            });
            let phases: Vec<(&str, cake_gh::phase::Phase)> = rows
                .iter()
                .map(|r| (r.slice.as_str(), cake_gh::phase::phase(r, &records)))
                .collect();
            if as_json {
                let phases: Vec<serde_json::Value> = phases
                    .iter()
                    .map(|(s, p)| json!({"slice": s, "phase": p, "line": p.line()}))
                    .collect();
                show(json!({"slices": rows, "phases": phases}));
            } else {
                print!("{}", cake_gh::read::render(&rows));
                for (s, p) in &phases {
                    println!("{s} is: {}", p.line());
                }
            }
        }
        Some("shop") if args.iter().any(|a| a == "--targets") => {
            // one `cake shop` run per bakehouse of the targets file (bakehouses.rs)
            let url = github_base(&args);
            let client = cake_gh::client::Client::ambient(&url);
            let login = cake_gh::shop::login(&mut |p: &str| gh_get(&client, p))?;
            let out_dir = Some(arg(&args, "--out-dir", "")).filter(|d| !d.is_empty()).map(PathBuf::from);
            let done = bakehouses::run(
                &std::env::current_exe()?,
                std::path::Path::new(&arg(&args, "--targets", "")),
                out_dir,
                &login,
                &url,
            )?;
            if as_json {
                show(json!({"bakehouses": done}));
            } else {
                println!("wrote a shop snapshot for {}", done.join(", "));
            }
        }
        Some("shop") => {
            // every repo of --owner that has --branch, against its default branch: read-only
            let client = cake_gh::client::Client::ambient(&github_base(&args));
            let get = &mut |p: &str| gh_get(&client, p);
            // --repo o/r: that one repo only (never the owner's other repos, never `/user`), for a
            // token that sees only it (a workflow's own); the owner-wide reads below are skipped
            let only = arg(&args, "--repo", "");
            // whose wip and PRs: --as, else the token's own login (with --repo: the repo's owner)
            let user = match arg(&args, "--as", "").as_str() {
                "" if !only.is_empty() => only.split('/').next().unwrap_or_default().to_string(),
                "" => cake_gh::shop::login(get)?,
                u => u.to_string(),
            };
            let owner = match only.as_str() {
                "" => arg(&args, "--owner", "empathic"),
                o => o.split('/').next().unwrap_or_default().to_string(),
            };
            let branch = arg(&args, "--branch", &format!("wip/{user}"));
            // `no_wip`: the repos without the branch where the user has open PRs (work that is not a wip)
            // the repo listing is read once, for the rows and for `loose` below; --repo lists nothing
            let post = &mut |q: &serde_json::Value| gh_graphql_heads(&client, q);
            let (rows, no_wip, listed) = if only.is_empty() {
                let listed = cake_gh::shop::repos(get, &owner, &user)?;
                // one GraphQL read per 50 repos for the rest, never one REST call per repo
                let (rows, no_wip) = cake_gh::shop::shop_of(post, &owner, &branch, &user, &listed)?;
                (rows, no_wip, listed)
            } else {
                (cake_gh::shop::shop_one(get, post, &only, &branch, &user)?, vec![], vec![])
            };
            // `observed`: the day this was read from GitHub, so the shop window can say how old it is
            // `observed_at`: the same moment to the second (UTC), so a page can show it in the viewer's zone
            let at = format!("{}T{:02}:{:02}:{:02}Z", cake_gh::shop::iso_day(ts), ts % 86400 / 3600, ts % 3600 / 60, ts % 60);
            let mut snapshot = json!({"owner": owner, "branch": branch, "observed": cake_gh::shop::iso_day(ts), "observed_at": at, "repos": rows});
            snapshot["no_wip"] = json!(no_wip);
            // `stale_since`: the hub answered a read with a kept copy (X-Cake-Stale) in place of a
            // rate-limit refusal; the oldest such fetch, Unix seconds, so the window says how old
            if let Some(s) = cake_gh::client::stale_since() {
                snapshot["stale_since"] = json!(s);
            }
            // --repo: the bakehouse, eaten, loose and counter read the whole owner; a token that sees
            // one repo cannot, and a published snapshot names no other repo
            if only.is_empty() {
                let policy = cake_gh::bakehouse::Policy {
                    no_forks: args.iter().any(|a| a == "--no-forks"),
                    no_mirrors: args.iter().any(|a| a == "--no-mirrors"),
                    recent_days: match arg(&args, "--recent-days", "").as_str() {
                        "" => None,
                        d => Some(d.parse().map_err(|_| anyhow::anyhow!("--recent-days takes a number of days"))?),
                    },
                };
                let mut bakehouse =
                    cake_gh::bakehouse::bakehouse(&mut |q: &serde_json::Value| gh_graphql(&client, q), &owner, policy, ts)?;
                cake_gh::bakehouse::join(&mut bakehouse, &rows);
                snapshot["bakehouse"] = json!(bakehouse);
                // `eaten`: his pull requests merged in the last days, for the whole owner in one search
                // The search has its own, smaller rate limit: when it fails the rest of the snapshot is
                // still written, with why in `eaten_error` and no `eaten` (a reader then says nothing of it).
                match cake_gh::shop::eaten(get, &owner, &user, ts) {
                    Ok((eaten, eaten_more)) => {
                        snapshot["eaten"] = json!(eaten);
                        snapshot["eaten_more"] = json!(eaten_more);
                    }
                    Err(e) => snapshot["eaten_error"] = json!(e.to_string()),
                }
                // `loose`: his branches that are ahead and never had a pull request, one GraphQL read for
                // each repo pushed to lately. When that fails the rest of the snapshot is still written,
                // with why in `loose_error` and no `loose`. The last snapshot at --out (same owner and
                // branch) lends its `loose_seen`: a repo nobody pushed to since is not read again.
                let prior: Option<cake_gh::shop::LooseSeen> = std::fs::read_to_string(arg(&args, "--out", ""))
                    .ok()
                    .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                    .filter(|p| p["owner"] == json!(owner) && p["branch"] == json!(branch))
                    .and_then(|p| serde_json::from_value(p["loose_seen"].clone()).ok());
                match cake_gh::shop::loose_since(
                    &mut |q: &serde_json::Value| gh_graphql(&client, q),
                    &owner,
                    &listed,
                    &branch,
                    &user,
                    ts,
                    prior.as_ref(),
                ) {
                    Ok((loose, seen)) => {
                        snapshot["loose"] = json!(loose);
                        snapshot["loose_seen"] = json!(seen);
                    }
                    Err(e) => snapshot["loose_error"] = json!(e.to_string()),
                }
                // `counter`: his pull requests that wait only on his key, one GraphQL read for each repo
                // where a pull request of his is ready. It fails soft, like the two above.
                // `next`: from the same reads, the next step of each of his open pull requests in
                // those repos, named by Changeling's section; on failure `next_error`, so a reader
                // can tell a failed read from nothing to do.
                let mut plated: Vec<String> = rows.iter().filter(|r| r.prs_ready > 0).map(|r| r.repo.clone()).collect();
                plated.extend(no_wip.iter().filter(|r| r.pulls.iter().any(|p| !p.draft)).map(|r| r.repo.clone()));
                match cake_gh::shop::counter_and_steps(
                    &mut |q: &serde_json::Value| gh_graphql(&client, q),
                    &owner,
                    &plated,
                    &user,
                ) {
                    Ok((counter, next)) => {
                        snapshot["counter"] = json!(counter);
                        snapshot["next"] = json!(next);
                    }
                    Err(e) => {
                        snapshot["counter_error"] = json!(e.to_string());
                        snapshot["next_error"] = json!(e.to_string());
                    }
                }
            }
            let html_path = arg(&args, "--html", "");
            if !html_path.is_empty() {
                let page = cake_gh::shop::html(&owner, &branch, &rows, &cake_gh::shop::iso_day(ts));
                std::fs::write(&html_path, page)?;
            }
            // --out: the same object `cake serve ui` reads for the shop window
            // (<targets dir>/shop-<owner>.json); atomic, so a reader sees the old file or the new.
            let out_path = arg(&args, "--out", "");
            if !out_path.is_empty() {
                let tmp = format!("{out_path}.tmp{}", std::process::id());
                std::fs::write(&tmp, format!("{}\n", serde_json::to_string_pretty(&snapshot)?))?;
                std::fs::rename(&tmp, &out_path).inspect_err(|_| {
                    let _ = std::fs::remove_file(&tmp);
                })?;
            }
            if as_json {
                show(snapshot);
            } else if html_path.is_empty() && out_path.is_empty() {
                print!("{}", cake_gh::shop::render(&owner, &branch, &rows));
            } else {
                if !html_path.is_empty() {
                    println!("wrote {html_path}: {} repo(s) of {owner} with {branch}", rows.len());
                }
                if !out_path.is_empty() {
                    println!("wrote {out_path}: {} repo(s) of {owner} with {branch}", rows.len());
                }
            }
        }
        Some("ui") if args.get(1).map(String::as_str) == Some("parts") => {
            // Not in USAGE: dev-only, feeds design/storybook/ (design/README.md). Renders the
            // components from fixtures through the same functions the real pages call (ui.rs), so
            // Storybook cannot drift from `cake serve ui`.
            let out = PathBuf::from(arg(&args, "--out", "cake-ui-parts"));
            let written = parts::write(&out)?;
            if as_json {
                show(json!({"out": out.display().to_string(), "parts": written.len()}));
            } else {
                println!("wrote {}: {} part(s) plus ui.css and parts.json", out.display(), written.len());
            }
        }
        Some("passkeys") => {
            // Which passkeys may approve a landing (cake-sign's grant). `grant` asks Touch ID
            // ONCE for the whole list; with no word after it, this only reads.
            if !cake_sign::PASSKEY {
                bail!("{}: no passkey approves a landing, so there is no grant to read or sign", cake_sign::TOUCH_ID_ONLY);
            }
            use anyhow::Context;
            let (cfg, root) = (cake_sign::Config::load(), cake_sign::root_spki());
            let rp = cfg.rp()?.clone();
            let floor = cake_sign::grant_not_before();
            let registered = cake_sign::endorsed_credentials(&root, &rp, &cfg.registered());
            let old = cake_sign::read_grant(&cfg.grant);
            let names = |cs: &[cake_sign::Credential]| {
                if cs.is_empty() {
                    "none".to_string()
                } else {
                    cs.iter().map(|c| cake_sign::Granted::of(c).name()).collect::<Vec<_>>().join(", ")
                }
            };
            match args.get(1).map(String::as_str).filter(|a| !a.starts_with("--")) {
                None | Some("status") => {
                    let now = cake_sign::now();
                    match cake_sign::granted(&root, &rp, &registered, old.as_ref(), now, floor) {
                        Ok(pk) => {
                            let u = pk.under.expect("a checked set names its grant");
                            let who: Vec<&str> = u.names.iter().map(|(_, n)| n.as_str()).collect();
                            println!(
                                "{} passkey(s) may approve a landing until {} UTC ({} days left; grant issued {} UTC): {}.",
                                who.len(),
                                cake_sign::stamp(u.expires),
                                u.expires.saturating_sub(now) / 86_400,
                                cake_sign::stamp(u.issued),
                                if who.is_empty() { "none".to_string() } else { who.join(", ") }
                            );
                            let named = old.as_ref().map_or(0, |g| g.passkeys.len());
                            if who.len() < named {
                                println!(
                                    "{} passkey(s) the grant names are not registered and endorsed here any more, and approve nothing.",
                                    named - who.len()
                                );
                            }
                            println!("A landing that bypasses branch rules takes Touch ID at this Mac, never a passkey.");
                        }
                        Err(e) => println!("{e:#}."),
                    }
                    println!("Registered for {} and endorsed by Bobby's key: {}.", rp.rp_id, names(&registered));
                }
                Some("grant") => {
                    let days: u64 = arg(&args, "--days", "90").parse().context("--days takes a number")?;
                    let all = args.iter().any(|a| a == "--all");
                    let list = |flag: &str| -> Vec<String> {
                        args.windows(2).filter(|w| w[0] == flag).map(|w| w[1].clone()).collect()
                    };
                    // The set to renew is that of the grant in the grant file, if Bobby signed it
                    // and it has started and is not from before the floor. That file is the
                    // user's, so it may be an older grant put back: cake has no record it could
                    // trust of which is the newest, and the text Bobby signs names the grant
                    // renewed by its start, and says when it is expired.
                    let now = cake_sign::now();
                    let previous = old.filter(|g| g.signed(&root, &rp).is_ok() && g.issued >= floor && g.issued <= now + 60);
                    let choice = cake_sign::choose(now, &registered, previous.as_ref(), all, &list("--add"), &list("--drop"))?;
                    // a grant cake asks for starts now, never later
                    let g = cake_sign::propose_grant(&rp, &choice, now, days)?;
                    let Some(signer) = &cfg.signer else {
                        bail!("not granted: there is no Touch ID signer on this machine; nothing changed");
                    };
                    eprintln!(
                        "cake asks for Touch ID. Read what you sign in the Touch ID prompt itself, not on this line, which any program could have printed. Check three things there: it names {} passkey(s) and each is one you mean; the time after \"From now\" is this minute in UTC ({}); and the grant it says it renews or changes is the last one you signed. The prompt should say this, whole: {}",
                        g.passkeys.len(),
                        &cake_sign::stamp(g.issued)[..16],
                        g.text()
                    );
                    let g = cake_sign::sign_grant(signer, &root, &rp, g)?;
                    cake_sign::write_grant(&cfg.grant, &g)?;
                    println!(
                        "Granted: {} passkey(s) may approve a landing until {} UTC: {}. {} Next: `cake passkeys grant` again before then.",
                        g.passkeys.len(),
                        cake_sign::stamp(g.expires),
                        g.passkeys.iter().map(cake_sign::Granted::name).collect::<Vec<_>>().join(", "),
                        g.note
                    );
                }
                _ => bail!("usage: cake passkeys [status] | cake passkeys grant [--days 1..90] [--all] [--add NAME]... [--drop NAME]..."),
            }
        }

        Some("serve") if args.get(1).map(String::as_str) == Some("sign") => {
            let (listen, login) = (
                arg(&args, "--listen", "127.0.0.1:0"),
                arg(&args, "--login", ""),
            );
            if !cake_sign::PASSKEY {
                bail!("{}: there is no sign page to serve", cake_sign::TOUCH_ID_ONLY);
            }
            if login.is_empty() {
                bail!(
                    "usage: cake serve sign --listen 127.0.0.1:PORT --login <tailnet login> [--state D]"
                );
            }
            cake_sign::serve::check_loopback(&listen)?;
            let l = std::net::TcpListener::bind(&listen)?;
            println!("listening on http://{}", l.local_addr()?);
            std::sync::Arc::new(cake_sign::serve::Gate {
                state: PathBuf::from(arg(
                    &args,
                    "--state",
                    &format!(
                        "{}/.local/state/cake",
                        std::env::var("HOME").unwrap_or_default()
                    ),
                )),
                root: cake_sign::root_spki(),
                cfg: cake_sign::Config::load(),
                login,
            })
            .serve(l)?;
        }
        // test builds only: a software key standing in for the Secure Enclave signer
        #[cfg(feature = "test-signers")]
        Some("__test-sign") => {
            use std::io::Read;
            let mut secret = [0u8; 32];
            let hex = args.get(1).map(String::as_str).unwrap_or("");
            for (i, b) in secret.iter_mut().enumerate() {
                *b = u8::from_str_radix(hex.get(2 * i..2 * i + 2).unwrap_or("00"), 16)?;
            }
            let mut bytes = Vec::new();
            std::io::stdin().read_to_end(&mut bytes)?;
            println!("{}", cake_sign::testkey::sign(&secret, &bytes));
        }
        Some("serve") if args.get(1).map(String::as_str) == Some("ui") => {
            // read-mostly HTTP (ui.rs): GET only, no GitHub calls; loopback only, Host-checked
            let t = arg(&args, "--targets", "");
            if t.is_empty() {
                bail!(
                    "usage: cake serve ui --targets <toml> --listen 127.0.0.1:PORT [--allow-host NAME]..."
                );
            }
            let listen = arg(&args, "--listen", "127.0.0.1:0");
            ui::check_loopback(&listen)?;
            let allow: Vec<String> = args
                .windows(2)
                .filter(|w| w[0] == "--allow-host")
                .map(|w| w[1].clone())
                .collect();
            let l = std::net::TcpListener::bind(&listen)?;
            let targets_path = std::path::Path::new(&t);
            let shop_dir = targets_path.parent().map(std::path::Path::to_path_buf);
            let mut ui = ui::Ui::new(
                std::env::current_exe()?.to_string_lossy().to_string(),
                ui::load_targets(targets_path)?,
                allow,
                shop_dir,
            );
            // --demo / --public: no link to a tailnet address on any page, so a crawl of them can
            // be published (--public: the diff links go to github.com, for repos public there)
            let has = |f: &str| args.iter().any(|a| a == f);
            if has("--public") {
                ui.links = ui::Links::GitHub;
            } else if has("--demo") {
                ui.links = ui::Links::None;
            }
            let ui = std::sync::Arc::new(ui);
            println!("listening on http://{}", l.local_addr()?);
            ui.serve(l)?;
        }
        Some("release-gate") => {
            // is one exact commit proven for a release (release.rs)? reads only
            let client = cake_gh::client::Client::ambient(&github_base(&args));
            let sha = arg(&args, "--sha", "");
            let need: Vec<String> = args
                .windows(2)
                .filter(|w| w[0] == "--check")
                .map(|w| w[1].clone())
                .collect();
            let why = release::unproven(
                &mut |p: &str| gh_get(&client, p),
                &arg(&args, "--github-repo", ""),
                &sha,
                &arg(&args, "--on", "main"),
                &need,
            )?;
            for x in &why {
                eprintln!("{x}");
            }
            if !why.is_empty() {
                bail!("{sha} is not proven: {} problem(s); no release from it", why.len());
            }
            println!("{sha} is proven: {}", need.join(", "));
        }
        Some("deps") => {
            // what each slice needs from a later owner, and the move that fixes it
            let cut = load()?;
            let base = base_of(&cut);
            let us = tree::units(&repo, &base, &wip)?;
            let cut =
                selector::attached(&cut, &repo, &base, &wip, Some(&us), prev_lock().as_ref())?;
            let owned = match resolve(&us, &cut) {
                Ok(o) => o,
                Err(p) => {
                    for x in &p {
                        eprintln!("{x}");
                    }
                    bail!("the plan does not resolve: {} problem(s)", p.len());
                }
            };
            let ds = lock::dependencies(&repo, &base, &wip, &cut, &us, &owned)?;
            if as_json {
                show(json!({ "deps": ds }));
            } else if ds.is_empty() {
                println!("no slice needs anything from a later one");
            } else {
                for d in &ds {
                    println!("{d}");
                }
            }
            if !ds.is_empty() {
                bail!("{} dependenc(ies) on later owners", ds.len());
            }
        }
        Some("runs") => {
            // the run records `cake land --queue` writes (runs.rs): read-only, no GitHub call
            match args.get(1).map(String::as_str) {
                None => runs::list()?,
                Some("tail") | Some("stop") => {
                    let Some(id) = args.get(2) else {
                        bail!("usage: cake runs {} <id>", args[1]);
                    };
                    if args[1] == "tail" {
                        runs::tail(id)?;
                    } else {
                        runs::stop(id)?;
                    }
                }
                Some(other) => bail!("usage: cake runs | cake runs tail <id> | cake runs stop <id> (not: {other})"),
            }
        }
        Some("land")
            if args.iter().any(|a| a == "--detach")
                && args.iter().any(|a| a == "--queue" || a == "--prs") =>
        {
            // the same run, started again in a session of its own; returns at once (runs.rs)
            land_prs::detach(&args)?;
        }
        Some("land") if args.iter().any(|a| a == "--queue" || a == "--prs") => {
            // ordinary pull requests, not a plan's slices (land_prs.rs): no plan is read. Each is
            // put on the trunk as one commit signed by the user's own git key, pushed to its
            // branch with a lease, and squash-merged once its checks pass. Dry run unless --apply.
            if !land_prs::run(&args)? {
                std::process::exit(1);
            }
        }
        Some("land") => {
            // a bors-style queue (cake-gh land.rs): the longest ready run from the bottom of the
            // first ready chain lands one PR at a time from the bottom. Dry run unless --apply.
            valued(&args, "--wip")?;
            let cut = load()?;
            let gh_repo = arg(&args, "--github-repo", "");
            let url = arg(&args, "--github", "");
            if gh_repo.is_empty() || url.is_empty() {
                bail!(
                    "usage: cake land --github-repo owner/name --github gh|http://127.0.0.1:PORT [--apply]"
                );
            }
            // typed words: the squash says what the records say, so they are read and checked here.
            // Not asked for here, or not readable here, is no answer: GitHub's trunk is asked (below)
            let base = base_of(&cut);
            let typed = cake_core::words::asked(&repo, &base, &wip)
                .inspect_err(|e| eprintln!("whether {wip} here asks for typed words cannot be read: {e:#}"))
                .is_ok_and(|at| at.is_some());
            let (ws, iced) = if typed {
                let iced = lock::ice(&repo, &base, &wip, &plan_text()?, &cut).map_err(|why| {
                    let why: Vec<String> = why.iter().map(|w| w.to_string()).collect();
                    anyhow::anyhow!("not iced; not landing:\n{}", why.join("\n"))
                })?;
                (derived_wants(&repo, &base, &wip, &cut, &iced, &args)?.0, Some(iced))
            } else {
                (cake_gh::wants(&cut)?, None)
            };
            // every GitHub request of this landing, as the declared account when there is one
            let client = github_client(&args, &url, &gh_repo)?;
            let Some((open, _)) = github_state(&args, Some(&client), &gh_repo, &heads_of(&cut))?
            else {
                bail!("cake land reads GitHub through --github");
            };
            if !typed {
                untyped_on_github(&client, &gh_repo, cut.trunk(), &wip)?;
            }
            let pins = pins_now(&args)?;
            let trunk = cut.trunk().to_string();
            let get = |path: String| -> Result<serde_json::Value> {
                let (st, v) = client.send(
                    &cake_gh::Request {
                        method: "GET".into(),
                        path: path.clone(),
                        body: serde_json::Value::Null,
                        slice: None,
                    },
                )?;
                if st >= 300 {
                    bail!("GET {path} -> {st}: {v}");
                }
                Ok(v)
            };
            // --approval <id>: a signed approval naming this plan's sha256. With --accept-failed
            // ci-definition (accept.rs) it is Bobby's only; alone, it is the approval a landing
            // that touches an approvers.rs class needs, from a signer the policy allows
            let policy = approvers::Policy::compiled()?;
            let accept_name = arg(&args, "--accept-failed", "");
            let approval_id = arg(&args, "--approval", "");
            let signers: Vec<String> = if accept_name.is_empty() {
                policy.signers()
            } else {
                vec![approvers::BOBBY.into()]
            };
            let approved = match (accept_name.as_str(), approval_id.as_str()) {
                ("", "") => None,
                (a, _) if !a.is_empty() && a != accept::ACCEPTABLE => {
                    bail!(
                        "--accept-failed takes exactly `{}`, not {a:?}",
                        accept::ACCEPTABLE
                    )
                }
                (_, "") => bail!("--accept-failed needs --approval <chitin msg id>"),
                (_, id) => {
                    let chitin = std::env::var("CAKE_CHITIN").unwrap_or_else(|_| "chitin".into());
                    let chitin_state = std::env::var("CHITIN_STATE_DIR")
                        .map(PathBuf::from)
                        .unwrap_or_else(|_| {
                            PathBuf::from(std::env::var("HOME").unwrap_or_default())
                                .join(".local/state/chitin")
                        });
                    let s: Vec<&str> = signers.iter().map(String::as_str).collect();
                    let ap = approval(&chitin, &chitin_state, id, &s)?;
                    // the plan as approved: the same plan, wip and lock, with no pins
                    // a pins file that does not exist reads as no pins
                    let no_pins =
                        std::env::temp_dir().join(format!("cake-no-pins-{}", std::process::id()));
                    let me = std::env::current_exe()?;
                    let o = std::process::Command::new(me)
                        .args([
                            "serve",
                            "pr",
                            "--dry-run",
                            "--json",
                            "--github-repo",
                            &gh_repo,
                        ])
                        .args([
                            "--repo",
                            &repo.to_string_lossy(),
                            "--plan",
                            &plan,
                            "--wip",
                            &wip,
                            "--lock",
                            &lock_file,
                        ])
                        .arg("--pins")
                        .arg(no_pins.join("cake.pins"))
                        .output()?;
                    if !o.status.success() {
                        bail!(
                            "the approved plan's dry run failed: {}",
                            String::from_utf8_lossy(&o.stderr).trim()
                        );
                    }
                    let v: serde_json::Value = serde_json::from_slice(&o.stdout)?;
                    let sha = v["plan_sha256"].as_str().unwrap_or("").to_string();
                    if sha.is_empty() || !ap.text.contains(&sha) {
                        bail!(
                            "approval {} does not name this plan (sha256 {sha}); its text: {:?}; nothing lands",
                            ap.msg_id,
                            ap.text
                        );
                    }
                    Some((ap, sha))
                }
            };
            let accepting = approved.clone().filter(|_| !accept_name.is_empty());
            let accept_check = accepting.as_ref().map(|_| accept::ACCEPTABLE);
            // the checks the trunk's rules require: one with no run on a head is not in that head's
            // check runs at all, so it is read here and held against every head (land.rs
            // `Checks::requiring`). Unreadable rules land nothing.
            let required = cake_gh::read::required_checks(&serde_json::Value::Array(
                cake_gh::read::get_all(
                    &mut |p| get(p.to_string()),
                    &format!(
                        "/repos/{gh_repo}/rules/branches/{}",
                        cake_gh::read::enc(&trunk)
                    ),
                    None,
                )?,
            ));
            let mut runs_of: std::collections::BTreeMap<String, Vec<cake_gh::land::Run>> =
                Default::default();
            // --landed SLICE (repeatable): this run already merged it (one PR at a time, below)
            let landed: Vec<String> = args
                .windows(2)
                .filter(|w| w[0] == "--landed")
                .map(|w| w[1].clone())
                .collect();
            let landing = cake_gh::land::plan_land_after(
                &ws,
                &gh_repo,
                &open,
                &trunk,
                &|s| pins.get(s).is_some(),
                &mut |sha| {
                    let v = cake_gh::land::check_runs(
                        &mut |p: &str| get(p.to_string()),
                        &format!("/repos/{gh_repo}/commits/{sha}/check-runs"),
                    )?;
                    runs_of.insert(sha.to_string(), cake_gh::land::runs(&v)?);
                    cake_gh::land::Checks::from_github_accepting(&v, accept_check)?
                        .requiring(&v, &required)
                },
                &landed,
            )?;
            let apply = args.iter().any(|a| a == "--apply");
            // typed words: a slice this wip does not have, a held one, or one whose title or description
            // was edited since cake sent it does not land; asked before anyone is asked to sign
            let lands = landing.request.as_ref().and_then(|r| r.path.rsplit('/').nth(1)?.parse::<u64>().ok());
            let landing_pr = open.iter().find(|p| Some(p.number) == lands);
            if !typed && landing_pr.is_some_and(|p| p.body.lines().any(|l| l.starts_with(cake_core::words::RECORDS))) {
                bail!("its description is derived from typed words, and {wip} here does not have {}: land it from its wip; nothing was sent", cake_core::words::CONFIG);
            }
            if let Some(iced) = &iced
                && let Some(p) = landing_pr
                && let Some(w) = ws.list.iter().find(|w| w.head == p.head)
            {
                let edits = cake_gh::hand_edits(w, p);
                let why = match &w.held {
                    _ if !has_slice(&repo, iced, &w.slice) => {
                        Some(format!("this wip does not have slice {}; land it from its wip", w.slice))
                    }
                    Some(why) => Some(format!("held: {why}")),
                    // an app's footer is no edit, but GitHub acts on it as on the rest
                    None if cake_core::safe::acts(cake_gh::app_footer(&p.body).1).contains(&cake_core::safe::CLOSES) => {
                        Some(format!("its description's app footer has {}", cake_core::safe::CLOSES))
                    }
                    None if edits.is_empty() => None,
                    None => Some(format!(
                        "its {} on GitHub is not what its records say (`cake serve pr --update --dry-run` shows both)",
                        edits.join(" and ")
                    )),
                };
                match why {
                    Some(why) if apply => bail!("#{}: {why}; nothing was sent", p.number),
                    Some(why) => eprintln!("refused when applied: #{}: {why}", p.number),
                    None => {}
                }
            }
            // the record of a landing past a failed check: printed, logged, commented, in the commit
            // the record of this merge call: one audit line (always), printed and commented on the
            // PR when it lands past a failed check
            let mut record = match &landing.request {
                Some(req) => {
                    let top: u64 = req
                        .path
                        .rsplit('/')
                        .nth(1)
                        .and_then(|n| n.parse().ok())
                        .unwrap_or(0);
                    // the slices this request lands: the ready run up to the PR it merges
                    let upto = landing
                        .steps
                        .iter()
                        .position(|s| s.pr == Some(top))
                        .unwrap_or(0);
                    let first = landing.steps[..=upto]
                        .iter()
                        .rposition(|s| !s.ready)
                        .map_or(0, |i| i + 1);
                    let slices = landing.steps[first..=upto]
                        .iter()
                        .filter(|s| s.ready)
                        .map(|s| {
                            let head = open
                                .iter()
                                .find(|p| Some(p.number) == s.pr)
                                .map(|p| p.head_sha.clone())
                                .unwrap_or_default();
                            accept::SliceRecord {
                                slice: s.slice.clone(),
                                pr: s.pr,
                                checks: runs_of.get(&head).cloned().unwrap_or_default(),
                                head_sha: head,
                            }
                        })
                        .collect();
                    let stack = get(format!("/repos/{gh_repo}/pulls/{top}"))
                        .ok()
                        .and_then(|v| v["stack"]["number"].as_u64());
                    Some(accept::Record {
                        at: format!("unix:{ts}"),
                        repo: gh_repo.clone(),
                        stack,
                        merge_index: landed.len() + 1,
                        status: None,
                        reason: None,
                        merged_at: None,
                        plan_sha256: accepting.as_ref().map(|(_, sha)| sha.clone()),
                        accepted_failed: accepting.as_ref().map(|_| accept::ACCEPTABLE.into()),
                        approval: accepting.as_ref().map(|(ap, _)| ap.clone()),
                        signatures_ruling: None,
                        merge_signature: None,
                        off_signed_base: None,
                        signed_base_unchecked: None,
                        classes: vec![],
                        slices,
                        landing_pr: Some(top),
                        applied: apply,
                        result: serde_json::Value::Null,
                    })
                }
                None => None,
            };
            // approvers.rs: what the run touches (trunk merge base to the top head, read from the
            // local --repo) and whether --approval's signer may land it; unreadable = refused
            let mut class_refusal: Option<String> = None;
            if let (true, Some(req), Some(r)) = (
                policy.covers(&gh_repo),
                landing.request.as_ref(),
                record.as_mut(),
            ) {
                let head = req.body["sha"].as_str().unwrap_or("").to_string();
                let classified = (|| -> Result<Vec<approvers::Hit>> {
                    let cmp = get(format!("/repos/{gh_repo}/compare/{trunk}...{head}"))?;
                    let base = cmp["merge_base_commit"]["sha"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("compare {trunk}...{head}: no merge base"))?
                        .to_string();
                    let evals = cake_gh::land::check_runs(
                        &mut |p: &str| get(p.to_string()),
                        &format!("/repos/{gh_repo}/commits/{head}/check-runs?check_name=eval"),
                    )?;
                    let eval_green_at = evals["check_runs"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|c| c["conclusion"] == "success")
                        .filter_map(|c| c["completed_at"].as_str().and_then(approvers::unix))
                        .max();
                    let cs = approvers::changes(&repo, &base, &head)?;
                    Ok(approvers::classify_all(
                        &policy,
                        &cs,
                        approvers::Clock {
                            eval_green_at,
                            now: ts,
                        },
                    ))
                })();
                match classified {
                    Err(e) => class_refusal = Some(format!("cannot classify the run: {e:#}")),
                    Ok(hits) if hits.is_empty() => {}
                    Ok(hits) => {
                        let need = policy.required(&hits);
                        let names: Vec<&str> = need.iter().map(String::as_str).collect();
                        match &approved {
                            Some((ap, sha)) if need.contains(&ap.from) => {
                                if r.approval.is_none() {
                                    r.approval = Some(ap.clone());
                                    r.plan_sha256 = Some(sha.clone());
                                }
                            }
                            Some((ap, _)) => {
                                class_refusal = Some(format!(
                                    "approval {} is from {}; this run needs {}",
                                    ap.msg_id,
                                    ap.from,
                                    names.join(" or ")
                                ))
                            }
                            None => {
                                class_refusal = Some(format!(
                                    "this run needs --approval <chitin msg id> naming its plan sha256, from {}",
                                    names.join(" or ")
                                ))
                            }
                        }
                        r.classes = hits;
                    }
                }
                if let Some(why) = &class_refusal {
                    eprintln!("{} #{}: {why}", gh_repo, r.landing_pr.unwrap_or(0));
                    for h in &r.classes {
                        eprintln!("  {} {}: {}", h.class.name(), h.path, h.why);
                    }
                }
            }
            let mut landing = landing;
            if let (Some(m), Some(req)) = (
                record.as_ref().and_then(|r| r.commit_message(typed)),
                landing.request.as_mut(),
            ) {
                req.body["commit_message"] = json!(m);
            }
            if let Some(r) = &record
                && !as_json
                && accepting.is_some()
            {
                println!("{}", r.markdown());
            }
            let mut result = serde_json::Value::Null;
            let state_dir = PathBuf::from(arg(
                &args,
                "--state",
                &format!(
                    "{}/.local/state/cake",
                    std::env::var("HOME").unwrap_or_default()
                ),
            ));
            // --signatures-ruling <id>: a repo that requires signed commits refuses cake's unsigned
            // (deterministic) slice commits; Bobby's standing ruling for that repo lets a landing
            // whose every check is green pass the rules for that alone
            let ruling_id = arg(&args, "--signatures-ruling", "");
            if let (false, Some(req)) = (ruling_id.is_empty(), landing.request.as_mut()) {
                // a ruling names the one repo it covers (bdelanghe/home: c36f10d5; bdelanghe/cake:
                // 774b3a0e); it covers no other
                // with --accept-failed too: the approval covers a failed check, the ruling the
                // unsigned commits of slices whose checks are all green
                let chitin = std::env::var("CAKE_CHITIN").unwrap_or_else(|_| "chitin".into());
                let chitin_state = std::env::var("CHITIN_STATE_DIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| {
                        PathBuf::from(std::env::var("HOME").unwrap_or_default())
                            .join(".local/state/chitin")
                    });
                let ru = approval(&chitin, &chitin_state, &ruling_id, &[approvers::BOBBY])?;
                if !accept::ruling_covers(&ru.text, &gh_repo) {
                    bail!(
                        "{} is not the signed-commits ruling for {gh_repo}; its text: {:?}",
                        ru.msg_id,
                        ru.text
                    );
                }
                // every check of every slice this request lands is green: Checks::Green, nothing
                // accepted (land.rs already refuses anything else as not ready)
                req.body["bypass_rules"] = json!(true);
                if let Some(r) = record.as_mut() {
                    r.signatures_ruling = Some(ru);
                    r.reason = Some("bypass_rules for unsigned PR commits only (required_signatures); every check green; the squash on main is GitHub-signed".into());
                }
            }
            if let (true, Some(why), Some(r)) = (apply, &class_refusal, record.as_mut()) {
                r.status = Some("refused".into());
                r.reason = Some(why.clone());
                accept::append_audit(&state_dir, r)?;
                bail!("{why}; nothing was sent");
            }
            // empathic/*: cake merges nothing there but on Bobby's own signature over exactly this
            // merge (repo, PR number, base branch, head sha, merge method, and whether it bypasses
            // the branch's rules). cake asks for it itself (Touch ID; one passkey link only in a `passkey` build),
            // verifies it against his compiled-in key, asks GitHub once more whether the pull
            // request is still what was signed, and only then sends (crates/cake-sign). This gate
            // is cake's own: it binds what cake sends, not what GitHub accepts from anyone else.
            //
            // Whose repository it is, is not taken from the argument alone: GitHub is asked what
            // it calls the pull request's repository (a renamed or transferred one answers under
            // its old name), and an argument that is not plainly owner/name is held to the gate.
            let landing_pr: u64 = landing
                .request
                .as_ref()
                .and_then(|r| r.path.rsplit('/').nth(1))
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            let seen = match (apply, &landing.request) {
                (true, Some(_)) => Some(get(format!("/repos/{gh_repo}/pulls/{landing_pr}"))),
                _ => None,
            };
            let empathic = |r: &str| {
                r.split('/')
                    .next()
                    .is_some_and(|o| o.eq_ignore_ascii_case("empathic"))
            };
            // a read that failed, or that does not say whose repository this is, is held to the
            // gate too: not knowing is not a way around it
            let gated = empathic(&gh_repo)
                || cake_sign::repo_name(&gh_repo).is_err()
                || seen.as_ref().is_some_and(|s| {
                    s.as_ref()
                        .ok()
                        .and_then(|p| p["base"]["repo"]["full_name"].as_str())
                        .is_none_or(empathic)
                });
            if let (Some(seen), Some(req), true) = (seen, landing.request.as_mut(), gated) {
                use anyhow::Context;
                let no = format!(
                    "{gh_repo}: cake lands nothing here without Bobby's signature; nothing was sent"
                );
                let signed = (|| -> Result<cake_sign::Proof> {
                    let st = cake_sign::Statement::new(
                        &gh_repo,
                        landing_pr,
                        req.body["sha"].as_str().unwrap_or(""),
                        req.body["merge_method"].as_str().unwrap_or(""),
                        &trunk,
                        req.body["bypass_rules"] == true,
                    )?;
                    // before asking for a signature: is this the pull request the line names
                    st.matches(&seen.context("GitHub did not return the pull request")?)?;
                    if typed && let [found, ..] = cake_core::safe::acts(&st.text())[..] {
                        bail!("the line to sign has {found}, and it goes into the commit message");
                    }
                    let mode = cake_sign::Mode::parse(&arg(&args, "--sign", "auto"))?;
                    let wait: u64 = arg(&args, "--sign-wait", "900")
                        .parse()
                        .context("--sign-wait takes seconds")?;
                    let proof = cake_sign::obtain(
                        &st,
                        &state_dir,
                        &cake_sign::Config::load(),
                        &cake_sign::root_spki(),
                        mode,
                        wait,
                        &mut std::io::stderr(),
                    )?;
                    // after it: signing can take minutes, and a base can be edited meanwhile
                    st.matches(&get(format!("/repos/{gh_repo}/pulls/{landing_pr}"))?)
                        .context("the pull request changed after it was signed for")?;
                    Ok(proof)
                })();
                let proof = match signed {
                    Ok(p) => p,
                    Err(e) => {
                        if let Some(r) = record.as_mut() {
                            r.status = Some("refused".into());
                            r.reason = Some(format!("{e:#}"));
                            accept::append_audit(&state_dir, r)?;
                        }
                        return Err(e.context(no));
                    }
                };
                let audit = if typed { "cake's audit log" } else { "<cake state>/land-audit.jsonl" };
                let line = format!(
                    "Landed by cake land on Bobby's {} signature {} over `{}`. Audit: {audit}.",
                    proof.by, proof.reference, proof.text
                );
                // a passkey landing says so on main too: its notice is the last paragraph of
                // the squash commit's message
                let line = match &proof.notice {
                    Some(n) => format!("{line}\n\n{n}"),
                    None => line,
                };
                req.body["commit_message"] = json!(match req.body["commit_message"].as_str() {
                    Some(m) => format!("{m}\n\n{line}"),
                    None => line,
                });
                let whole = req.body["commit_message"].as_str().unwrap_or("");
                if typed && let [found, ..] = cake_core::safe::acts(whole)[..] {
                    bail!("the commit message with its signing line has {found}; {no}");
                }
                // A passkey landing carries a notice: `obtain` already wrote it to stderr, it is
                // in the commit message above, and here it goes into the audit record with the proof. This is where a push
                // notice to Bobby would hook in (`proof.notice` is `Some` exactly when a passkey
                // approved); cake sends no message to anyone today.
                if let Some(r) = record.as_mut() {
                    r.merge_signature = Some(proof);
                }
            }
            if let (true, Some(req)) = (apply, &landing.request) {
                let (st, v) = client.send(req)?;
                if st >= 300 {
                    result = json!({ "status": "refused", "reason": v, "http": st });
                } else {
                    // the merge happens in the background: ask until it is merged or failed
                    let uuid = v["details"]["uuid"].as_str().unwrap_or("").to_string();
                    // 30 asks, 4 s apart. CAKE_LAND_POLL_MS shortens the pause (the tests do); it
                    // cannot make a pending merge read as merged, only make cake give up sooner,
                    // and giving up is a non-zero exit
                    let pause = std::env::var("CAKE_LAND_POLL_MS")
                        .ok()
                        .and_then(|v| v.parse::<u64>().ok())
                        .map_or(4000, |ms| ms.min(4000));
                    for _ in 0..30 {
                        let r = get(format!("{}/{uuid}", req.path))?;
                        if r["status"] != "pending" {
                            result = r;
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(pause));
                    }
                    // GitHub never said merged or failed: cake stops asking, and says that it did.
                    // Nothing below looks at the pull request again, so nothing here knows whether
                    // it landed, or on which base
                    if result.is_null() {
                        let why = "GitHub accepted the merge and had not finished it after two minutes; cake stopped asking, so nothing here checked whether it landed or on which base";
                        eprintln!("{gh_repo} #{landing_pr}: {why}");
                        result = json!({ "status": "pending", "details": { "message": why } });
                    }
                }
                // the record: the audit line always; the PR comment only on a merge, so a refused
                // or failed landing never leaves a comment that reads as landed
                if let Some(r) = record.as_mut() {
                    r.result = result.clone();
                    r.status = result["status"].as_str().map(String::from);
                    r.reason = match r.status.as_deref() {
                        Some("merged") => r.reason.take(),
                        _ => Some(
                            result["reason"]["details"]["message"]
                                .as_str()
                                .or(result["details"]["message"].as_str())
                                .map(String::from)
                                .unwrap_or_else(|| result.to_string()),
                        ),
                    };
                    if r.status.as_deref() == Some("merged") {
                        let read = get(format!(
                            "/repos/{gh_repo}/pulls/{}",
                            r.landing_pr.unwrap_or(0)
                        ));
                        let after = read.as_ref().ok();
                        r.merged_at =
                            after.and_then(|v| v["merged_at"].as_str().map(String::from));
                        // a signed landing names its base. Between cake's last look and GitHub
                        // doing the merge the base could still be changed (`sha` pins the head
                        // only), so look once more: this cannot undo the merge, it can say so
                        // Three answers, kept apart: the base is the signed one (nothing said), it
                        // is another one, or it could not be read, which is not knowing and is
                        // not reported as a merge off the base
                        if r.merge_signature.is_some() {
                            let n = r.landing_pr.unwrap_or(0);
                            match (&read, after.and_then(|v| v["base"]["ref"].as_str())) {
                                (_, Some(b)) if b == trunk => {}
                                (_, Some(b)) => {
                                    let why = format!(
                                        "MERGED OFF THE SIGNED BASE: the signature names `{trunk}`, and after the merge the pull request's base is `{b}`"
                                    );
                                    eprintln!("{gh_repo} #{n}: {why}");
                                    r.off_signed_base = Some(why);
                                }
                                (read, None) => {
                                    let because = match read {
                                        Err(e) => format!("the read failed ({e:#})"),
                                        Ok(_) => "GitHub's answer names no base".to_string(),
                                    };
                                    let why = format!(
                                        "merged, and the pull request's base could not be read afterwards: {because}; it was not checked against the signed base `{trunk}`"
                                    );
                                    eprintln!("{gh_repo} #{n}: {why}");
                                    r.signed_base_unchecked = Some(why);
                                }
                            }
                        }
                    }
                    accept::append_audit(&state_dir, r)?;
                    if result["status"] == "merged" && accepting.is_some() {
                        let n = r.landing_pr.unwrap_or(0);
                        let (st, v) = client.send(
                            &cake_gh::Request {
                                method: "POST".into(),
                                path: format!("/repos/{gh_repo}/issues/{n}/comments"),
                                body: json!({ "body": r.markdown() }),
                                slice: None,
                            },
                        )?;
                        if st >= 300 {
                            eprintln!(
                                "landed, but the audit comment on #{n} failed: {st}: {v} (the audit line is written)"
                            );
                        }
                    }
                }
                if result["status"] == "refused" {
                    bail!(
                        "{} {} -> refused: {}",
                        req.method,
                        req.path,
                        result["reason"]
                    );
                }
            }
            if as_json {
                show(
                    json!({"steps": landing.steps, "request": landing.request, "applied": apply, "result": result, "accepted": record}),
                );
            } else {
                for s in &landing.steps {
                    println!(
                        "{} {}{}: {}",
                        if s.ready { "land" } else { "wait" },
                        s.slice,
                        s.pr.map(|n| format!(" (#{n})")).unwrap_or_default(),
                        s.why
                    );
                }
                match (&landing.request, apply) {
                    (None, _) => println!("nothing is ready to land"),
                    (Some(r), false) => {
                        println!("dry run: would send {} {}\n  {}", r.method, r.path, r.body)
                    }
                    (Some(_), true) => println!(
                        "{}: {}",
                        result["status"].as_str().unwrap_or("?"),
                        result["details"]
                    ),
                }
            }
            if apply && landing.request.is_some() && result["status"] != "merged" {
                bail!("the landing did not merge: {result}");
            }
            // a run landed past a failed check goes one PR at a time (land.rs): land the next one
            let landed_to = landing.request.as_ref().and_then(|r| {
                r.path
                    .rsplit('/')
                    .nth(1)
                    .and_then(|n| n.parse::<u64>().ok())
            });
            // a restacked PR has a new head whose checks have not run yet: the next landing waits
            // for them (a later `cake land`), never the old head's green
            let mut restacked = 0;
            if apply && result["status"] == "merged" {
                restacked =
                    restack_after(&repo, &args, &client, &trunk, &open, &landing.steps, landed_to)?;
            }
            let more = landing
                .steps
                .iter()
                .skip_while(|s| s.pr != landed_to)
                .skip(1)
                .any(|s| s.ready);
            if apply && result["status"] == "merged" && more && restacked == 0 {
                let now_landed: Vec<String> = landing
                    .steps
                    .iter()
                    .take_while(|s| s.pr != landed_to)
                    .chain(landing.steps.iter().filter(|s| s.pr == landed_to))
                    .map(|s| s.slice.clone())
                    .collect();
                // GitHub retargets the next PR onto the trunk after the merge: give it a moment
                std::thread::sleep(std::time::Duration::from_secs(5));
                let st = std::process::Command::new(std::env::current_exe()?)
                    .args(&args)
                    .args(now_landed.iter().flat_map(|s| ["--landed", s.as_str()]))
                    .status()?;
                if !st.success() {
                    bail!("landing the rest of the run failed");
                }
            }
        }
        Some("stand") => {
            // the one verb that rebases the wip (cake-core stand.rs): a dry run unless --apply
            let apply = args.iter().any(|a| a == "--apply");
            let remote = arg(&args, "--remote", "origin");
            let wip_arg = args
                .iter()
                .any(|a| a == "--wip")
                .then(|| arg(&args, "--wip", ""));
            let onto = args
                .iter()
                .any(|a| a == "--onto")
                .then(|| arg(&args, "--onto", ""));
            if args.iter().any(|a| a == "--all") {
                // every wip of a targets file, each on its own (standing.rs)
                for f in [
                    "--push", "--onto", "--wip", "--fetch", "--flatten", "--from", "--resolve",
                    "--restack", "--merge", "--rebase",
                ] {
                    if args.iter().any(|a| a == f) {
                        bail!(
                            "cake stand --all stands every wip of --targets by its own plan and remote; {f} is not taken with it; nothing was done"
                        );
                    }
                }
                valued(&args, "--targets")?;
                let t = arg(&args, "--targets", "");
                if t.is_empty() {
                    bail!(
                        "usage: cake stand --all --targets <toml> [--github gh] [--apply] [--json]"
                    );
                }
                let targets = ui::load_targets(std::path::Path::new(&t))?;
                let cake = std::env::current_exe()?.to_string_lossy().to_string();
                let github = github_base(&args);
                let opts = standing::Opts {
                    cake: &cake,
                    github: &github,
                    apply,
                    now: ts,
                    // an Empathic wip waits for its signed order here, declaration or not
                    unattended: false,
                    audit: None,
                };
                let done: Vec<standing::Outcome> = targets
                    .wips
                    .iter()
                    .map(|w| standing::stand_target(w, &opts))
                    .collect();
                if as_json {
                    show(serde_json::to_value(&done)?);
                } else {
                    for o in &done {
                        out(&format!("{}\n", o.line()));
                    }
                }
                // a clone another run holds is that run's: not a failure here. Origin not
                // reached is one: this run keeps no count of passes to tell a blip from a loss
                let n = done
                    .iter()
                    .filter(|o| {
                        o.needs_attention()
                            || o.transient.as_deref() == Some(standing::TRANSIENT_FETCH)
                    })
                    .count();
                if n > 0 {
                    bail!(
                        "{n} of {} wip(s) need their owner (see above): left untouched, or stood and not finished",
                        done.len()
                    );
                }
                return Ok(());
            }
            if args.iter().any(|a| a == "--push") {
                // the step --apply leaves: push the stood wip, leased, never a trunk (wip_push.rs)
                for f in [
                    "--onto", "--fetch", "--flatten", "--from", "--resolve", "--restack", "--merge",
                    "--rebase",
                ] {
                    if args.iter().any(|a| a == f) {
                        bail!(
                            "cake stand --push only pushes the wip the stand already moved; {f} belongs to the stand itself (run it first, without --push); nothing was done"
                        );
                    }
                }
                valued(&args, "--wip")?;
                valued(&args, "--github-repo")?;
                let github_repo = arg(&args, "--github-repo", "");
                if github_repo.is_empty() {
                    bail!(
                        "cake stand --push needs --github-repo o/r: GitHub's default branch for it is read, and never pushed to; nothing was sent"
                    );
                }
                let wip = match wip_arg {
                    Some(w) => w,
                    None => {
                        let o = std::process::Command::new("git")
                            .arg("-C")
                            .arg(&repo)
                            .args(["symbolic-ref", "-q", "--short", "HEAD"])
                            .output()?;
                        String::from_utf8_lossy(&o.stdout).trim().to_string()
                    }
                };
                let done = wip_push::run(&wip_push::Opts {
                    repo: &repo,
                    remote: &remote,
                    wip: &wip,
                    github_repo: &github_repo,
                    github: &github_base(&args),
                    // a stand has no plan, so no plan trunk beyond GitHub's and the remote's
                    plan_trunk: None,
                    apply,
                    // never: where the push policy requires a signature, the push waits for
                    // the signer's order
                    unattended_wip_push: None,
                    // by hand: the local wip and origin's wip as this clone last fetched it
                    expect_source: None,
                    expect_lease: None,
                    audit: None,
                    // the compiled policy/push.toml
                    push_policy: None,
                })?;
                if as_json {
                    show(serde_json::to_value(&done)?);
                } else {
                    print!("{}", done.text());
                }
                return Ok(());
            }
            if args.iter().any(|a| a == "--fetch") {
                let st = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(["fetch", "--quiet", "--", &remote])
                    .status()?;
                if !st.success() {
                    bail!("git fetch {remote} failed: the remote tips would be stale");
                }
            }
            let opts = cake_core::stand::Opts {
                repo: repo.clone(),
                wip: wip_arg,
                onto,
                remote,
                plan: plan.clone(),
                apply,
                flatten: args.iter().any(|a| a == "--flatten"),
                from: args.iter().any(|a| a == "--from").then(|| arg(&args, "--from", "")),
                resolve: args.iter().any(|a| a == "--resolve").then(|| arg(&args, "--resolve", "")),
                restack: args.iter().any(|a| a == "--restack"),
                set_aside: None,
                now: ts,
            };
            // a pull request's branch is stood by a merge, so its signed commits stay as they are
            // (cake-core stand/merge.rs): the default for any branch that is not wip/*
            let replay_only = ["--flatten", "--from", "--resolve", "--restack"]
                .into_iter()
                .find(|f| args.iter().any(|a| a == f));
            let asked_merge = args.iter().any(|a| a == "--merge");
            if asked_merge && args.iter().any(|a| a == "--rebase") {
                bail!("cake stand takes --merge or --rebase, not both; nothing was done");
            }
            if let (true, Some(f)) = (asked_merge, replay_only) {
                bail!("{f} belongs to a rebase stand, not to --merge; nothing was done");
            }
            let branch = match &opts.wip {
                Some(b) => b.strip_prefix("refs/heads/").unwrap_or(b).to_string(),
                None => {
                    let o = std::process::Command::new("git")
                        .arg("-C")
                        .arg(&repo)
                        .args(["symbolic-ref", "-q", "--short", "HEAD"])
                        .output()?;
                    String::from_utf8_lossy(&o.stdout).trim().to_string()
                }
            };
            let by_merge = asked_merge
                || (replay_only.is_none()
                    && !args.iter().any(|a| a == "--rebase")
                    && !branch.is_empty()
                    && !branch.starts_with("wip/"));
            if by_merge {
                let mut m = cake_core::stand::merge::report(&opts)?;
                let refused = if apply {
                    cake_core::stand::merge::apply(&opts, &mut m).err()
                } else {
                    None
                };
                if as_json {
                    show(serde_json::to_value(&m)?);
                } else {
                    print!("{}", m.text());
                }
                if let Some(e) = refused {
                    bail!("{e}");
                }
                if !m.refusals.is_empty() {
                    bail!("refused (see above): {} was not moved", m.branch);
                }
                return Ok(());
            }
            let mut rep = cake_core::stand::report(&opts)?;
            let refused = if apply {
                let e = cake_core::stand::apply(&opts, &mut rep).err();
                if let (Some(e), true) = (&e, rep.refusals.is_empty()) {
                    rep.error = Some(e.to_string());
                }
                e
            } else {
                None
            };
            if as_json {
                show(serde_json::to_value(&rep)?);
            } else {
                print!("{}", rep.text());
            }
            if let Some(e) = refused {
                bail!("{e}");
            }
            if rep.side_ref.is_some() {
                bail!("decisions remain (see above): the wip was not moved");
            }
            if !apply && !rep.clean {
                bail!(
                    "not clean: the local wip is not proven stale or equal, or something needs a human (see above)"
                );
            }
        }
        Some("sync") => {
            // after a landing (cake-core sync.rs): which slices the trunk has, by content; the plan
            // shrinks only once the author has rebased the wip onto it. Dry run unless --apply.
            let text = read_plan(&plan)?;
            let cut = Cut::load(&text)?;
            let onto = arg(&args, "--onto", &base_of(&cut));
            let Some(was) = prev_lock() else {
                bail!("cake sync reads {lock_file}: the cake as iced before the landing");
            };
            let marks = cake_core::sync::marks(&repo, &was, &onto, &mut |t| {
                Ok(cake_core::cargo::derive(&repo, t, &was.wip, None)?.map(|d| d.tree))
            })?;
            let landed: Vec<String> = marks
                .iter()
                .filter(|m| m.landed)
                .map(|m| m.slice.clone())
                .collect();
            let rebased = cake_core::sync::rebased(&repo, &onto, &wip);
            let mut new_plan: Option<String> = None;
            let eaten = landed.len() == cut.slices.len();
            if !landed.is_empty() && rebased && !eaten {
                // keep every remaining slice's branch: the new numbering must not rename it
                // a remote-tracking onto (`origin/main`): PRs on it go into the branch
                let branch = remote_branch(&repo, &onto);
                let first = cake_core::sync::shrink(
                    &text,
                    &landed,
                    &onto,
                    branch.as_deref(),
                    &Default::default(),
                )?;
                let after = Cut::parse(&first)?;
                let heads = cut
                    .slices
                    .iter()
                    .filter(|s| !landed.contains(&s.id))
                    .map(|s| (s.id.clone(), cake_gh::head_of(&cut, &s.id)))
                    .filter(|(id, h)| cake_gh::head_of(&after, id) != *h)
                    .collect();
                new_plan = Some(cake_core::sync::shrink(
                    &text,
                    &landed,
                    &onto,
                    branch.as_deref(),
                    &heads,
                )?);
            }
            let apply = args.iter().any(|a| a == "--apply");
            let mut written = false;
            if let (true, Some(p)) = (apply, &new_plan) {
                let c = Cut::parse(p)?;
                let now = lock::ice(&repo, &onto, &wip, p, &c).map_err(|why| {
                    anyhow::anyhow!(
                        "not iced after the sync, plan left unchanged: {}",
                        why.join("; ")
                    )
                })?;
                std::fs::write(&plan, p)?;
                let mut stamped = now.clone();
                lock::stamp(&mut stamped, Some(&was), ts);
                std::fs::write(&lock_file, stamped.to_toml())?;
                let pins_path = arg(&args, "--pins", "cake.pins");
                let mut pins = cake_core::pins::Pins::load(&pins_path)?;
                for l in &landed {
                    pins.unpin(l);
                }
                pins.save(&pins_path)?;
                written = true;
            }
            if as_json {
                show(json!({
                    "onto": onto, "marks": marks, "rebased": rebased,
                    "plan": new_plan, "written": written, "eaten": eaten,
                }));
            } else {
                for m in &marks {
                    println!(
                        "{} {}: {}",
                        if m.landed { "landed" } else { "open  " },
                        m.slice,
                        m.why
                    );
                }
                match (landed.is_empty(), rebased, written) {
                    (true, _, _) => println!("nothing has landed on {onto}"),
                    _ if eaten => println!(
                        "every slice has landed on {onto}: the cake is eaten (nothing left to plan)"
                    ),
                    (false, false, _) => println!(
                        "the plan waits: the wip is not rebased onto {onto} yet (only `cake stand --apply` rewrites it)"
                    ),
                    (false, true, false) => {
                        println!(
                            "dry run: --apply drops {} and re-bases the plan on {onto}",
                            landed.join(", ")
                        )
                    }
                    (false, true, true) => println!(
                        "dropped {}; the plan stands on {onto}; iced, cake.lock written",
                        landed.join(", ")
                    ),
                }
            }
        }
        Some("pr-slice") => {
            // is a pull request exactly one planned slice (pr_slice.rs)? reads only
            let (slice, why) = pr_slice::check(&pr_slice::Ask {
                repo: &repo,
                wip: &wip,
                plan: &arg(&args, "--plan", "cake/live/pr.toml"),
                base: &arg(&args, "--base", ""),
                pr_base: &arg(&args, "--pr-base", "main"),
                head: &arg(&args, "--head", "HEAD"),
            })?;
            for x in &why {
                eprintln!("{x}");
            }
            if !why.is_empty() {
                bail!("{slice}: not exactly its slice: {} problem(s)", why.len());
            }
            println!("{slice}: is exactly its slice, with its intent recorded");
        }
        Some("pr-words") => {
            // a words record for an intent that is recorded: the only change is one line in a .qual file
            let (from, issuer) = (args.get(1).cloned().unwrap_or_default(), arg(&args, "--issuer", ""));
            // no default: a flag left out never says a person wrote it
            let kind = arg(&args, "--issuer-type", "");
            let known = ["human", "ai"].contains(&kind.as_str());
            if from.is_empty() || from.starts_with("--") || issuer.is_empty() || issuer.starts_with("--") || !known {
                bail!("usage: cake pr-words BODY.json --issuer URI --issuer-type human|ai [--targets FILE] [--apply]");
            }
            let body = std::fs::read_to_string(&from).with_context(|| format!("read {from}"))?;
            let body: serde_json::Value = serde_json::from_str(&body).with_context(|| from.clone())?;
            let quals = cake_core::words::on_disk(&repo)?;
            let at = cake_gh::shop::iso_second(ts);
            let (file, line, text) = cake_core::words::write(&quals, &issuer, &kind, &at, &body).map_err(anyhow::Error::msg)?;
            if text.names_an_agent(&agent_names(&args).map_err(anyhow::Error::msg)?) {
                bail!("its words name an agent; nothing was written");
            }
            println!("{line}\n\n{}\n\n{}\n", text.title, text.commit());
            if args.iter().any(|a| a == "--apply") {
                let mut now = std::fs::read_to_string(repo.join(&file))?;
                if !now.is_empty() && !now.ends_with('\n') {
                    now.push('\n');
                }
                std::fs::write(repo.join(&file), now + &line + "\n")?;
                println!("written to {file}");
            } else {
                println!("dry run: --apply adds the first line to {file}");
            }
        }
        Some("bake") => {
            valued(&args, "--only")?;
            let text = plan_text()?;
            let cut = cut_of(&text)?;
            let base = base_of(&cut);
            let iced = match lock::ice(&repo, &base, &wip, &text, &cut) {
                Ok(l) => l,
                Err(why) => {
                    for x in &why {
                        eprintln!("{x}");
                    }
                    bail!("not iced: {} problem(s); nothing baked", why.len());
                }
            };
            // --gate: run the plan's gate ([meta] gate) in every slice; --gate-cmd CMD: this one
            valued(&args, "--gate-cmd")?;
            let gate_cmd = arg(&args, "--gate-cmd", "");
            let no_gate = args.iter().any(|a| a == "--no-gate");
            if no_gate && (!gate_cmd.is_empty() || args.iter().any(|a| a == "--gate")) {
                eprintln!("--no-gate: the gate is skipped; no slice's tree is checked");
            }
            let gate: Option<String> = if no_gate {
                None
            } else if !gate_cmd.is_empty() {
                Some(gate_cmd)
            } else if args.iter().any(|a| a == "--gate") {
                Some(
                    cut.meta
                        .gate
                        .clone()
                        .ok_or_else(|| anyhow::anyhow!("--gate: the plan has no [meta] gate"))?,
                )
            } else {
                None
            };
            let baked = cake_core::bake::bake(
                &repo,
                &base,
                &wip,
                &cut,
                &iced,
                |id| cake_gh::head_of(&cut, id),
                gate.as_deref(),
                args.windows(2)
                    .find(|w| w[0] == "--only")
                    .map(|w| w[1].as_str()),
            )?;
            let apply = args.iter().any(|a| a == "--apply");
            // typed words: a commit is pushed as it is baked, so a held slice gets no branch
            if cake_core::words::asked(&repo, &base, &wip)?.is_some() {
                let (_, held) = derived_wants(&repo, &base, &wip, &cut, &iced, &args)?;
                let held: Vec<&str> =
                    baked.iter().filter(|b| held.contains(&b.slice)).map(|b| b.slice.as_str()).collect();
                if apply && !held.is_empty() {
                    bail!("held: {}; no branch was written", held.join(", "));
                }
            }
            if apply {
                cake_core::bake::apply(&repo, &baked)?;
            }
            if as_json {
                show(json!({"iced": true, "applied": apply, "branches": baked
                    .iter()
                    .map(|b| json!({"slice": b.slice, "branch": b.branch, "commit": b.commit, "parent": b.parent, "tree": b.tree, "was": b.was, "state": b.state(), "dropped_members": b.dropped}))
                    .collect::<Vec<_>>()}));
            } else {
                for b in &baked {
                    println!(
                        "{} {}: {} {}",
                        b.state(),
                        b.branch,
                        &b.commit[..12],
                        b.was
                            .as_deref()
                            .filter(|w| *w != b.commit)
                            .map(|w| format!("(was {})", &w[..12.min(w.len())]))
                            .unwrap_or_default()
                    );
                    if !b.dropped.is_empty() {
                        println!(
                            "  workspace members not in this slice: {}",
                            b.dropped.join(", ")
                        );
                    }
                }
                println!(
                    "{}",
                    if apply {
                        "local branches written; nothing pushed"
                    } else {
                        "dry run: nothing written; add --apply to point the local branches"
                    }
                );
            }
        }
        Some("fix") => {
            let text = read_plan(&plan)?;
            let cut = Cut::load(&text)?;
            let base = base_of(&cut);
            valued(&args, "--gate-cmd")?;
            valued(&args, "--only")?;
            let gate_cmd = arg(&args, "--gate-cmd", "");
            let no_gate = args.iter().any(|a| a == "--no-gate");
            if no_gate && (!gate_cmd.is_empty() || args.iter().any(|a| a == "--gate")) {
                eprintln!("--no-gate: the gate is skipped; no slice's tree is checked");
            }
            let gate: Option<String> = if no_gate {
                None
            } else if !gate_cmd.is_empty() {
                Some(gate_cmd)
            } else if args.iter().any(|a| a == "--gate") {
                Some(
                    cut.meta
                        .gate
                        .clone()
                        .ok_or_else(|| anyhow::anyhow!("--gate: the plan has no [meta] gate"))?,
                )
            } else {
                None
            };
            // `git_common_dir`'s own default: a check's cache (and, inside cake-core, its shared
            // `CARGO_TARGET_DIR`) lives under the repo's own `.git`, never the working tree, so a
            // later `git add -A` never picks either up as a stray hunk.
            let cache_dir = if args.iter().any(|a| a == "--no-cache") {
                None
            } else {
                let default_cache_dir = tree::git_common_dir(&repo)
                    .map(|p| p.join("cake").join("checks"))
                    .unwrap_or_else(|_| repo.join(".cake-check-cache"));
                Some(PathBuf::from(arg(
                    &args,
                    "--cache-dir",
                    default_cache_dir.to_str().unwrap_or(".cake-check-cache"),
                )))
            };
            let max_rounds: usize = arg(&args, "--max-rounds", "8").parse().unwrap_or(8);
            let only: Vec<String> = args
                .windows(2)
                .filter(|w| w[0] == "--only")
                .map(|w| w[1].clone())
                .collect();
            let timeout_secs: u64 = arg(&args, "--check-timeout", "")
                .parse()
                .unwrap_or(cake_core::check::DEFAULT_TIMEOUT.as_secs());
            let timeout = std::time::Duration::from_secs(timeout_secs);
            let report = cake_core::fix::fix(
                &repo,
                &base,
                &wip,
                &text,
                gate.as_deref(),
                cache_dir.as_deref(),
                max_rounds,
                &only,
                timeout,
            )?;
            // write nothing unless `fixed`: a stuck or partial run is reported, never applied, so
            // `--apply` never leaves the plan in a half-moved state a person has to notice and
            // undo by hand.
            let apply = args.iter().any(|a| a == "--apply") && report.fixed;
            if apply && !report.moves.is_empty() {
                let was = prev_lock();
                std::fs::write(&plan, &report.plan)?;
                let new_cut = Cut::parse(&report.plan)?;
                match lock::ice(&repo, &base_of(&new_cut), &wip, &report.plan, &new_cut) {
                    Ok(mut l) => {
                        lock::stamp(&mut l, was.as_ref(), ts);
                        std::fs::write(&lock_file, l.to_toml())?;
                    }
                    Err(why) => bail!(
                        "applied {} move(s) but the plan does not ice: {}",
                        report.moves.len(),
                        why.join("; ")
                    ),
                }
            }
            if as_json {
                show(json!({
                    "fixed": report.fixed,
                    "applied": apply && !report.moves.is_empty(),
                    "moves": report.moves.iter().map(|m| json!({
                        "selector": m.selector, "to": m.to, "why": m.why,
                    })).collect::<Vec<_>>(),
                    "checks": report.checks.iter().map(|c| json!({
                        "slice": c.slice, "ok": c.ok, "cached": c.cached,
                    })).collect::<Vec<_>>(),
                    "stuck": report.stuck,
                    "ran_no_checks": report.ran_no_checks,
                    "tried": report.tried.iter().map(|(m, why)| json!({
                        "selector": m.selector, "to": m.to, "why_not": why,
                    })).collect::<Vec<_>>(),
                }));
            } else {
                for c in &report.checks {
                    if let Some(ok) = c.ok {
                        println!(
                            "{} {}{}",
                            if ok { "ok  " } else { "FAIL" },
                            c.slice,
                            if c.cached { " (cached)" } else { "" }
                        );
                    }
                }
                if report.ran_no_checks {
                    println!(
                        "nothing to check: the plan has no [meta] check or slice check, or --only matched none that do"
                    );
                } else if report.moves.is_empty() {
                    if report.fixed {
                        println!("every slice's check passes; nothing to move");
                    } else if let Some(s) = &report.stuck {
                        println!("stuck on {s}: no move verified");
                    }
                } else {
                    for m in &report.moves {
                        println!("cake move {} {}  # {}", m.selector, m.to, m.why);
                    }
                    println!("");
                    if report.fixed {
                        println!(
                            "{}",
                            if apply {
                                "applied; the plan is iced and cake.lock written"
                            } else {
                                "dry run: add --apply to move these hunks and re-ice"
                            }
                        );
                    } else if let Some(s) = &report.stuck {
                        println!("after {} move(s), still stuck on {s}:", report.moves.len());
                    }
                }
                if !report.fixed && !report.ran_no_checks {
                    println!("{}", report.log);
                    for (m, why) in &report.tried {
                        println!(
                            "  tried: cake move {} {}  # not verified: {why}",
                            m.selector, m.to
                        );
                    }
                }
            }
            // non-zero whenever `fixed` is false: stuck (a move was needed and none verified) and
            // "nothing was checked" (no [meta]/slice check, or --only matched none) both mean this
            // run settled nothing, and a caller (CI, a script) must be able to tell that from the
            // exit code alone, not by parsing "every slice's check passes" out of stdout.
            if !report.fixed {
                if report.ran_no_checks {
                    bail!(
                        "cake fix: nothing was checked (no [meta] check or slice check in the plan, or --only matched none that do)"
                    );
                }
                bail!(
                    "cake fix: stuck after {} move(s){}",
                    report.moves.len(),
                    report
                        .stuck
                        .as_deref()
                        .map(|s| format!(" on {s}"))
                        .unwrap_or_default()
                );
            }
        }
        Some("serve") if args.get(1).map(String::as_str) == Some("pr") => {
            let text = plan_text()?;
            let cut = cut_of(&text)?;
            let gh_repo = arg(&args, "--github-repo", "");
            if gh_repo.is_empty() {
                bail!("usage: cake serve pr --github-repo owner/name --dry-run");
            }
            // an Empathic target is served only a plan that says it is Empathic, so its Nix stays in
            // the fridge; refused before anything is read from GitHub, printed or sent
            if let Some(why) = cut.refuses_target(&gh_repo) {
                bail!("{why}");
            }
            // only an iced cake is served
            let iced = match lock::ice(&repo, &base_of(&cut), &wip, &text, &cut) {
                Ok(l) => l,
                Err(why) => {
                    for x in &why {
                        eprintln!("{x}");
                    }
                    bail!("not iced: {} problem(s); not serving", why.len());
                }
            };
            let dry = args.iter().any(|a| a == "--dry-run");
            let url = arg(&args, "--github", "");
            if !dry && url.is_empty() {
                bail!(
                    "serve pr needs --dry-run (print the requests), --github gh (send them to GitHub through the GitHub CLI) or --github http://127.0.0.1:PORT (a local fakehub)"
                );
            }
            // titles and bodies are derived from the repo, never taken from the plan
            let (mut ws, unrendered) =
                derived_wants(&repo, &base_of(&cut), &wip, &cut, &iced, &args)?;
            // a PR needs a diff and a base branch GitHub has: refuse before anything is printed or sent
            let empty = empty_slices(&repo, &base_of(&cut), &iced)?;
            if !empty.is_empty() {
                bail!(
                    "no PR for a slice with no changes: {} (move a hunk into it, or `cake toss` it); nothing was sent",
                    empty.join(", ")
                );
            }
            for w in &ws.list {
                if let Some(branch) = remote_branch(&repo, &w.base) {
                    bail!(
                        "{}: the PR base `{}` is a remote-tracking ref, not a branch on GitHub; set [meta] trunk = \"{branch}\" in the plan; nothing was sent",
                        w.slice,
                        w.base
                    );
                }
            }
            // every GitHub request of this run, as the declared account when there is one
            let client = if url.is_empty() {
                None
            } else {
                Some(github_client(&args, &url, &gh_repo)?)
            };
            // --update: serve onto what is open (recorded replies, or the fakehub)
            let update = args.iter().any(|a| a == "--update");
            // the slices whose pull request is open and ready for review now, for the dry run's reader
            let mut ready: Vec<serde_json::Value> = vec![];
            let keep_stack_lines = args.iter().any(|a| a == "--keep-stack-lines");
            let mut open_prs = vec![];
            let (requests, differences, stacks_apart) = if update {
                let Some((open, stacks)) =
                    github_state(&args, client.as_ref(), &gh_repo, &heads_of(&cut))?
                else {
                    bail!(
                        "serve pr --update --dry-run needs --open <file> (a recorded GET .../pulls?state=open)"
                    );
                };
                for w in &ws.list {
                    let mine = |p: &&cake_gh::Pr| p.head == w.head && p.state == "open" && !p.draft;
                    ready.extend(open.iter().find(mine).map(|p| json!({"slice": w.slice, "pr": p.number})));
                }
                cake_gh::render_stack_lines(&mut ws, &open, keep_stack_lines);
                clear_defer_where_green(&mut ws, &open, client.as_ref(), &gh_repo, cut.trunk())?;
                let u = cake_gh::plan_update_with(&ws, &gh_repo, &open, &stacks)?;
                open_prs = open;
                (u.requests, u.differences, u.unstacked)
            } else {
                (cake_gh::plan_pr_with(&ws, &gh_repo)?, vec![], vec![])
            };
            valued(&args, "--only")?;
            // --only <slice> (repeatable): serve just those slices of the whole plan, so their titles
            // and bodies keep their place in it (`1/15 …`); stack requests wait for the rest
            let mut only: Vec<String> = args
                .windows(2)
                .filter(|w| w[0] == "--only")
                .map(|w| w[1].clone())
                .collect();
            for o in &only {
                if !cut.slices.iter().any(|s| &s.id == o) {
                    bail!("--only {o}: not a slice of {plan}");
                }
            }
            // PR fields are never hand-typed (Bobby, 2026-12-01/02): they are rendered from the
            // slice's qualifier records and selectors, and a slice with no intent record on its
            // files has nothing to render them from, so it is not sent. A dry run shows it.
            let typed: Vec<&String> = unrendered
                .iter()
                .filter(|id| only.is_empty() || only.contains(id))
                .collect();
            // --derived-only (what `cake watch` passes): serve the rendered slices and name the
            // ones held back, instead of refusing the whole plan for one slice
            // with typed words the reason was already said, slice by slice
            let words = ws.list.iter().any(|w| w.commit.is_some() || w.held.is_some());
            if !typed.is_empty() && args.iter().any(|a| a == "--derived-only") {
                let held: Vec<&str> = typed.iter().map(|id| id.as_str()).collect();
                let why = match words {
                    true => "for the reasons above",
                    false => "no intent record on its files; record one with `qualifier record intent <file> \"<why>\"`",
                };
                eprintln!("held back ({why}): {}", held.join(", "));
                if only.is_empty() {
                    only = cut.slices.iter().map(|s| s.id.clone()).collect();
                }
                only.retain(|id| !held.contains(&id.as_str()));
                if only.is_empty() {
                    println!("no slice to serve: every slice is held back; nothing was sent");
                    return Ok(());
                }
            } else if !typed.is_empty() {
                let ids = typed.iter().map(|id| id.as_str()).collect::<Vec<_>>().join(", ");
                let why = if words {
                    format!("held, for the reasons above: {ids}")
                } else {
                    format!(
                        "PR fields are rendered from qualifier records and selectors, never hand-typed: {ids} has no intent record on its files (record one with `qualifier record intent <file> \"<why>\"`)"
                    )
                };
                if dry {
                    eprintln!("refused when sent: {why}");
                } else {
                    bail!("{why}; nothing was sent");
                }
            }
            let (mut requests, differences) = if only.is_empty() {
                (requests, differences)
            } else {
                let mine = |s: &Option<String>| s.as_ref().is_some_and(|s| only.contains(s));
                (
                    requests.into_iter().filter(|r| mine(&r.slice)).collect(),
                    differences.into_iter().filter(|d| mine(&d.slice)).collect(),
                )
            };
            if only.is_empty() && !keep_stack_lines {
                let edits = cake_gh::stack_line_updates(&ws, &gh_repo, &open_prs, &requests);
                requests.extend(edits);
            }
            // Signed plans pin the exact requests and the registry matches for the selected
            // qualities. Preserve the request digest for plans without pathless selectors.
            let matches: std::collections::BTreeMap<_, _> = cut
                .matches
                .iter()
                .filter(|(id, _)| only.is_empty() || only.contains(id))
                .collect();
            let mut inputs = if matches.is_empty() {
                serde_json::to_string(&requests)?
            } else {
                serde_json::to_string(&json!({"requests": requests, "matches": matches}))?
            };
            // typed words: the text a request replaces is part of the plan, so an edit made on GitHub
            // after the dry run is seen and never lost unread
            let replaced: Vec<&cake_gh::Pr> = open_prs
                .iter()
                .filter(|p| {
                    let path = format!("/repos/{gh_repo}/pulls/{}", p.number);
                    let text = |r: &cake_gh::Request| !r.body["title"].is_null() || !r.body["body"].is_null();
                    words && requests.iter().any(|r| r.method == "PATCH" && r.path == path && text(r))
                })
                .collect();
            for p in &replaced {
                inputs += &json!([p.number, p.title, p.body]).to_string();
                if p.body.contains("[x] ") || p.body.contains("[X] ") {
                    eprintln!("#{}: its ticked boxes would be cleared: tick them again", p.number);
                }
            }
            let plan_sha256 = cake_core::pins::sha256(&inputs);
            valued(&args, "--expect-plan")?;
            let expect = arg(&args, "--expect-plan", "");
            if !dry && expect.is_empty() && !replaced.is_empty() {
                bail!(
                    "this replaces the title or description of an open pull request: run it with --dry-run, read it, then send with --expect-plan {plan_sha256}; nothing was sent"
                );
            }
            if !expect.is_empty() && expect != plan_sha256 {
                bail!(
                    "the plan changed since it was approved: expected {expect}, it is now {plan_sha256}; nothing was sent"
                );
            }
            let served_heads: Vec<String> = heads_of(&cut)
                .into_iter()
                .zip(cut.slices.iter())
                .filter(|(_, s)| only.is_empty() || only.contains(&s.id))
                .map(|(h, _)| h)
                .collect();
            let bodies: Vec<serde_json::Value> = ws
                .list
                .iter()
                .map(|w| {
                    let mut b = json!({"slice": w.slice, "title": w.title, "body": w.body, "pins": w.pins});
                    if words {
                        b["pull_request"] = json!(w.object);
                        let (canon, sum) = w.object.as_ref().map(cake_core::words::sealed).unzip();
                        b["pull_request_canonical"] = json!(canon);
                        b["pull_request_sha256"] = json!(sum);
                        b["held"] = json!(w.held);
                    }
                    b
                })
                .collect();
            // --remote R: is each slice's branch (R/<head>) already the slice's tree?
            let remote = arg(&args, "--remote", "");
            let branches: Vec<serde_json::Value> = if remote.is_empty() {
                vec![]
            } else {
                iced.steps
                    .iter()
                    .filter(|s| s.owner != "fridge")
                    .map(|s| {
                        let head = cake_gh::head_of(&cut, &s.owner);
                        let there = tree::tree_of(&repo, &format!("refs/remotes/{remote}/{head}"));
                        let state = match &there {
                            None => "missing",
                            Some(t) if *t == s.tree => "same",
                            Some(_) => "differs",
                        };
                        json!({"slice": s.owner, "branch": format!("{remote}/{head}"), "state": state, "cake_tree": s.tree, "branch_tree": there})
                    })
                    .collect()
            };
            // cake's slice commits are unsigned (docs/signing.md): a branch whose rules require
            // signatures cannot take them. Checked on every gh run; a dry run warns, a send stops.
            let gh = client.as_ref().filter(|_| url == "gh");
            // typed words: setting a label a repository does not have would make it, so it is looked
            // for before anything is sent
            if words
                && let Some(client) = gh
                && requests.iter().any(|r| r.path.ends_with("/labels"))
                && let Err(e) = gh_get(client, &format!("/repos/{gh_repo}/labels/{}", cake_gh::CAKE_LABEL))
            {
                let why = format!("{gh_repo} has no `{}` label cake can read ({e:#}); cake does not make one", cake_gh::CAKE_LABEL);
                if !dry {
                    bail!("{why}; nothing was sent");
                }
                eprintln!("refused when sent: {why}");
            }
            if let Some(client) = gh {
                let mut signed = vec![];
                for h in served_heads.clone() {
                    // every page: a required_signatures rule past the first 30 still counts
                    let rules = cake_gh::read::get_all(
                        &mut |p: &str| {
                            let (st, v) = client.send(
                                &cake_gh::Request {
                                    method: "GET".into(),
                                    path: p.to_string(),
                                    body: serde_json::Value::Null,
                                    slice: None,
                                },
                            )?;
                            if st != 200 {
                                bail!("GET rules for {h} -> {st}: {v}");
                            }
                            Ok(v)
                        },
                        &format!("/repos/{gh_repo}/rules/branches/{h}"),
                        None,
                    )?;
                    for r in cake_gh::signature_rules(&serde_json::Value::Array(rules))? {
                        signed.push(format!("{h}: {r} requires signed commits"));
                    }
                }
                for s in &signed {
                    eprintln!("{s}");
                }
                if !signed.is_empty() && !dry {
                    bail!(
                        "a slice branch requires signed commits and cake's are unsigned (docs/signing.md): nothing was sent"
                    );
                }
            }
            if !dry && let Some(client) = gh {
                // before anything is sent: every slice's branch is on GitHub, and where a local
                // branch of that name exists (`cake bake --apply`), GitHub has that same commit
                let mut wrong = vec![];
                for h in served_heads.clone() {
                    let (st, v) = client.send(
                        &cake_gh::Request {
                            method: "GET".into(),
                            path: format!("/repos/{gh_repo}/branches/{h}"),
                            body: serde_json::Value::Null,
                            slice: None,
                        },
                    )?;
                    // the TREE decides: a commit GitHub rewrote (a server-side rebase, a signed
                    // copy) whose tree is still the slice's is reconciled, not drift
                    let there = v["commit"]["sha"].as_str().unwrap_or("");
                    let there_tree = v["commit"]["commit"]["tree"]["sha"].as_str().unwrap_or("");
                    let local = tree::tree_of(&repo, &format!("refs/heads/{h}"));
                    if st != 200 {
                        wrong.push(format!("{h}: not on GitHub ({st})"));
                    } else if let Some(l) = local.filter(|l| l != there_tree) {
                        wrong.push(format!(
                            "{h}: GitHub's {there} has tree {there_tree}, the baked branch's tree is {l}"
                        ));
                    }
                }
                if !wrong.is_empty() {
                    for w in &wrong {
                        eprintln!("{w}");
                    }
                    bail!("push the slice branches first: nothing was sent");
                }
            }
            if !dry && let Some(client) = client.as_ref() {
                let made = client.run_plan(&requests)?;
                // every PR this serve made or changed gets its cake/slice proof on its head (a fakehub
                // has no statuses); a proof that cannot be posted is said, and the serve stands
                if url == "gh" {
                    let mut ns: Vec<u64> = made.iter().map(|(_, n)| *n).collect();
                    ns.sort_unstable();
                    ns.dedup();
                    // the proof lines go to stderr: stdout is the serve's own answer, and with
                    // --json it is one JSON document, which signed-serve parses
                    let say = &mut |l: &str| eprintln!("{l}");
                    let proved = Bakes::new(&repo, &base_of(&cut), &wip, &cut, &iced)
                        .and_then(|bakes| prove_prs(&url, &gh_repo, &ns, false, &bakes, say));
                    if let Err(e) = proved {
                        eprintln!("cake/slice was not posted: {e:#}");
                    }
                }
                if as_json {
                    show(json!({"iced": true, "served": made
                        .iter()
                        .map(|(s, n)| json!({"slice": s, "pr": n}))
                        .collect::<Vec<_>>(), "differences": differences, "github": url}));
                } else {
                    for d in &differences {
                        println!("differs: {d}");
                    }
                    for (s, n) in &made {
                        println!("{s} -> PR #{n}");
                    }
                }
                return Ok(());
            }
            if as_json {
                show(
                    json!({"iced": true, "dry_run": true, "plan_sha256": plan_sha256, "requests": requests, "matches": matches, "differences": differences, "branches": branches, "bodies": bodies, "held": unrendered, "ready": ready, "stacks_apart": stacks_apart}),
                );
            } else {
                // --bodies: each slice's derived title and body first
                if args.iter().any(|a| a == "--bodies") {
                    for b in &bodies {
                        println!(
                            "===== {}: {}\n{}",
                            b["slice"].as_str().unwrap_or(""),
                            b["title"].as_str().unwrap_or(""),
                            b["body"].as_str().unwrap_or("")
                        );
                    }
                }
                // typed words: the object each title and body is a view of, and its hash
                for b in &bodies {
                    if let (Some(canon), Some(sum)) =
                        (b["pull_request_canonical"].as_str(), b["pull_request_sha256"].as_str())
                    {
                        println!(
                            "pull request {}: sha256 {sum} of the next line, not of what GitHub is sent; approve with the plan sha256 (plan_sha256 with --json)\n{canon}",
                            b["slice"].as_str().unwrap_or("")
                        );
                    }
                }
                for b in &branches {
                    println!(
                        "branch {}: {} (cake tree {})",
                        b["branch"].as_str().unwrap_or(""),
                        b["state"].as_str().unwrap_or(""),
                        &b["cake_tree"].as_str().unwrap_or("")
                            [..12.min(b["cake_tree"].as_str().unwrap_or("").len())]
                    );
                }
                for d in &differences {
                    println!("differs: {d}");
                }
                if update && differences.is_empty() {
                    println!("GitHub already serves this cake: nothing to send");
                }
                for r in &requests {
                    println!("{} {}\n  {}", r.method, r.path, r.body);
                }
                println!("plan sha256: {plan_sha256}");
            }
        }
        Some("plan") => {
            let base = arg(&args, "--base", "main");
            let us = tree::units(&repo, &base, &wip)?;
            let gh_repo = plan_repo(&args, &repo);
            if let Some(i) = args.iter().position(|a| a == "--from-pr-records") {
                let dir = args
                    .get(i + 1)
                    .filter(|d| !d.starts_with("--"))
                    .ok_or_else(|| anyhow::anyhow!("--from-pr-records takes a directory"))?;
                let (recs, hold) = cake_core::records::read_dir(std::path::Path::new(dir))?;
                let linear = args.iter().any(|a| a == "--linear");
                // --never <selector> (repeatable) replaces the default never-served list
                let mut never: Vec<String> = args
                    .windows(2)
                    .filter(|w| w[0] == "--never")
                    .map(|w| w[1].clone())
                    .collect();
                if never.is_empty() {
                    never = cake_core::records::NEVER
                        .iter()
                        .map(|s| s.to_string())
                        .collect();
                }
                let (text, rep) = cake_core::records::plan(
                    &recs,
                    &hold,
                    &us,
                    &base,
                    linear,
                    &never,
                    gh_repo.as_deref(),
                );
                if as_json {
                    show(json!({ "plan": text, "report": rep }));
                } else {
                    print!("{text}");
                    eprintln!(
                        "{} slice(s), {} record(s) not cut (no Paths), {} shared file(s) kept by the earliest, {} leftover file(s) put in the fridge",
                        rep.slices.len(),
                        rep.not_cut.len(),
                        rep.shared.len(),
                        rep.leftovers.len()
                    );
                    for (s, b) in &rep.base_unresolved {
                        eprintln!("base unresolved: {s}: Base: {b} (stacks on the previous slice)");
                    }
                    for (o, p) in &rep.unmatched {
                        eprintln!("names nothing in the diff: {o}: {p}");
                    }
                    for (o, p) in &rep.untranslated {
                        eprintln!("fileset form not translated: {o}: {p}");
                    }
                    for (p, w, rest) in &rep.shared {
                        eprintln!(
                            "shared: {p} kept by {w} (also named by {})",
                            rest.join(", ")
                        );
                    }
                    for p in &rep.leftovers {
                        eprintln!("leftover: {p}");
                    }
                }
                return Ok(());
            }
            if args.iter().any(|a| a == "--from-intents") {
                let (text, rep, chained) = derived_plan(&repo, &base, &wip, gh_repo.as_deref())?;
                if as_json {
                    show(json!({ "plan": text, "report": rep, "chained": chained }));
                } else {
                    print!("{text}");
                    say_derived(&rep, &chained);
                }
                return Ok(());
            }
            // every slice on the base, then chained where `cake deps` finds one needs another
            let t = cake_core::plan::draft_in(&us, &base, gh_repo.as_deref());
            let text = if base == "main" {
                t
            } else {
                // a remote-tracking base (`origin/main`) is a ref git has, not a branch GitHub
                // has: PRs on the base go into the branch, so say which
                match remote_branch(&repo, &base) {
                    Some(branch) => cake_core::plan::set_trunk(&t, &base, &branch),
                    None => t,
                }
            };
            let (text, chained) = chain(&repo, &base, &wip, &us, text)?;
            if as_json {
                show(json!({ "plan": text, "chained": chained }));
            } else {
                print!("{text}");
                for (s, on) in &chained {
                    eprintln!("chained: {s} stands on {on} (cake deps: it needs it)");
                }
            }
        }
        Some("show") => {
            let text = plan_text()?;
            let cut = cut_of(&text)?;
            let shelf = cake_core::shelf::report(&cut, prev_lock().as_ref(), ts)?;
            // --foryou / --fridge need only the plan and the lock: no diff
            if args.iter().any(|a| a == "--foryou") {
                if as_json {
                    show(json!({ "foryou": shelf.foryou }));
                } else if shelf.foryou.is_empty() {
                    println!("nothing is stale");
                } else {
                    for f in &shelf.foryou {
                        println!("{}  [{}]", f.line, f.choices.join(" / "));
                    }
                }
                return Ok(());
            }
            if args.iter().any(|a| a == "--fridge") {
                // why each entry is held and what is next for it: the wip's `fridge` records
                let records = cake_core::qual::read(&repo, &wip)?;
                let entries = cake_core::fridge::entries(&cut, &records, ts);
                if as_json {
                    show(json!({ "fridge": shelf.fridge, "take": cut.fridge.take, "entries": entries }));
                } else {
                    let f = shelf.fridge.as_ref();
                    println!(
                        "fridge: {}",
                        f.and_then(|f| f.why.as_deref())
                            .unwrap_or("(no reason given)")
                    );
                    for e in &entries {
                        println!("  {}", e.line());
                    }
                    if let Some(r) = f.and_then(|f| f.review.as_ref()) {
                        println!(
                            "  in the fridge {} days{}",
                            r.age_days,
                            if r.still_want {
                                ": still want this?"
                            } else {
                                ""
                            }
                        );
                    }
                }
                return Ok(());
            }
            // one diff and one resolve for the owners and for the iced check
            let base = base_of(&cut);
            let us = tree::units(&repo, &base, &wip)?;
            let cut =
                selector::attached(&cut, &repo, &base, &wip, Some(&us), prev_lock().as_ref())?;
            let resolved = resolve(&us, &cut);
            let (shown, iced) = match &resolved {
                Ok(owned) => (
                    Ok(cake_core::plan::owners_of(&us, owned, &cut)),
                    lock::ice_with(&repo, &base, &wip, &text, &cut, &us, owned).err(),
                ),
                Err(p) => (
                    Err(p.iter().map(|x| x.to_string()).collect::<Vec<_>>()),
                    None,
                ),
            };
            // each slice's pressure against the lock, when a slice selects
            let pressure = cut
                .slices
                .iter()
                .any(|s| !s.selects.is_empty())
                .then(|| cake_core::pressure::of(&us, &cut, prev_lock().as_ref()));
            let with_pressure = |mut v: serde_json::Value| {
                if let Some(p) = &pressure {
                    v["pressure"] = json!(p.by_slice(&cut));
                }
                v
            };
            match (&shown, as_json) {
                (Ok(owners), true) => show(with_pressure(
                    json!({"iced": iced.is_none(), "reasons": iced.unwrap_or_default(), "owners": owners, "shelf": shelf}),
                )),
                (Err(why), true) => show(with_pressure(
                    json!({"iced": false, "reasons": why, "owners": []}),
                )),
                (Ok(owners), false) => {
                    for o in owners {
                        println!("{} ({} hunks)", o.owner, o.hunks.len());
                        for h in &o.hunks {
                            if h.lines.is_empty() {
                                println!("  {}#{}", h.path, h.id);
                            } else {
                                println!("  {} in {}#{}", h.lines.join(" "), h.path, h.id);
                            }
                        }
                    }
                    if let Some(p) = &pressure {
                        print!("{}", p.sections(&cut));
                    }
                    println!("{}", if iced.is_none() { "iced" } else { "not iced" });
                    for f in &shelf.foryou {
                        println!("stale: {}  [{}]", f.line, f.choices.join(" / "));
                    }
                }
                (Err(why), false) => {
                    if let Some(p) = &pressure {
                        print!("{}", p.sections(&cut));
                    }
                    for x in why {
                        eprintln!("{x}");
                    }
                    println!("not iced");
                }
            }
            if shown.is_err() {
                bail!("not iced (see `cake crumbs`)");
            }
        }
        Some("move") => {
            let (sel, owner) = match (args.get(1), args.get(2)) {
                (Some(s), Some(o)) if !s.starts_with("--") && !o.starts_with("--") => (s, o),
                _ => bail!("usage: cake move <path#id> <owner|fridge>"),
            };
            let text = read_plan(&plan)?;
            let moved = cake_core::plan::move_hunk(&text, sel, owner)?;
            let cut = Cut::load(&moved)?;
            let now = lock::ice(&repo, &base_of(&cut), &wip, &moved, &cut).map_err(|why| {
                anyhow::anyhow!(
                    "not iced after the move, plan left unchanged: {}",
                    why.join("; ")
                )
            })?;
            std::fs::write(&plan, &moved)?;
            let mut stamped = now.clone();
            lock::stamp(&mut stamped, prev_lock().as_ref(), ts);
            std::fs::write(&lock_file, stamped.to_toml())?;
            if as_json {
                show(json!({"iced": true, "moved": sel, "to": owner, "steps": now.steps}));
            } else {
                println!("moved {sel} to {owner}; iced, cake.lock written");
            }
        }
        Some("toss") => {
            let id = match args.get(1) {
                Some(i) if !i.starts_with("--") => i.clone(),
                _ => bail!("usage: cake toss <slice|fridge> [--apply]"),
            };
            let apply = args.iter().any(|a| a == "--apply");
            let text = read_plan(&plan)?;
            let cut = Cut::load(&text)?;
            // refuses an unknown slice and one another slice is based on, before any work
            let (new_plan, taken) = cake_core::plan::toss_slice(&text, &id)?;
            let base = base_of(&cut);
            let (us, owned) = tree::resolved(&repo, &base, &wip, &cut)?;
            let hunks: Vec<String> = owned
                .get(&id)
                .map(|ix| ix.iter().map(|&i| owned.held(&us[i], i, &id)).collect())
                .unwrap_or_default();
            let without = tree::tree_without(&repo, &base, &cut, &us, &owned, &id)?;
            if apply {
                std::fs::write(&plan, &new_plan)?;
                let mut rec = serde_json::to_value(&taken)?;
                rec["at"] = json!(ts);
                rec["verb"] = json!("toss");
                rec["hunks"] = json!(hunks);
                append_line(&arg(&args, "--oplog", "cake.oplog"), &rec.to_string())?;
            }
            if as_json {
                show(json!({
                    "applied": apply,
                    "slice": id,
                    "hunks": hunks,
                    "wip_tree_without": without,
                    "note": if apply {
                        "the plan no longer has it and `cake undo` brings it back; the wip commit still holds these hunks, so the cake is not iced until the wip is re-cut to wip_tree_without"
                    } else {
                        "dry run: nothing changed; add --apply"
                    },
                }));
            } else {
                println!(
                    "{} {id}: {} hunks; the wip without them is tree {without}",
                    if apply { "tossed" } else { "would toss" },
                    hunks.len()
                );
                for h in &hunks {
                    println!("  {h}");
                }
            }
        }
        Some("undo") => {
            let path = arg(&args, "--oplog", "cake.oplog");
            let log = std::fs::read_to_string(&path).unwrap_or_default();
            // a toss pushes, an undo pops: the top is what to put back
            let mut stack: Vec<serde_json::Value> = Vec::new();
            for l in log.lines().filter(|l| !l.trim().is_empty()) {
                let v: serde_json::Value = serde_json::from_str(l)?;
                match v["verb"].as_str() {
                    Some("toss") => stack.push(v),
                    Some("undo") => {
                        stack.pop();
                    }
                    _ => {}
                }
            }
            let Some(top) = stack.pop() else {
                bail!("nothing to undo in {path}");
            };
            let taken: cake_core::plan::Tossed = serde_json::from_value(top.clone())?;
            let text = read_plan(&plan)?;
            std::fs::write(&plan, cake_core::plan::untoss(&text, &taken)?)?;
            append_line(
                &path,
                &json!({"at": ts, "verb": "undo", "id": taken.id}).to_string(),
            )?;
            if as_json {
                show(json!({"undone": "toss", "slice": taken.id}));
            } else {
                println!("undone: {} is back in the plan", taken.id);
            }
        }
        Some("new") => {
            let pop = match args.iter().position(|a| a == "--from-pop") {
                Some(i) => args
                    .get(i + 1)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("--from-pop takes a pop directory"))?,
                None => bail!("usage: cake new --from-pop <pop dir> [--wip REV] [--out plan.toml]"),
            };
            let pop = PathBuf::from(pop);
            // UNVERIFIED shape (the spec only says `.cake-pop.toml` lists the stick): `stand` is the
            // pop's stand; `stick` the read-only files.
            let meta: toml::Table =
                toml::from_str(&std::fs::read_to_string(pop.join(".cake-pop.toml"))?)?;
            let stand = meta
                .get("stand")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow::anyhow!(".cake-pop.toml has no stand"))?
                .to_string();
            let stick: Vec<String> = meta
                .get("stick")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let us = tree::units(&pop, &stand, &wip)?;
            let mut touched: Vec<&str> = us
                .iter()
                .filter(|u| {
                    stick
                        .iter()
                        .any(|s| s == &u.path || cake_core::resolve::glob(s, &u.path))
                })
                .map(|u| u.path.as_str())
                .collect();
            touched.dedup();
            if !touched.is_empty() {
                bail!(
                    "the pop edited stick file(s) {}: stick files are read-only, so it does not graduate",
                    touched.join(", ")
                );
            }
            // the pop's repository, as `cake plan` names it: on an Empathic one Nix stays in the fridge
            let text =
                cake_core::plan::draft_with_base(&us, &stand, plan_repo(&args, &pop).as_deref());
            let slices = text.matches("[[slice]]").count();
            let out = arg(&args, "--out", "");
            if !out.is_empty() {
                std::fs::write(&out, &text)?;
            }
            if as_json {
                show(json!({"stand": stand, "hunks": us.len(), "slices": slices, "plan": out}));
            } else if out.is_empty() {
                print!("{text}");
            } else {
                println!(
                    "drafted {out}: {} hunks in {slices} slices on stand {stand}",
                    us.len()
                );
            }
        }
        _ => bail!("{USAGE}"),
    }
    Ok(())
}

#[cfg(test)]
mod pay_places_tests {
    use super::pinned_tool;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_tool_missing_from_the_nix_profile_is_refused_not_found_elsewhere() {
        // a home with no nix profile: no fallback to /usr/bin/git (the Xcode shim on macOS), /bin
        // or any nix directory, even where those hold the tool
        let home = tempfile::tempdir().unwrap();
        for name in ["git", "ssh", "chitin"] {
            let e = format!("{:#}", pinned_tool(home.path(), name).expect_err(name));
            let want = home.path().join(".nix-profile/bin").join(name);
            assert!(e.contains(&format!("no {name} at {}", want.display())), "{e}");
            assert!(e.contains("looks nothing up on PATH"), "{e}");
        }
    }

    #[test]
    fn a_tool_is_taken_from_the_one_exact_path_only() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(".nix-profile/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let git = bin.join("git");
        std::fs::write(&git, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(pinned_tool(home.path(), "git").unwrap(), git.canonicalize().unwrap());
        // ssh is not there, whatever a system directory holds: refused
        assert!(pinned_tool(home.path(), "ssh").is_err());
    }
}
