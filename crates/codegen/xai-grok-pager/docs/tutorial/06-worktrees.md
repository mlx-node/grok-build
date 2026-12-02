# Parallel Work: Worktrees & Dashboard

Want `mlx-agent` working on a feature while you (or another session) edit
the same repo? **Git worktrees** give each session an isolated checkout —
no stashing, no stepping on each other's changes.

## Start a session in a worktree

- **From anywhere:** press `Ctrl+N` (twice to confirm) for a new session,
  then choose the worktree option.
- **From the welcome screen:** press `Ctrl+W` (inside a git repo) to open
  the New Worktree dialog.
- **From the shell:**

  ```bash
  mlx agent --worktree=my-feature "refactor the parser"
  # or directly: mlx-agent --worktree=my-feature "refactor the parser"
  ```

  (Use `=` so the prompt is not parsed as the worktree name.)

## Fork & monitor with the Dashboard

- **`/fork`** branches your current conversation into a parallel session —
  optionally add a directive: `/fork try the async approach`.
- **`/dashboard`** (or **`Ctrl+\`**, or `mlx-agent dashboard`) opens the
  multi-session roster grouped by state: who needs input, who is working,
  and who finished. Peek, dispatch replies, pin, or jump straight in.
- Resuming later? `--resume <id> --worktree --restore-code` is the safest way
  to check out the session's recorded Git `HEAD` commit in a fresh worktree
  (`HEAD` only — staged, unstaged, and untracked edits are not restored;
  in-place `--resume <id> --restore-code` stashes tracked and untracked edits
  if `HEAD` differs, but excludes git-ignored files, which `git checkout` can
  overwrite if tracked by the target commit).

*Go deeper: `/docs Session Management` or `/docs Agent Dashboard`*
