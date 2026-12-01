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
signed-serve acts only on a message from `bobby` whose text is exactly `cake serve <owner/repo> <slice> plan <sha256>`.
The sha256 is the one that `cake serve pr --only <slice> --dry-run` printed, for a repo listed in the targets file. For that one slice it:
1. re-runs the dry run with `--expect-plan` (a changed plan stops here);
2. bakes the slice's branch from the target's pinned wip and pushes it (`pr/*`, `stack/*` or `cake/*` only; the repo's pre-push hook still applies);
3. serves it with `--expect-plan`;
4. replies to bobby with the PR link, acks the message, and records its id, so a message is never acted on twice.
Any other text, sender or repo is answered (or, from anyone but bobby, only acked) and nothing is sent.
The fleet only queues the request (`chitin say --as bobby --queue cake-serve "cake serve …"`). His approval on /approve is the "y".

## One signature for a whole plan
A plan of thirteen slices would need thirteen signatures. One order can cover the plan instead. Its text is exactly
`cake serve <owner/repo> all <N> slices plan <sha256>`, where `<N>` is the plan's slice count (decimal, at least 1, no leading zero)
and `<sha256>` is the one `cake serve pr --dry-run` prints with no `--only`: the hash over every request the whole plan would send.
`cake signed-orders --targets T --plan-order` prints that line for each target. Above it are `#` lines, which are never an order:
one per slice with its branch and whether pushing it is new, unchanged or a force-push with a lease, then the totals.

What a plan-wide signature authorises, and nothing more:
- **Which repo:** the one repo named in the order, and only if it is in the targets file. Branches go to `origin` of that target's clone.
- **Which plan:** the one whose whole-plan hash is `<sha256>`, recomputed by signed-serve before anything is sent.
- **How many branches:** exactly `<N>`, one per slice, each named `pr/*`, `stack/*` or `cake/*`. signed-serve counts the plan's slices
  itself; a different count is refused. A plan with any slice that cannot be served alone gets no plan order, and one is refused.
- **Force-pushes:** each branch is baked from the pinned wip and pushed with `--force-with-lease`. A branch already on origin with
  another commit is replaced. The lease is the value read from origin just before that push, so it guards against a push racing
  this one, not against replacing what was there. `signed-orders --plan-order` says which branches that is, as of the clone's last fetch.
- **Pull requests:** one opened or updated per slice, by the same request the per-slice order sends. Nothing is closed, merged,
  deleted or retargeted beyond what a per-slice order already does. The plan's stack requests are in the hash but are not sent,
  as with per-slice orders.
- **What voids it:** a change to the plan, a wip that moved in the targets file, or a change on GitHub that alters any request
  (a pull request opened, closed or edited) changes the hash; the order is then refused with both hashes and nothing is sent.

Carrying it out: the count and the whole-plan hash are checked first. Then each slice, in plan order, goes through the per-slice
steps above with its own freshly computed hash. The first slice that fails stops the rest. The reply names every slice served, with
its link, the slice that failed and why, and the slices not sent. Who may order is unchanged: the `senders` list covers both forms.

A per-slice order and a plan order for the same plan may both be queued. Each message is still answered once. Whichever is carried
out second is checked against GitHub as it then is. Serving a slice opens its pull request, which changes that slice's requests and
so both its own hash and the whole plan's: the second order no longer matches and is refused with both hashes, nothing sent. So a
per-slice order carried out first voids a queued plan order for the same plan, and the other way round. Only when the first sent
nothing (it was refused, or failed before a pull request was opened) is the second carried out as signed.
