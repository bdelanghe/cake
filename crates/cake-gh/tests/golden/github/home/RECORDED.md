Recorded 2026-10-29 on bdelanghe/home (private, Bobby's), while cake served the workflows-hardening stack:

    gh api repos/bdelanghe/home/pulls/814 > pulls-814.json   (#814, position 1 of native Stack #816: its `stack` field is the
                                                            short pull-request-stack shape: base {ref, sha}, size, position)

`cake serve pr --update` failed to parse this reply ("missing field created_at") until cake-gh-gen stopped naming
the POST /stacks reply `pull-request-stack`, which shadowed the description's own definition of that name.

Recorded 2026-10-29 while landing Stack #862 (#859→#864): the check runs of #859's head 42e29fd, two `enable` runs (one cancelled by a newer push of the same workflow, one success). `cake land` read the cancelled one as a failure until it counted only the latest run of each name:



    gh api repos/bdelanghe/home/commits/<42e29fd…>/check-runs > check-runs-859-42e29fd.json
