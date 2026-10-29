Recorded 2026-10-29 on bdelanghe/home (private, Bobby's), while cake served the workflows-hardening stack:

    gh api repos/bdelanghe/home/pulls/814 > pulls-814.json   (#814, position 1 of native Stack #816: its `stack` field is the
                                                            short pull-request-stack shape: base {ref, sha}, size, position)

`cake serve pr --update` failed to parse this reply ("missing field created_at") until cake-gh-gen stopped naming
the POST /stacks reply `pull-request-stack`, which shadowed the description's own definition of that name.
