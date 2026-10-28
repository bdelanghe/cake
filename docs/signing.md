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
