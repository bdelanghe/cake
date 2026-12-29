# Signed commits and server-side rebases (measured 2026-10-28 on bdelanghe/cake)

GitHub's API description at c66e298 (the latest that day) has no "rebase stack" operation. The Stacks API is create, list, get,
add and unstack. The closest operation is the GraphQL `updatePullRequestBranch(input: {pullRequestId, updateMethod: REBASE})`, per PR.
Measured with throwaway PRs #11 and #12 (stack #13), since closed and their branches deleted:

| How the commit was made on GitHub | Signed? | Committer | Tree |
|---|---|---|---|
| `updatePullRequestBranch` REBASE (#11 onto main, then #12 onto #11) | no (`unsigned`) | the caller | new base, so a new tree |
| `updatePullRequestBranch` on an up-to-date branch | no commit: "There are no new commits on the base branch." | | |
| `PUT .../pulls/{n}/merge-async` `merge_method=rebase` (cake #2–#10) | no (`unsigned`) | the caller | the PR's |
| `PUT .../pulls/{n}/merge-async` `merge_method=squash` (#12) | **yes (`valid`)** | GitHub | **identical to the PR head's tree** |

So:
- Through the API, a server-side rebase does not sign, and it cannot touch a branch that is already up to date. It is not cake's
  signing path. The UI's "Rebase stack" may sign, but it is not exposed in the REST description.
- **The signing path is landing by squash:** GitHub commits the PR head's exact tree to the base and signs it as GitHub. cake's slice
  branches stay deterministic and unsigned, and what reaches main is signed with the same tree. `cake land` should squash.
- A branch GitHub rewrote is judged by its tree. `cake serve pr --github gh` accepts a pushed branch whose commit differs from the baked one
  when the tree is the same: reconciled, not drift. A different tree still stops the send.
- Who signs what: a slice's commits are unsigned and GitHub signs the squash that lands them. An ordinary pull request landed with
  `cake land --queue` (docs/reference.md, "Landing ordinary pull requests") is different: the trunk's `required_signatures` rule checks
  the pull request's own commits, so its change is made one commit signed by the user's own git key (`git commit-tree -S`; cake holds
  no key and signs no other way), one signature per pull request, and GitHub signs the squash of that commit as before.

## What this depends on: no signature rule on the slice branches
cake's slice commits are unsigned on purpose: the same wip and plan must give the same commits. That works only while no rule
requires signed commits on the slice branches.
- A ruleset can exist and still target no branch: its name says nothing about what it covers. Trust only
  `GET /repos/{owner}/{repo}/rules/branches/{branch}` for the branch in question; `[]` means no rule applies there.
- A branch that does carry `required_signatures` is recorded in `crates/cake-gh/tests/golden/github/rules/`: bdelanghe/cake's
  `golden/required-signatures`, under a ruleset made for that recording.
`cake serve pr --github gh` reads each slice branch's rules (`GET .../rules/branches/{branch}`, typed from the description) on every
run. A dry run names any branch that requires signed commits. A send stops before anything but GETs:
"a slice branch requires signed commits and cake's are unsigned: nothing was sent".

## Send on Bobby's signature (`cake signed-serve`)
This is for Bobby, who can't run a shell from an iPad. cake never sends on its own. `cake signed-serve --targets T --state D --as cake-serve`
reads the chitin inbox of the `cake-serve` seat. chitin admits only verified senders: a Secure Enclave or passkey signature for `bobby`.
signed-serve acts only on a message from a sender the targets file's top-level `senders` lists (default `["bobby"]`) whose text is
exactly `cake serve <owner/repo> <slice> plan <sha256>`. The sha256 is that one slice's;
`cake signed-orders --targets T` prints the exact lines. The repo must be listed in the targets file. A target may name
`intents`, a cycle map that every dry run and send passes as `--intents`; a changed map changes the hash, so the order is refused.
A target may also name `branch`, its wip's branch on origin (`wip/*`): only a plan order uses it, to push the pinned wip there
(below); a one-slice order never pushes the wip.
For that one slice it:
1. computes that hash again and stops if it differs from the signed one (a changed plan stops here);
2. bakes the slice's branch from the target's pinned wip and pushes it (`pr/*`, `stack/*` or `cake/*` only; the repo's pre-push hook still applies);
3. serves it with `--expect-plan`;
4. replies to the sender with the PR link, acks the message, and records its id, so a message is never acted on twice.
Any other text or repo is answered, a sender not in `senders` is only acked, and nothing is sent. A stand order (below) is
the exception both ways: it is Bobby's alone, whatever `senders` lists.
The fleet only queues the request (`chitin say --as bobby --queue cake-serve "cake serve …"`). His approval on /approve is the "y".

The hash is the sha256 of two lines, each ending in one newline: `cake slice order v1`, then the slice's line as in a plan order's text
(below). So it covers the commit that is pushed and what origin held: a changed plan, commit, origin branch or pull request is refused.
An order signed before this format named only the slice's request hash; none matches now.
Above the line `cake signed-orders` prints `#` lines, never an order, with everything that signing it does: the branch, what origin has and
what is pushed (a force push says so), then every reviewer, assignee, label, mark-ready, title and base, and that the body
changes. They are rendered from the requests the hash covers. A request it cannot show gets no order. So nothing is sent that was not
shown. The same lines are printed per slice above a plan order.

## One signature for a whole plan
A plan of thirteen slices would need thirteen signatures. One order can cover the plan instead. Its text is exactly
`cake serve <owner/repo> all <N> slices plan <sha256>`, where `<N>` is the plan's slice count (decimal, at least 1, no leading zero)
and `<sha256>` is the plan order's hash, defined below. It is not the hash `cake serve pr --dry-run` prints: that one covers only
the requests, and is one input to this one.
`cake signed-orders --targets T --plan-order` prints the order line for each target. Above it are `#` lines, which are never an order:
- when the target names its wip `branch`, one for the wip: what origin holds for it, and whether the order pushes it (below);
- one per slice: its branch, the commit origin holds for that branch now (or `none`), the commit it will be pushed as, and whether
  that creates the branch, leaves it unchanged or force-pushes over what origin has;
- one saying what the signature can do, what it cannot do and what voids it;
- its stack requests, one line each, in the order they are sent, with every pull request each names;
- one giving the whole-plan request hash.
In both forms of order, a slice whose pull request is ready for review now and would change has a line `ALREADY READY FOR REVIEW`.
Origin is read with `git ls-remote origin` in the target's clone when the lines are printed, not from the clone's remote-tracking
refs. If origin cannot be read there is a `#` line saying so and no order.

### Where the plan is read from
Only the target's pinned wip commit: `plan` in the targets file is a path in the repository (`cake/live/pr.toml` when it is left out),
read with `git show <wip>:<plan>` once per run, for both forms of order. An absolute path, a path with `..`, a wip that is neither a full
commit id nor a wip branch (below), or a plan that is not in that commit gets no order and nothing is sent. A plan file on the host is never read.

A wip that sits on a box with no push credentials is fetched by the serving clone. The target names the box:
`box = { url = "<git url or path>", branch = "wip/<name>" }`. When the clone does not have the pinned wip commit, before the plan is
read the clone fetches that branch from the box into `refs/cake/box/<branch>` (never a branch of its own, never origin's refs; the
url is passed after `--`; one starting with `-`, holding whitespace or a control character, or equal to the name of one of the
clone's remotes is refused). The fetch speaks only file, ssh and https (`GIT_ALLOW_PROTOCOL=file:ssh:https`, set over any inherited
value), so an `ext::` URL or a `<helper>::<address>` URL runs nothing; it never prompts (`GIT_TERMINAL_PROMPT=0`, ssh with
`-oBatchMode=yes`). It never stalls the pass either: ssh gives up on a box it cannot reach in 10 seconds and on one that stops
answering in 30 (`-oConnectTimeout=10 -oServerAliveInterval=10 -oServerAliveCountMax=3`), and https gives up after 20 seconds
under 1000 bytes a second (`http.lowSpeedLimit=1000`, `http.lowSpeedTime=20`), and the whole fetch, with the ssh it started, is
killed after 120 seconds whatever it is waiting on, so one dead or stuck box fails its own target and holds the listing for
at most 120 seconds (boxes are fetched one after another). The fetched commit must be exactly the pinned `wip`; anything else gives the target no order, and nothing of it
is sent. A clone that already has the commit fetches nothing. Nothing is ever pushed to the box.

Listing orders is not read-only for a target with a box: when the clone lacks the pinned wip, `signed-orders` (and `signed-serve`)
write `refs/cake/box/<branch>`, `FETCH_HEAD` and the box's objects to the serving clone. Nothing else is written there. With
`--repo`, only that repository's targets are read, so only their boxes are fetched from. The box URL and branch are printed quoted
(`{:?}`), and every `#` line has its control characters and line breaks turned into spaces, so nothing in a box URL can print a line
that reads as an order.

### A wip that is a branch
A target's `wip` may name a branch instead of a commit: `wip = "wip/bdelanghe"` (only `wip/*`, and not with a box, whose wip is
a pinned commit). The commit is then chosen when the order is listed, never after it is signed. `cake signed-orders` fetches
origin's head of that branch into the serving clone (`refs/cake/wip/<branch>`, `FETCH_HEAD` and its objects; nothing else, with the
box fetch's limits), reads the plan from that commit, bakes and hashes from it, and writes the commit into the order line before
`plan`, in both forms:

    cake serve <owner/repo> <slice> wip <commit> plan <sha256>
    cake serve <owner/repo> all <N> slices wip <commit> plan <sha256>

So the signed text names the commit that is baked, and the hash covers what bake makes from it. `cake signed-serve` reads no
head: it carries an order out from the commit the order names (fetched from origin's branch only when the clone lacks it), so a
wip pushed after the listing changes nothing that was signed. For such a target an order that names no commit is refused, and
for a pinned target an order that names a commit other than the pin is refused; nothing is sent either way.

### The plan order's hash
`<sha256>` is the sha256 of this text, every line ending in one newline (`\n`), fields separated by one space:
1. the line `cake plan order v3` (v1 hashed the stack requests and sent none of them; v2 had no wip line and pushed no wip; no
   order signed as v1 or v2 matches);
2. the whole-plan request hash: the `plan sha256` of `cake serve pr --update --github gh --dry-run` with no `--only`;
3. the wip's line: `wip <wip branch> <origin URL> <old commit> <pinned wip>`. `<wip branch>` is the target's `branch` (a `wip/*`
   branch), or the word `none` when the targets file names none; `<origin URL>` is the one URL the clone's `origin` is read from
   and pushed to (`none` when no branch is named); `<old commit>` is the full commit id origin holds for it, or `none` (always
   `none` when no branch is named); `<pinned wip>` is the target's `wip`;
4. one line per slice, in plan order: `<slice id> <branch> <old commit> <new commit> <slice request hash>`.

In a slice's line, `<branch>` is the branch `cake bake` names for the slice. `<old commit>` is the full commit id origin holds for
that branch, or the word `none`. `<new commit>` is the full commit id `cake bake` makes for the slice from the pinned wip.
`<slice request hash>` is the `plan sha256` of the same dry run with `--only <slice id>`: the hash a per-slice order names.
No field holds whitespace; a plan with a slice id that does is given no plan order.

For a plan of two slices, neither branch yet on origin, and no wip branch named, the text is five lines:

    cake plan order v3
    <whole-plan request hash>
    wip none none none <pinned wip>
    pr/1 cake/pr/1 none <commit baked for pr/1> <request hash of pr/1>
    pr/2 cake/pr/2 none <commit baked for pr/2> <request hash of pr/2>

One function, `plan_order_hash` in `crates/cake/src/signed.rs`, computes it, for `signed-orders --plan-order` and for `signed-serve`.
Bake is deterministic: author, committer and dates are the wip commit's and nothing is signed, so the same wip, plan and base
commit give the same commit ids wherever and whenever they are baked. So the hash covers the code that is pushed, not only the
requests. A plan whose pull requests all already match has no requests, and its request hash is the constant sha256 of `[]`;
its order's hash is still its own, through the commit lines.

What signed-serve pushes is signed. The order names the unsigned baked commit; once Bobby's signed order is checked, signed-serve
makes each commit the slice adds on the plan's base again with `git commit-tree -S` under the serving user's own git signing key
(the same tree, author, committer, dates and message, on the signed copy of its parent) and pushes that. Before the push every
one of those commits must verify as a good signature (`git log --format=%G?` is `G`); anything else refuses the order with nothing
pushed, and there is no unsigned fallback (`crates/cake/src/signed_commits.rs`). An ssh signature is deterministic, so the same
baked commit signs to the same commit, and a listing that finds origin already holding the signed copy calls the branch unchanged.

### What a plan-wide signature authorises, and nothing more
- **Which repository:** the one named in the order, and only if it is in the targets file. Branches go to `origin` of that target's clone.
- **How many branches, each force-pushed:** exactly `<N>`, one per slice, each named `pr/*`, `stack/*` or `cake/*`. Each is pushed
  with `--force-with-lease`, to exactly the `<new commit>` in its line. The lease expects exactly the `<old commit>` in its line
  (no branch, for `none`). So a branch is replaced only when origin still holds the commit the `#` line showed; a branch that
  moved, appeared or went away after the order was listed is refused, not overwritten.
- **Pull requests, one per slice.** For each slice it can: create the pull request; change an open one's title, body and base
  (the base change retargets it); mark it ready for review; add or remove its reviewers, assignees and labels, where the
  plan sets them. These are the requests a per-slice order sends.
- **What it cannot do:** close or merge a pull request, delete a pull request or a branch, or push a branch outside the three
  prefixes.
- **The wip, when the target names its `branch` and origin holds another commit there.** Then the order also force-pushes the
  pinned wip to that branch, first, before any stack is taken apart or any slice is pushed. The push leases on exactly the
  `<old commit>` of the wip's line, and goes through the trunk guard (`cake_core::trunk::wip_push_args`), so it never reaches a
  trunk. Before it, the serving clone fetches origin's branch, refuses the whole order with nothing sent unless it is still the
  hashed commit, and keeps that commit on `backup/wip-origin-<first 12 hex digits>`, which nothing deletes. Only an order from
  `bobby` pushes a wip: another sender in `senders` has the whole order refused, nothing sent. The `#` line says which case
  holds: origin has no such branch (not pushed: a wip's first push is its owner's), origin already has the pinned wip (not
  pushed; the order serves as before), or it is force-pushed; for a force-push it names origin's URL and how many commits
  origin's wip has that the pinned wip lacks (the commits the push drops from the branch). The wip gets **no order** (a `#`
  line saying why, and a nonzero exit) when that number is not zero and no stood `backup/wip-*` branch in the serving clone
  already keeps origin's commit (`cake stand --apply` makes one, as `cake stand --push` requires); when the branch is a trunk
  (GitHub's default branch, read at listing, the plan's trunk, the clone's `origin/HEAD`, main, master, trunk) or not a branch
  name git takes; and when `origin` has a push URL other than its fetch URL, or more than one. The same checks run again when
  the order is carried out, before anything is sent. To count the commits, listing fetches origin's wip commit into the serving
  clone when it lacks it (objects and `FETCH_HEAD`; no branch is written). With no `branch` in the targets file no order pushes the wip;
  `cake stand --push` pushes a stood wip by hand (reference.md), leased, never to a trunk, and never where the push policy
  (below) requires a signature. A pull request's branch that `cake stand --merge` stood is pushed there by its own order,
  below, never by a plan order.
- **The wip, when the target's `wip` is itself a branch (`wip = "wip/<name>"`).** That branch is the wip the order pushes, as if
  `branch` named it. `cake signed-orders --repo <o/r> --wip <commit> --plan-order` lists the order at a cut that origin's head
  is not yet (it must be in the serving clone; a `git worktree` of it holds it); the order names that commit
  (`... wip <commit> plan <sha256>`), and carrying it out force-pushes it to the branch first by the push above, leased, never to a
  trunk, `bobby`'s own order only. Here the commits origin's wip has that the cut lacks need no stood backup beforehand: the push
  itself keeps origin's commit on `backup/wip-origin-*` before it is sent. One signature moves the wip and serves the slices.
  Origin's commit is in the order's hash, so an order listed before origin's wip moved is refused, nothing sent.
- **Stacks.** The plan's stack requests, exactly as the whole-plan request hash covers them, and named in the `#` line: a stack
  is taken apart before the first slice, and made or added to after the last. If a slice fails, a stack taken apart stays apart
  and the reply says so. The `#` line lists every pull request in a stack taken apart by number, and an order whose stack holds a
  pull request that no slice of the plan serves is refused with nothing signed (it would be pulled out of its stack unseen).
  The members are shown and checked again when the order is carried out, but they are not in the hash: the hash covers the
  requests, and a stack's members are not in them. The default branch is read once before any stack is taken apart, so a
  failed read leaves every stack as it was.
  A per-slice order sends no stack request.
- **What voids it.** signed-serve recomputes the whole text before anything is sent and refuses, with both hashes and nothing
  sent, when the result is not `<sha256>`. That happens when any of these changed since the order was listed:
  - the wip pin in the targets file, or the commit the plan's base names in the clone (either changes the baked commits);
  - the plan (a slice added, removed, renamed, reordered, or its title, prose or files changed);
  - any slice's baked commit;
  - what origin holds for any slice branch, or for the wip branch;
  - GitHub state that changes any request (a pull request opened, closed or edited, or a reviewer, assignee or label changed).
  A different `<N>` than the plan's slice count is refused too, as is a plan with any slice that cannot be served alone.

### Carrying it out
The count and the hash are checked once, before anything is sent. If the order pushes the wip, that comes next, as above, and
the reply's line after the first says so; a refusal there sends nothing. Every value the hash covers is kept, and each slice, in plan
order, is then held to the kept values rather than to ones computed again:
- its branch is baked again, and unless bake makes the kept branch at the kept commit nothing is pushed;
- the kept commit id is what is pushed, with the kept old commit as the lease;
- it is served with `--expect-plan` of its kept request hash, so a request that changed since the check is refused by `serve pr`.

So a change made after the first check, to the clone or GitHub, stops the order at the first slice it touches
instead of being carried out. The first slice that fails stops the rest. The reply names every slice served, with its link; the
slice that failed, the reason first, and whether its branch had already been pushed; and the slices not sent. A slice can fail
after its branch was pushed and before its pull request was made: the reply says so, and that branch stays on origin at the
signed commit. Who may order is unchanged: the `senders` list covers both forms, except that only `bobby`'s own order pushes a wip.

A per-slice order and a plan order for the same plan may both be queued. Each message is still answered once. Whichever is carried
out second is checked against origin and GitHub as they then are. Serving a slice pushes its branch and opens its pull request,
which changes that slice's line and requests and so both its own hash and the plan order's: the second order no longer matches and
is refused with both hashes, nothing sent. So a per-slice order carried out first voids a queued plan order for the same plan, and
the other way round. Only when the first sent nothing (it was refused, or failed before its branch was pushed) is the second
carried out as signed.

After a plan order stops part way, the same message is not acted on again (its id is recorded) and its hash no longer matches.
`cake signed-orders --plan-order` prints a new line for the plan as it then stands.

### Queueing an order
`cake signed-orders … --queue` queues each order it printed, in either form, with that `chitin say --queue`. Each order's `#` lines,
joined, are the effect Bobby reads on /approve: nobody types it. The effect is not signed. He signs the order line, and its hash
covers the commits and requests the `#` lines are rendered from, not the lines themselves. chitin cuts an effect over 300 characters,
so an order whose lines do not fit is refused and no order of that run is queued. Nor is any when a slice cannot be served,
or when a printed line is neither a `# ` line nor a slice or plan order (a stand order, below, is never queued this way).

## Standing delegation (`cake delegation`)

Most serve orders are routine work on Bobby's own wips. A standing delegation lets named fleet seats order that work without
his signature on each order. He signs it once, with Touch ID, for at most 30 days (`crates/cake-sign/src/delegation.rs`).

**What he signs.** One line, which the Touch ID prompt shows whole (300 characters at most), for example:

    cake: serve orders from personal-break-glass, work-break-glass may push slice branches, open PRs, edit PRs, mark PRs ready, set labels, change stacks in empathic. Never merge, close, delete, push a wip or ask or assign anyone. From now, 2026-12-12 00:00:00, to 2027-01-11 00:00:00 UTC.

- It is signed by the same root as a landing and a grant (`BOBBY_SPKI`, through `chitin-se`), so it needs no new key.
- The recipient line is `cake-serve-delegation`, so a landing, a grant and a delegation never verify as one another.
- Only Touch ID signs one. A delegation is standing authority, and like a grant, a passkey cannot sign it.

**What it may name.** The acts are a fixed list: `push-slices`, `open-prs`, `edit-prs`, `mark-ready`, `labels` and `stacks`. The
list has no delegable word for the following, so they are never delegated:
- asking for review or removing a review request (each notifies a person);
- assigning or unassigning (each notifies a person);
- pushing a wip (`bobby`'s own order only);
- a stand order;
- merging, closing or deleting (no serve order does these).

It covers only `cake serve` orders, and only for the targets file's repositories: the wips home declares.

**When it counts.** All of these must hold:
- it is signed by the root, unchanged;
- it is issued no later than the clock, plus a minute;
- it is issued no earlier than `DELEGATION_NOT_BEFORE`, which is compiled in;
- it has not expired;
- its id is not in the state dir's `delegation-revoked`.

**What signed-serve does.** It handles an order from a sender `senders` does not list as follows:
- If no delegation names the sender, the order is acked unread, as before.
- If one does, signed-serve computes the order's scope exactly as for Bobby's order (the same dry run and dry bake).
- The order's hash must equal the hash computed now.
- Each request is sorted into an act by the matcher that writes the `#` lines (`effect_acts`). Pushing a branch that origin does not already hold is `push-slices`. A wip that would be pushed is `push-wip`.
- Every act must be one the delegation names. Otherwise the reply says which act is outside the delegation, nothing is sent, and the sender queues the order for bobby as before.
- Each decision is one line in `delegated.jsonl` in the state dir. The file is append-only and synced, and each line holds time, msg_id, sender, order, delegation id, decision, reason, acts and phase.
- With `--apply-delegated`, a covered order is carried out on Bobby's path, which checks the hash again. The `attempt` line is written first; if it cannot be written, nothing is sent. A `result` line follows.
- Without `--apply-delegated`, the decision is `would-carry-out`, nothing is sent, and the sender is told to queue the order for bobby.

**Revoking.** Revoking narrows, so it needs no signature. There are three ways:
- `cake delegation revoke <id> --state D --apply`;
- the chitin text `cake revoke delegation <id>` to cake-serve, from any verified sender;
- a cake release that raises `DELEGATION_NOT_BEFORE`, which ends every delegation issued before it, whatever is on disk.

Deleting `delegation.json` also stops the delegation, until a copy is put back. Anyone who can write the state dir can make
signed-serve refuse an order, never carry one out.

**Signing one.** `cake delegation propose --state D --from SEAT... --repo OWNER... --act ACT...` prints the exact text and changes
nothing. With `--apply`, it asks Touch ID once and writes `D/delegation.json`. `cake delegation status --state D` says whether
the delegation counts.

## Pushing a stood pull request branch in Empathic (`cake stand <owner/repo> <branch> <old> <new>`)

`cake stand --merge` stands a pull request's branch by one merge commit of the stand into it, so the branch's own (signed)
commits stay as they are and the new tip is a fast-forward of the old one. In a repository whose push policy (below)
needs no signature, `cake stand --push --wip <branch>` pushes it as that fast-forward (reference.md). In a repository whose
push policy requires a signature (in the compiled default, every Empathic one) it refuses, names the rule, and prints the one
line Bobby signs for exactly that push:

    cake stand <owner/repo> <branch> <old> <new>

### Which repositories need a signature: the push policy

`crates/cake/policy/push.toml` says whose signature a push by `cake stand --push` needs (`crates/cake/src/push_policy.rs`).
It is compiled into cake, so it changes only by a cake pull request. Each `[[rule]]` has:
- `match`: an owner (`"empathic"`) or one repository (`"empathic/some-repo"`), case ignored;
- `signature`: `"required"` or `"none"`;
- `signers`: who signs, for example `["bobby"]`. A required rule must name at least one.

The most specific rule wins: a repository's own rule over its owner's, so one repository can be set to `"none"` under an
owner that requires a signature, or the other way round. A repository no rule matches needs no signature. The rule is
looked up for `--github-repo`, for the owner and repository the remote's URL names, and for the `full_name` GitHub answers
with (which catches a renamed or transferred repository). A refusal names the rule it matched, for example
`push policy rule "empathic" (signature required from bobby)`. A policy cake cannot read or parse refuses every push: it
fails closed. The compiled default has one rule: `empathic` requires Bobby's signature.

The file is an authority boundary. Adding a required rule narrows what cake pushes on its own. Removing a rule, or setting
one to `"none"`, widens it, and that change is Bobby's to sign. (Tests: `push_policy.rs`, and in `wip_push.rs`
`an_owner_the_policy_names_requires_a_signature_whoever_it_is`, `a_repository_set_to_none_overrides_its_owners_rule` and
`an_unreadable_policy_refuses_the_push`.)

### The stand order

`<old>` is the full commit id origin holds for the branch (40 hex digits, lowercase), `<new>` the full commit id of the stood
tip. The text is exactly those six words; anything else is not an order. The branch must be a plain branch name: no refspec,
option, `refs/` path, `HEAD`, `..`, `~`, `^`, `:` or wildcard, and not `wip/*` (a wip has its own push). `<old>` and `<new>`
differ. (Parse tests: `a_stand_order_parses`, `a_malformed_stand_order_is_not_an_order` in `crates/cake/src/signed.rs`.)

**Whose authority it runs under: Bobby's signature on that one exact line, and nothing else.** signed-serve acts on a stand
order only when chitin delivers it from `bobby` (chitin admits that sender only with his Secure Enclave or passkey
signature). The targets file's `senders` list does **not** apply, either way: it widens who may serve, because a served
pull request is only opened, and a stand order moves a branch. A stand order from any other sender, listed or not, is
answered "nothing was sent" and acked; that is checked before the `senders` gate, so a sender the list does not name gets
the same answer. Bobby's own stand order passes the `senders` gate whether or not the list names him. The
repository must be a target in the targets file (its name matched case aside, as GitHub matches it); the push goes to `origin`
of that target's clone. No
other path in cake pushes a stood pull request branch in Empathic: `cake stand --push`, `cake stand --all` and
`unattended_wip_push` do not, and a plan or slice order does not.

Before anything is sent, signed-serve checks, in the target's clone, and refuses on the first that fails, replying why and
"nothing was sent":
1. the branch is no trunk: main, master, trunk, the target plan's trunk (as a slice order's push has it; a plan that
   cannot be read from the pinned wip is a refusal), GitHub's default branch for the repository (read now through gh;
   unread, nothing is sent) and the clone's record of origin's default; `origin` has exactly one URL, the one it is read from; a URL
   that mentions GitHub names the order's repository (case aside), and one that mentions GitHub but cannot be read as a
   repository is refused; and GitHub, asked for the repository now, answers with that same repository (`full_name`, case
   aside), not a renamed or transferred one;
2. origin holds exactly `<old>` for the branch, asked of origin itself (`git ls-remote origin`), not the clone's last fetch;
3. `<new>` and `<old>` are commits in the clone, and `<old>` is an ancestor of `<new>`. A commit the clone lacks is fetched
   from origin by its id (`git fetch origin <id>`) and must then resolve to exactly that id; when origin does not give it
   (the stood commit is usually nowhere on origin yet), the order is refused: make the stand in the target's clone;
4. `<new>` is a merge commit of exactly two parents whose first parent is `<old>`, and whose second parent is an ancestor of
   the tip of origin's default branch (GitHub's name for it, from 1; its tip read now with
   `git ls-remote origin refs/heads/<default>`, and present in the clone);
5. `cake stand --merge`'s own plan of `<old>` on `<new>`'s second parent (`cake_core::stand::merge::plan`, which reads only
   the two commits, no ref) makes a tree, with no refusal, and that tree is exactly `<new>`'s tree. So `<new>` brings in
   nothing but the trunk, merged as GitHub merges it (with the `merge=union` files resolved as `cake stand --merge` resolves
   them).

Checks 4 and 5 are one function, `crate::stood::check_merge_stand` (`crates/cake/src/stood.rs`), and `cake stand --push`
makes the same check of any branch that is not a wip before it pushes it where the push policy needs no signature.

Then one push, built by `cake_core::trunk::stood_push_args` (the trunk guard; full commit ids on both sides):
`git -c core.fsmonitor=false push -q --force-with-lease=refs/heads/<branch>:<old> --no-recurse-submodules --no-follow-tags -- origin <new>:refs/heads/<branch>`,
through the clone's pre-push hook. The lease is `<old>`, so a push made after the checks is refused by git, not overwritten.
Origin is read back; the reply is `<owner/repo> <branch>: pushed <old> -> <new> (a fast-forward)`, with a warning when the
read-back fails or finds another commit (git accepted the push, so it was made). The message is acked and its id recorded,
so it is never carried out twice; a second order for the same push finds origin at `<new>`, not `<old>`, and is refused.

What it cannot do: push any other branch or commit, push a branch backwards or sideways (it is a fast-forward over exactly
`<old>`), push a commit with anything in it beyond the merge of the trunk, create or delete a branch, or touch a pull request.
`<new>`'s second parent is tied to the trunk: it must already be in origin's default branch as origin holds it when the order
is carried out, so the merge brings in only commits the trunk has; the signature covers which of them through `<new>`'s id.
Tests: `bobbys_stand_order_pushes_the_stood_branch_and_no_other_sender_can`,
`a_stand_order_that_fails_a_check_sends_nothing` (a merge of a commit that is not on origin's main among its cases),
`a_stand_order_for_a_trunk_a_wip_or_another_repository_sends_nothing` (the plan's own trunk among its cases) and
`bobbys_stand_order_is_carried_out_when_senders_does_not_list_him` in `crates/cake/tests/signed.rs`.

## Pushing a flattened wip (`cake stand-push <owner/repo> <wip branch> <lease> <tip>`)

A wip is one commit whose parent is main. When a wip with several commits is flattened into one,
the force-push that replaces it on origin is Bobby's to sign. `cake signed-orders --stand-push
--repo o/r --wip wip/<name> --lease <what origin holds> --tip <the flattened commit>` prints the
order line, after `#` lines that say what it does. `cake signed-serve` carries it out only on
Bobby's own signature (as a stand order: `senders` and delegations never cover it).

The push is made over GitHub's API in signed-serve's own process: no git and no gh runs for it
(Bobby, 2026-12-15: "cake sure should push the branch, not with git or gh"). signed-serve must be
started with `--hub http://127.0.0.1:PORT`, the cake hub's loopback listener (with
`CAKE_HUB_KEY_FILE` naming its key), so every request goes through the hub and counts against the
shared budget; without `--hub` a stand-push is refused. The tip's commit object is read from the
serving clone in-process (gix): the stand is made there. Then `cake_gh::git_data::push_commit`
checks, before it sends anything, that:

1. the branch is a `wip/*` branch and not the default branch, and GitHub still calls the
   repository by the order's name;
2. GitHub holds exactly the lease for the branch;
3. the tip is one commit, and its only parent is the default branch's head, read at that moment;
4. the tip's tree is the lease's tree: a flatten changes no content;
5. the tip is unsigned: its commit has no `gpgsig` header, and its parts make its id again.

Then the lease is kept on `refs/cake/pins/<lease>` on GitHub (`POST git/refs`), the commit is made
there (`POST git/commits`: its author and committer at their own dates and offsets, no signature;
the answer's sha must be the tip and its verification `unsigned`), the branch is moved by the
GraphQL `updateRefs` mutation leased on the lease (`beforeOid`; never `PATCH git/refs`), and read
back. Anything else is refused, and nothing is sent. Tested by
`bobbys_stand_push_order_moves_the_wip_over_the_api_with_no_git_or_gh` (a fakehub; no gh runs,
and only the git calls of a pass with no order) and `a_stand_push_order_that_fails_a_check_sends_nothing`
in `crates/cake/tests/signed.rs`.

### A wip main was merged into (`cake stand-push … merges …`)

A wip can also be stood by merging the default branch into it. Then nothing of its history is
replaced, so the push is a plain fast-forward, but the content changes. This is a second form of the
order, with its own longer text:

```text
cake stand-push <owner/repo> <wip branch> <old> <tip> merges <default> <its head> was 12 files +340 -20 now 13 files +342 -25 undone 0 beyond merge 2 commits 1
```

`cake signed-orders --stand-push --merge --targets T --repo o/r --wip wip/<name> --lease <old> --tip
<tip>` makes every check below in the target's clone and prints that line, or says why there is none.
What the text says, all of it under the signature:

- `merges <default> <its head>`: the branch that was merged and the commit it was at.
- `was` and `now`: the wip's change against the default branch before and after. Files are counted as
  text and a rename as a removal and an addition.
- `beyond merge`: the files in which the tip is not git's own merge of the old head and the default
  branch: a conflict someone (or cake) solved, or any other edit. 0 means git's merge and nothing
  else.
- `undone`: how many of those files the wip had changed (between its common commit with the default
  branch and the old head) and are now exactly as at the default branch's head, absent if absent
  there. Work the default branch itself took in or took back is not counted, since git's own merge
  says the same. It finds a file whose whole change was dropped. A change dropped in part, or in a
  file the default branch renamed, is counted only by `beyond merge`: read those files when it is
  not 0.
- `commits`: commits neither the old head nor the default branch has.

The `#` lines above the order name the files `beyond merge` counts, mark those that are undone, and
say whether the content differs from the old head's. They are not signed.

The text is held byte for byte: another space, a tab or a line break anywhere in it, its ends
included, makes it no order. It is at most 300 characters, what the Touch ID prompt shows whole; a
longer one is neither printed nor carried out. The example above is 240 characters with `o/r` and
`wip/bob` on `main`; a repository name of 31 characters with four-digit file counts and six-digit
line counts gives 296.

`cake signed-serve` carries it out only on Bobby's own signature. It makes the same checks again
against origin as it is then, and sends nothing unless all hold:

1. the branch is a `wip/*` branch and no trunk, and origin and GitHub both name the order's repository;
2. the serving clone is not shallow and has no replace refs or grafts, so ancestry read there is real;
3. origin holds exactly `<old>` for the wip;
4. the tip, which must be in the clone or given by origin by its id, descends from `<old>` and
   contains the head origin has for the default branch now;
5. the tip is itself the merge: two parents, the first `<old>` or a descendant of it, the second that head;
6. `<old>` and that head have diverged, from one best common commit;
7. no added commit is signed: a wip is unsigned, what is served from it is signed;
8. each added commit's author and committer addresses are already on a commit of the wip. An address
   is not proof of a person; this keeps someone else's commits from being swept in;
9. every word and number is what the signed text says.

The push is git's, through the clone's hooks: the merged trees are only in the clone, so the API
route of the first form cannot make them. It carries a lease on exactly `<old>`. Descent is checked
first, so the lease can drop nothing; it makes origin refuse when the wip moved after it was read. If
the default branch moves in that moment, the push is still a fast-forward, one step behind.

An order whose tip origin already holds, such as one repeated because its reply was lost, is answered
"already there". When git reports an error for the push, origin is read once more and the reply says
what it holds: the tip is "already there", the old head is "nothing was sent", and any other commit,
no branch or no answer is "unknown": look at the branch before ordering again.

A repository that refuses unsigned commits refuses the push, and nothing moves. The result is a wip of
more than one commit, so slices are served from it only once it is flattened again. A cake that does
not know this form answers "not an order". Tested by
`bobbys_stand_push_order_fast_forwards_a_wip_main_was_merged_into`,
`a_merge_stood_wip_that_fails_a_check_gets_no_order_and_is_not_pushed`,
`a_merge_form_order_that_no_longer_says_what_is_there_sends_nothing`,
`a_merge_form_push_that_fails_is_answered_by_what_origin_holds_then`,
`a_merge_form_order_the_prompt_would_not_show_whole_is_refused` and
`a_merge_form_order_shows_solved_conflicts_and_undone_work` in `crates/cake/tests/signed.rs`.

## Unattended wip push: the one thing in Empathic cake pushes without a signature

A `cake watch` entry for an Empathic repository may declare `unattended_wip_push = "wip/bdelanghe"`. Then, and only in a watch
pass with `stand = true`, the wip that pass has just stood and re-iced is pushed **without a signature**. Nothing else changes:
- **What it pushes:** only the entry's wip, only when its `branch` is literally the declared value, the value is a `wip/*` branch
  and no trunk (GitHub's default branch, the remote's, the plan's, main, master, trunk), GitHub's `full_name` is the entry's
  repository, and the remote has one push URL, equal to its fetch URL, which reads (as `git remote get-url --push origin`
  gives it, after `insteadOf`) as exactly `github.com/<the entry's repository>` in one of three spellings:
  `https://github.com/o/r`, `ssh://git@github.com/o/r` or `git@github.com:o/r`, with or without `.git`, case aside. A local
  path, another host, an ssh host alias, a mirror, a remote helper (`<helper>::<url>`), any other scheme (`file://`,
  `git://`, `http://`), a `#` or `?`, userinfo other than ssh's `git@`, a port or a `%` escape is refused. This check reads
  the URL's text only: where the push really goes still follows `~/.ssh/config` (a `Host github.com` block), `core.sshCommand`,
  `GIT_SSH_COMMAND` and `http.proxy`, which it does not see. The push is `cake stand --push`'s: an explicit refspec `<commit>:refs/heads/<wip>`, leased on the full commit id
  the pass fetched, over a `backup/wip-*` branch that keeps origin's old commit.
- **Only what was stood, from what origin had:** a stand under the declaration starts only when the local wip is origin's
  wip or behind it, so the push carries nothing origin never had. When a stand and its re-ice both finish in `cake watch`'s
  own pass, and the entry has a plan.toml that was re-iced, the stood commit is recorded in the clone as
  `refs/cake/stood/<wip>` (`cake stand --all` records nothing); the push is made only when the local wip is that commit (this pass's
  stand, or an earlier pass's whose push did not happen). Otherwise it waits for the signed order, with the reason.
- **Hooks:** cake never passes `--no-verify` and never sets `core.hooksPath`, so git runs the pre-push hook the clone's own
  config names: `.git/hooks/pre-push`, unless the clone (or the user's global or system config) points `core.hooksPath`
  somewhere else, when it is the hook there. A refusal (by the hook, the lease or anything else) is reported with git's words
  and origin's wip is left as it was. Anything else is refused, nothing is sent, and the attention page has the "behind"
  item with the reason.
- **What it does not touch:** slice branches, `cake signed-serve`, `cake serve`, `cake land` and every other push in Empathic
  still need the signature. watch never serves an Empathic entry. `cake stand --push` and `cake stand --all` ignore the
  declaration and keep refusing.
- **Who pushes:** whatever git credentials the clone has (the machine's gh credential helper); cake adds none.
- **The record:** before git is asked to push, one JSON line is appended (and synced) to `unattended-wip-push.jsonl` in the
  watch's `--state` directory: `{time, repo, branch, old, new, unsigned: true, phase: "attempt"}`. If that line cannot be
  written, the push is not made. After git answers, a second line with `phase: "result"` and `result` follows: `pushed`,
  `refused: ` and git's words, or `unconfirmed: ` and git's words when git reported an error and the remote cannot be read
  to tell. An error from git with the pushed commit on the remote is `pushed`; if that one cannot be written after a push was made, the stand's reason says so.
  The file is only appended to; cake never rewrites or prunes it. The push is also one line in the pass's detail and in
  the target's stand record (`unsigned: true`, repository, branch, the old and the new commit, and the words "pushed
  WITHOUT A SIGNATURE, under this entry's declaration"), but the stand record is overwritten each pass: the `.jsonl` file is
  the lasting record.
- **Turning it off:** remove the `unattended_wip_push` line from the entry. Without it, the stood wip waits for the signed
  order as before.
