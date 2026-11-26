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
signed-serve acts only on a message from a sender the targets file's top-level `senders` lists (default `["bobby"]`) whose text is
exactly `cake serve <owner/repo> <slice> plan <sha256>`. The sha256 is that one slice's: the plan sha256 of
`cake serve pr --update --github gh --only <slice> --dry-run`, which differs per slice and from the whole-plan dry run;
`cake signed-orders --targets T` prints the exact lines. The repo must be listed in the targets file. For that one slice it:
1. computes that hash again and stops if it differs from the signed one (a changed plan stops here);
2. bakes the slice's branch from the target's pinned wip and pushes it (`pr/*`, `stack/*` or `cake/*` only; the repo's pre-push hook still applies);
3. serves it with `--expect-plan`;
4. replies to the sender with the PR link, acks the message, and records its id, so a message is never acted on twice.
Any other text or repo is answered, a sender not in `senders` is only acked, and nothing is sent.
The fleet only queues the request (`chitin say --as bobby --queue cake-serve "cake serve …"`). His approval on /approve is the "y".
