---
name: merge
description: >-
  Merge (land) the current change in the ogre repository
  (git@github.com:colinmarc/ogre) onto origin/main using jj. Invoke only when
  the user has explicitly requested merging or landing the change, not merely
  for review, preparation, running checks, or skill installation.
disable-model-invocation: true
metadata:
  delta-action: land
---

# Merge a change into ogre `main`

Being invoked (via Merge Change, `/merge`, or an explicit request to merge or
land) **is** the merge request. Do not ask for permission to merge again, and do
not reply that you are waiting for an explicit merge request. Stop only for real
blockers: unclear scope, failing or unverifiable checks, ambiguous conflicts, or
unsafe changes. If you stop, say clearly that the change has **not** been merged
and explain why.

This skill applies only to the ogre repo (`origin` = `git@github.com:colinmarc/ogre`).
If `jj git remote list` shows a different origin, stop.

## Facts this workflow relies on

- The repo is jj-colocated. All history was created with jj and is unsigned
  (jj `signing.backend = "none"`). Use `jj` for every commit, rebase, and push.
  Do **not** use `git commit`: the global git config sets `commit.gpgsign=true`
  with an SSH security key that needs a physical touch.
- There is no CI (`.github/` does not exist), no branch protection, and no
  rulesets on `main`. The project lands changes by pushing straight to `main`
  with linear history. There are no PRs.
- Toolchain: Rust 1.100, pinned in `mise.toml`.
- Commit subjects are short, lowercase, and imperative (e.g. `icon`,
  `initial commit`). See `git log origin/main`.
- Never modify the user's main checkout at `~/dev/ogre`. Work only in the
  current workspace.

## 1. Preflight

1. Run `jj status` and `jj diff --from main@origin --to @ --stat` to see what
   will land.
2. Confirm that only the intended changes are included. If there are stray,
   generated, secret-looking, or unrelated files, or the scope is unclear, stop
   and ask. Never discard or overwrite unrelated work.
3. If nothing differs from `main@origin`, report that there is nothing to merge.
4. Check the destination settings. Policy can change, so do this every time:
   - `gh api repos/colinmarc/ogre/branches/main/protection` should return 404
     "Branch not protected".
   - `gh api repos/colinmarc/ogre/rulesets` should return `[]`.
   - `ls .github/workflows` should not exist. If it does, read the workflow
     triggers.

   If protection, rulesets, or CI workflows now exist, do not bypass them.
   Instead: push a branch with `jj bookmark create <name> -r @-` and
   `jj git push --remote origin --bookmark <name>`, open a PR with
   `gh pr create`, wait until every required check on that exact head commit
   has passed (`gh pr checks --required --watch`), and merge with
   `gh pr merge` using a method the settings allow. Then go to step 5.

## 2. Prepare commits

1. Run `jj git fetch --remote origin`.
2. Describe the change: `jj describe -r @ -m "<short lowercase imperative subject>"`.
   If the working copy holds several logical changes, use `jj split` with
   file paths (non-interactively) or keep the existing separate changes.
   Each one needs a description.
3. Rebase onto the latest main: `jj rebase -b @ -d main@origin`.
4. Run `jj new` so the working copy is empty and the change to land is `@-`.
   (Skip this if `@` is already empty and the change is `@-`.)
5. Check `jj log -r 'main@origin..@'`. It should show only the intended
   change(s) plus the empty working copy.

## 3. Conflicts (policy: resolve when the intent is clear)

If `jj log` or `jj status` shows conflicts after the rebase:

- Resolve them automatically when the intended result is clear. Edit the
  conflicted files to combine both sides, keeping upstream changes and
  unrelated work intact. Then confirm with `jj status` that no conflicts
  remain.
- If the intent is ambiguous, the resolution would drop someone's work, or the
  change looks unsafe, stop. Report the conflicting files and the
  competing changes, say that nothing was merged, and wait for the user.
- After any resolution, run all of step 4 again.

## 4. Required checks

There is no remote CI, so these local checks are the merge gate. Run them on
the exact revision being landed: the rebased, conflict-free tree, with `@`
being the empty child of the change.

```sh
cargo build    # Cargo.toml, toolchain from mise.toml
cargo test     # unit tests in src/ (#[test] / #[cfg(test)])
```

- Both must finish successfully. If a check fails, cannot run, or was not
  run on this exact revision, the merge is blocked. Do not push. Report the
  failure output and that nothing was merged. Do not edit or skip tests to
  get them passing unless the fix is clearly part of the requested change.
- For information only, and not blocking: `cargo clippy` and
  `cargo fmt --check`. Mention new warnings in the report.
- If the tree changes after the checks (for example a re-rebase), run them
  again.

## 5. Publish

1. Move main to the verified commit: `jj bookmark set main -r @-`.
   (Use `-r <change>` if the change being landed is not `@-`.)
2. Push: `jj git push --remote origin --bookmark main`.
3. If the push is rejected because `origin/main` moved, do not force it. Run
   `jj git fetch --remote origin`, go back to step 2.3 (rebase), handle
   conflicts per step 3, and run the step 4 checks again before you retry.

## 6. Verify the result

1. Get the landed commit's id: `jj log -r main --no-graph -T 'commit_id ++ "\n"'`.
2. Run `git ls-remote origin refs/heads/main` and confirm that it shows the
   same commit id.
3. Report: the landed commit id and subject, the checks that ran and their
   results, and any informational clippy or fmt notes.

If any of these steps cannot be completed, report that the change has not
been merged, and give the blocker.
