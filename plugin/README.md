# The cake plugin for Claude Code: a log of hand-run git, gh and jj writes

cake is meant to be the interface to a wip, its slices and their pull requests, with git and gh only at its
edges. This plugin measures how far that is true. It does one thing: before each `Bash` tool call, it runs
`cake hook pre-tool-use`, which appends one line to a log for every git, gh or jj **write** verb in the
command.

It is log-only. It prints nothing into the session, warns nobody, and refuses nothing; the hook exits 0
whatever it is given. It is not a guard, and a verb reached through a variable, an alias or a script file is
not seen.

## What is logged

One JSON object per line in `$XDG_STATE_HOME/cake/vcs-writes.jsonl` (`~/.local/state/cake/vcs-writes.jsonl`
without the variable):

```json
{"cwd":"/path/of/the/session","session":"<session id>","tool":"git","ts":1796155200,"verb":"push"}
```

`verb` is the verb words only: `push`, `pr create`, `api POST`, `git push`. The command's arguments are
never written, because a command line can carry a token.

Reads are not logged: `git status`, `git log`, `git fetch`, `gh pr view`, `gh api` with no method and no
field, `jj log`, and the listing forms of `git branch`, `git tag`, `git stash`, `git worktree` and
`git remote`.

## Requirements

`cake` on the session's `PATH`, at a version that has the `hook` verb.

## Files

- `.claude-plugin/plugin.json`: the plugin's name and description.
- `hooks/hooks.json`: the one `PreToolUse` hook on `Bash`.

Installing it on a machine is that machine's owner's decision; nothing in this repository installs it.
