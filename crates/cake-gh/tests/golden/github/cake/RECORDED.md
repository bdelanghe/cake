Recorded 2026-10-28 on bdelanghe/cake, by the requests beside each reply (`*.request.json`):

    gh api -X POST repos/bdelanghe/cake/pulls --input pulls-create-2.request.json   > pulls-create-2.json   (PR #2)
    gh api -X POST repos/bdelanghe/cake/pulls --input pulls-create-3.request.json   > pulls-create-3.json   (PR #3, on #2's branch)
    gh api -X POST repos/bdelanghe/cake/stacks --input stacks-create-4.request.json > stacks-create-4.json  (201; the stack of #2 and #3)
    gh api 'repos/bdelanghe/cake/stacks?pull_request=3'                             > stacks-pull_request-3.json

They are the PRs that brought these goldens in; they cannot be re-recorded, only replaced by new ones.
    gh api repos/bdelanghe/cake/commits/74690c01725c883ac694a767833d33aa53f230d4/check-runs > check-runs-74690c0.json  (main after #24: green)

Recorded 2026-10-29 (GETs):

    gh api repos/bdelanghe/cake/pulls/3                 > pulls-3-stacked.json   (#3, closed, position 2 of native Stack #4: the short `stack` field, base.sha null)
    gh api repos/bdelanghe/cake/commits/<#35 head>/check-runs > check-runs-35-superseded.json

#35 was a throwaway PR (closed unmerged, branch deleted): it was closed and reopened while its `test` run was in progress,
so the newer run of the same workflow cancelled the older one (the workflow's concurrency group). Two `test` runs on one
head, cancelled and success: what `cake land` must read as green.

Recorded 2026-12-02 (GET):

    gh api repos/bdelanghe/cake/pulls/134               > pulls-134-label.json   (#134, opened by the eat job with the label `cake`, which has no description: labels[].description null, which the description calls a required string; a machine's name is cut from its body)
