# Landing, approvals and the watcher

This is the part of cake that **merges and pushes**. Everything in the README quick start sends nothing; this document is the one to security-review before you enable any of it. See also docs/signing.md (why GitHub signs the squash).

## `cake land`

`cake land --github-repo o/r --github gh [--apply]` is a bors-style queue. From the bottom of a chain it takes the longest run of slices whose PR is open, pinned (`cake pin`), not a draft, and green (every check run of its head commit succeeded; the latest run of each name counts). The bottom PR must be on the trunk. It lands the run one PR at a time from the bottom, each with one `PUT …/pulls/{n}/merge-async` (`merge_method = squash`, `sha` = that PR's head as checked, so GitHub refuses if the head moved after the check). One at a time because GitHub bypasses rules only for the bottom-most PR of a stack. After a landing the PRs above are put back on the one below (`restack_after` in `crates/cake/src/main.rs`). Without `--apply` it is a dry run that says why each waiting slice waits.

Every chain is its own queue; each pass lands from the first chain with a ready run (`land::plan_land_after`), and `--apply` repeats until none is ready.

## Approvals

Some landings need a signed word. An **approval** is a message on **chitin** (the signed message bus between Bobby's agents; `--approval <chitin msg id>`), from a signer whose key or passkey chitin verified.

- **Plan sha256** is the sha256 of the requests `serve pr` derives (what is sent to GitHub), not of the plan file. `cake serve pr --dry-run` prints it; `--expect-plan SHA256` makes `serve` refuse if it differs. An approval's text must name it. For approvals the hash is taken with no pins, since pinning changes only the glance in the PR body, not what lands (`crates/cake/src/main.rs`, `cake_core::pins::sha256` over the serialized requests).
- **Approver classes** (`crates/cake/src/approvers.rs`, `crates/cake/policy/approvers.toml`). Only for the repos the policy's `repos` lists (today `bdelanghe/home`; any other repo lands as before, without classes), each changed file of the run falls in zero or more classes: `own-pin`, `upstream-pin`, `authority-narrowing`, `secret-ref`, `bobby-only`. A landing that touches a class needs `--approval` naming the plan sha256, from a signer every touched class allows. `bobby` may approve anything; `bobby-only` is never delegable. Unclassified files land on green.
- **`--accept-failed ci-definition --approval <id> [--state D]`** is the most privileged act: land past exactly one failing check, `ci-definition`, a check a repository's CI is set to fail on any change to its `.github` (cake knows only the name, `accept::ACCEPTABLE`). Required: the approval is from `bobby`, verified by key or passkey (a socket-tier "bobby" is any local process); it names the plan sha256; every slice is pinned and every other check is green. The squash then merges with the rules bypassed (`bypass_rules`). The record is printed, appended to `<D>/land-audit.jsonl` (default `~/.local/state/cake`), commented on the PR and carried in the squash commit's message.
- **`--signatures-ruling <chitin msg id>`**: for repos the ruling names (bdelanghe/home, bdelanghe/cake), an all-green, pinned landing passes the required-signatures rules for cake's unsigned slice commits (Bobby's standing ruling); each audit line cites it.
- **Bobby's signature, on `empathic/*`**: cake merges nothing there unless Bobby signs the landing, and `cake land` asks for that signature itself (next section). There is no flag carrying an approval id, and chitin has no part in it. Those repos' PRs are Bobby's, which is also why `watch` skips them (`crates/cake/src/watch.rs`).

## Signing a landing

On `empathic/*`, `cake land … --apply` is the one step from "pinned, green" to landed. For each PR, just before the merge would be sent, cake:

1. computes the statement from the request it is about to send, `cake land: squash-merge <owner>/<repo>#<n> into <base branch> at head <40-hex sha>` (ending `, bypassing branch rules` when the request sets `bypass_rules`), checks it against what GitHub says of the pull request (its repository, number, base, head, open), and prints it;
2. asks for Bobby's signature over exactly that text: Touch ID through the Secure Enclave on this Mac; if that is cancelled or there is no signer here, and a passkey grant counts (below), and the landing does not bypass branch rules, it prints one https link to the sign page, where a passkey signs the same text (this is the path from an iPhone), and waits for it (`--sign-wait SECONDS`, default 900; `0` prints the link and stops);
3. verifies the signature against Bobby's public key, which is compiled into cake (`crates/cake-sign`, `BOBBY_SPKI`);
4. reads the pull request from GitHub again, refuses if its repository, base, head or state is no longer what was signed, and only then sends the merge.

The gate applies when the owner is `empathic` in the `--github-repo` argument or in the `base.repo.full_name` GitHub returns for the pull request (so an old name of a renamed or transferred repository does not step around it), to any argument that is not plainly `owner/name`, and whenever that read of the pull request fails or does not name its repository: not knowing whose it is, is not a way around the gate.

`--sign auto|touch-id|passkey` picks the path (default `auto`: Touch ID, then the link). A passkey signature is stored by the sign page under `<state>/land-sign/` and is good for five minutes counted from when the sign page issued its challenge (when the page was opened, not when the passkey was tapped; a clock up to 60 seconds ahead is tolerated); so "sign from the phone, then run `cake land` again" works within that time. Once used, a mark named for what was signed is created under `<state>/land-sign/used/` and the stored file is removed; the same signature put back, in either of the two forms an ECDSA signature has, is refused, and so is any signature if the mark cannot be written. The signature is spent when cake takes it, before the merge is sent: if nothing then lands (the pull request changed, GitHub refused the merge, the run died), that signature is gone all the same, and Bobby signs again.

After a signed merge cake reads the pull request once more. If its base is then not the base the signature names (it was changed in the moment between cake's last look and GitHub's merge), cake cannot undo the merge; it says so loudly and the audit line carries `off_signed_base`. If that read fails, cake does not know the base and says exactly that (`signed_base_unchecked` on the audit line), not that the merge was off the base. And if GitHub accepts the merge but has not finished it after two minutes, cake stops asking and says so (status `pending`): nothing then checked whether it landed or on which base.

**What this gate is and is not.** The gate is in cake: it decides what `cake land` sends. GitHub does not enforce it. Anything holding a token that can merge on `empathic/*` can still call GitHub's merge API directly, without cake and without a signature, and the files under `<state>` (the used list included) belong to the same user an agent runs as. Until GitHub itself refuses an unsigned merge there (a ruleset, or a merge credential only the signed path can reach), the signature proves that a landing cake made was Bobby's; it does not prevent a landing made around cake.

What makes a signature cake accepts Bobby's presence and not an agent's word:

- A Touch ID signature is made by the Secure Enclave key, which signs only after Touch ID. The signer program (`chitin-se`, from the `bobby` seat file, or `CAKE_SE_SIGNER`) is not trusted: whatever it prints is verified against the compiled key, and a signature that does not verify is a refusal, never a fall-through.
- A passkey counts only if the same compiled key endorsed its registration (the file `chitin webauthn register` wrote), a grant that counts names it with the same key (below), and the assertion must have user presence and user verification set, for the sign page's origin, over a challenge that is the sha256 of the statement and its time.
- The signed bytes name the repository (lowercased), the PR number, the base branch, the head sha, the merge method and whether branch rules are bypassed. A signature over any other head, base, PR or repository, or one without the bypass, does not verify for this one. If the head moves, the old signature is worth nothing.
- Everything else (the request file, the stored signature file, the seat file, the environment variables) is untrusted input to cake: none of it makes `cake land` send a merge without a signature that verifies.

The record: the audit line in `<state>/land-audit.jsonl` carries `merge_signature` (who, how, the text, a reference, and the signature itself so anyone can re-verify), a refused attempt writes a `refused` line, and the squash commit's message ends with a line naming the signature reference and the text.

### Which passkeys may approve a landing: the grant

Registering a passkey with chitin says it may approve queued messages. It does not say it may merge. A passkey approves a landing only while a **grant** names it: one line Bobby signs with Touch ID at this Mac, shown whole in the prompt, that reads `cake: 2 passkeys may approve landing pull requests, never one bypassing branch rules: phone #1a2b3c4d, tablet #5e6f7a8b. Valid 2026-12-09 17:00:00 to 2027-03-09 17:00:00 UTC. Same as the last grant. (...)`. It gives the count, each passkey's label with a short hash of its id and key, the start and the end in UTC, and what changed since the last grant. The hex in brackets ties the signature to the sign page and the exact list of ids, keys and labels.

- **Read the Touch ID prompt, not the terminal.** `cake passkeys grant` also prints the text, but any program can print a line; what is signed is what the prompt shows. Check the count and the names there. The line about what changed is worked out from the grant file, which is the user's file and so an agent's to edit: it is a help, not the proof. The count and the names are what is signed.
- `cake passkeys grant [--days 1..90]` renews: ONE Touch ID prompt for the passkeys the last grant named, and no other. A passkey that was dropped, or registered since, does not come back by renewing. `--add NAME` adds one and `--drop NAME` leaves one out, named by its short hash, its id, or a label only one passkey has; `--all` names every passkey registered and endorsed here. The first grant, or the first after a revocation, has no set to renew and needs `--all` or `--add`. The grant is written to `~/.local/state/cake/land-sign/passkeys.grant.json` (`CAKE_SIGN_GRANT`). `cake passkeys` reads it back: who may approve, until when in UTC, how many days are left.
- Two passkeys with the same label (after trimming to 24 characters) are never granted together, since the prompt could not tell them apart: cake asks nothing and says to name one by its hash. A grant admits the exact key it names: another key registered later under the same id or label does not count.
- The text must fit what the signer shows whole, 300 characters; cake asks nothing for a longer one. Three passkeys with long labels fit; more need shorter labels.
- A grant lasts 90 days at most; cake refuses one that says more. After it expires no passkey approves a landing, Touch ID at the Mac still does, and `cake land` says to run `cake passkeys grant`. So the cost is one Touch ID about every 90 days, four a year.
- **Revoking is a time, not a counter.** cake has a time compiled in (`GRANT_NOT_BEFORE` in `crates/cake-sign`): a grant issued before it counts for nothing. The issue time is in the signed text and a grant dated in the future is refused, so raising `GRANT_NOT_BEFORE` to now and releasing cake ends every grant signed so far, whatever file is deleted or put back. To drop one lost phone without a release, sign a new grant with `--drop`; the older grant file, if someone puts it back, still counts until it expires or the compiled time passes it. That window is the reason for the 90 days.
- The grant is signed for its own purpose (`cake-land-passkeys` in the signed bytes): a landing signature is not a grant and a grant is not a landing signature. A passkey cannot grant; only Touch ID does.
- **A landing that bypasses branch rules is signed with Touch ID at the Mac and nothing else.** A stored passkey signature for it is set aside unread, no link is offered, `--sign passkey` is refused, the sign page answers 403 for such a request, and the passkey check itself refuses a statement that bypasses, whoever calls it.
- **Every passkey landing carries a notice.** `cake land` prints `NOTICE: a passkey, not Touch ID at this machine, approved this: <text>. Passkey: <label> #<hash> (grant issued <time> UTC, good until <time> UTC)...` on stderr, the audit line's `merge_signature` carries the same line as `notice` with the passkey's name and the grant's times in `evidence`, and it is the last paragraph of the squash commit message, so it is on the branch too. cake sends no message to anyone; where the audit record takes the proof in `cake land` is where a push notice would hook in.
- Not covered: the grant file and the used marks are the user's files, as all of cake's state is. A process running as the user can delete the grant (which only removes power) or put an older signed one back (bounded as above); it cannot write one. cake also relies on the signer showing what it signs: a signer that signs for a caller without showing the text would sign a grant unseen.

Each PR of a run needs its own signature, because a later PR's head is only known after the earlier one landed and the stack was rebased.

`cake serve sign --listen 127.0.0.1:PORT --login TAILNET_LOGIN [--state D]` is the sign page. It is loopback only and meant to sit behind the tailnet proxy under the origin the passkeys were registered for, at `/cake-sign`. It shows the text of one request and one button, takes a passkey assertion, verifies it the same way `land` does, and stores it. It sends nothing to GitHub and holds no token.

Environment, all optional: `CAKE_SIGN_SEAT` (seat file; default `~/.config/lobby/seats.d/bobby.json`), `CAKE_SE_SIGNER`, `CAKE_SIGN_ORIGIN`, `CAKE_SIGN_URL`, `CAKE_SIGN_CREDENTIALS`. None of them can widen what counts as a signature.

The other signed words above (`--approval` with `--accept-failed` or approver classes, `--signatures-ruling`) and `signed-serve` / `signed-orders` are still chitin messages. They are different shapes: a standing ruling given once, and orders queued to a service seat that acts later with nobody at the terminal. Moving them is a follow-up, not half of this change: the merge approval has exactly one path.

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

## Claude Ship

[Claude Ship](https://code.claude.com/docs/en/claude-ship) is Anthropic's set of agents for GitHub pull requests. This section is from its docs as read on 2026-11-23 and from cake's code; none of it has been run against a repository with Ship turned on. The README ("With Claude Ship") has the part about slice branches.

- **Two things are called approvals.** cake's **approval** is the chitin message above. **Claude Approvals** is a GitHub check named `Claude Approvals`, decided by `.claude/approvals.yml` on the default branch. Neither reads the other: `policy/approvers.toml` classes files for `cake land`, and the policy file's rules match paths for the check.
- **To `land`, `Claude Approvals` is one more check of the head commit.** `land` counts a check green when it completed as `success`, `neutral` or `skipped` (`Checks::from_github`, `crates/cake-gh/src/land.rs`). In observe mode the check ends neutral, so it is green to `land` as it is to GitHub. While it waits for a person, GitHub lists it as pending and marked "Action required": a run that has not completed makes `land` wait, and one concluded `action_required` counts as failed, so the slice is not ready either way (which of the two GitHub reports has not been observed).
- **Some slices get no check.** A draft gets none, so a slice in planning has none. In observe mode a PR that targets a branch other than the default gets none either (unless it changes a policy or classifier file), so in a chain only the slice on the trunk is evaluated. The pages read do not say what an enforced policy does with a PR on another branch.
- **A check that has not reported is not counted.** `land` reads the check runs GitHub lists for the head; a required check with no run yet is not among them (`cake status` shows it as `missing`; `land` does not read that). Without `bypass_rules`, GitHub's own rule still holds the merge. With it (`--signatures-ruling`, `--accept-failed`), GitHub bypasses every rule the signed-in account may bypass, not only the signatures rule (the field's description in `crates/cake-gh/spec/github-subset.json`). Where `Claude Approvals` is required, require it in a ruleset that account cannot bypass.
- **`land` merges the PR's head as GitHub has it.** It asks that the slice is pinned and that this head's checks are green; it does not compare the head's tree with the pinned slice's tree (`land_chain`, `crates/cake-gh/src/land.rs`). A green commit that PR Steward, or a reviewer, pushed onto a pinned slice's branch would land with the slice, and it is not in the wip. `cake watch --land` lands only in a pass that has just pushed every slice branch again; a bare `cake land --apply` pushes nothing. Before a bare landing, run `cake serve pr --update`: it refuses when GitHub's tree is not the baked one.
