#!/usr/bin/env bash
# Re-record the goldens in this directory. Every file here is a real response or an extract of a
# published description; none is written by hand. Needs `gh` (logged in) and `jq`.
#   RECORD.sh openapi <path to api.github.com.json at a pinned commit of github/rest-api-description>
#   RECORD.sh graphql <schema.docs.graphql> <fetched date>   the draft/ready mutations
#   RECORD.sh toolpath     GETs only (empathic/toolpath is public; nothing is sent to it)
#   RECORD.sh shop         GETs only: the replies `cake shop` reads, as extracts
# The bdelanghe/cake responses under github/cake/ were recorded once, by hand, when the PRs and
# the stack they describe were made (github/cake/RECORDED.md has the commands).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
case "${1:-}" in
  openapi)
    spec=${2:?api.github.com.json}
    commit=${3:?the github/rest-api-description commit it came from}
    jq --arg c "$commit" '
      def ops: {"/repos/{owner}/{repo}/pulls": ["get","post"], "/repos/{owner}/{repo}/pulls/{pull_number}": ["get","patch"], "/repos/{owner}/{repo}/stacks": ["get","post"], "/repos/{owner}/{repo}/stacks/{stack_number}": ["get"], "/repos/{owner}/{repo}/stacks/{stack_number}/add": ["post"], "/repos/{owner}/{repo}/stacks/{stack_number}/unstack": ["post"], "/repos/{owner}/{repo}/issues/{issue_number}/assignees": ["post","delete"], "/repos/{owner}/{repo}/pulls/{pull_number}/requested_reviewers": ["post","delete"], "/repos/{owner}/{repo}/issues/{issue_number}/labels": ["put","delete","post"], "/repos/{owner}/{repo}/statuses/{sha}": ["post"], "/repos/{owner}/{repo}/pulls/{pull_number}/merge-async": ["put"], "/repos/{owner}/{repo}/pulls/{pull_number}/merge-async/{uuid}": ["get"], "/repos/{owner}/{repo}/commits/{ref}/check-runs": ["get"], "/repos/{owner}/{repo}/branches/{branch}": ["get"], "/repos/{owner}/{repo}/rules/branches/{branch}": ["get"]};
      . as $d | {
        "source": {"repo": "github/rest-api-description", "commit": $c, "file": "descriptions/api.github.com/api.github.com.json", "info_version": .info.version},
        "paths": (ops | with_entries(.key as $p | .value = (.value | map({key: ., value: ($d.paths[$p][.] | {operationId, summary, description, parameters: (.parameters | map(if ."$ref" then ($d.components.parameters[."$ref" | split("/") | last]) else . end)), requestBody: (.requestBody.content."application/json".schema // null), responses: (.responses | map_values(if ."$ref" then {"$ref": ."$ref"} else (.content."application/json".schema // {}) end))})}) | from_entries))),
        "schemas": ($d.components.schemas | {"pull-request-stack-minimal", "pull-request-stack-pull-request", "pull-request-minimal"})
      }' "$spec" > "$here/openapi/pulls-and-stacks.json"
    ;;
  graphql)
    # the two draft/ready mutations and their input types, from GitHub's published GraphQL schema
    schema=${2:?schema.docs.graphql (https://docs.github.com/public/fpt/schema.docs.graphql)}
    fetched=${3:?the date it was fetched}
    mkdir -p "$here/graphql"
    {
      echo "# extract of https://docs.github.com/public/fpt/schema.docs.graphql, fetched $fetched (RECORD.sh graphql)"
      for m in convertPullRequestToDraft markPullRequestReadyForReview; do
        echo "# Mutation.$m"
        awk -v m="  $m(" 'index($0, m) == 1 {p=1} p {print} p && /^  \)/ {exit}' "$schema"
      done
      for t in ConvertPullRequestToDraftInput MarkPullRequestReadyForReviewInput; do
        awk -v t="input $t {" '$0 == t {p=1} p {print} p && /^}/ {exit}' "$schema"
      done
    } > "$here/graphql/pull-request-draft.graphql"
    ;;
  toolpath)
    out="$here/github/toolpath"; mkdir -p "$out"
    # the open stack #359..#370, one exact head lookup per branch (what a client does before creating)
    for b in pr/01-convo-breakdowns pr/02-goldens-core pr/06-resume-fixes pr/07-insta-goldens \
             pr/08-resume-opencode pr/09-antigravity-format pr/10-opencode-session-ids \
             pr/11-harness-formats pr/12-goldens-all-harnesses pr/13-webmock pr/14-claims-audit \
             pr/15-no-secrets pr/118-ci-hardening; do
      gh api "repos/empathic/toolpath/pulls?head=empathic:$b&state=open" > "$out/pulls-head-${b//\//-}.json"
    done
    gh api "repos/empathic/toolpath/stacks" > "$out/stacks.json"
    gh api "repos/empathic/toolpath/stacks?pull_request=359" > "$out/stacks-pull_request-359.json"
    ;;
  shop)
    # what `cake shop` reads, as extracts (jq keeps the fields it reads): a user's repo list, then one
    # branch lookup and one compare per repo (a user's own repos come from /user/repos, which has the
    # private ones; /users/NAME/repos does not).
    out="$here/github/shop"; mkdir -p "$out"
    gh api 'user/repos?affiliation=owner&per_page=100' --paginate \
      | jq -s '[.[][] | select(.name == "cake" or .name == "brand" or .name == "bdelanghe.github.io") | {name, archived, default_branch, private, description, language, pushed_at}]' > "$out/repos-bdelanghe.json"
    gh api 'repos/bdelanghe/cake/pulls?state=open&per_page=100' | jq '[.[] | {number, draft, user: {login: .user.login}}]' > "$out/pulls-cake-open.json"
    for r in bdelanghe/cake empathic/toolpath; do
      n=${r#*/}
      gh api "repos/$r/branches/wip/bdelanghe" | jq '{name, commit: {sha: .commit.sha, commit: {committer: {date: .commit.commit.committer.date}}}}' > "$out/branch-$n-wip-bdelanghe.json"
      gh api "repos/$r/compare/main...wip/bdelanghe?per_page=1" | jq '{status, ahead_by, behind_by, total_commits}' > "$out/compare-$n-main-wip-bdelanghe.json"
    done
    ;;
  *) echo "usage: RECORD.sh openapi <spec.json> <commit> | toolpath | shop" >&2; exit 2;;
esac
