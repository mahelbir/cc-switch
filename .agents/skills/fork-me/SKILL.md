---
name: fork-me
description: Maintains this personal fork of farion1231/cc-switch. Use before adding or changing a feature here, when taking a new upstream release or resolving its conflicts, when building or installing the app, when sending a change upstream as a PR, when watching or answering an upstream PR or issue, and when finishing work here or asked what is left to push, send or delete.
---

# Fork

The fork is a **patch stack**: a short list of commits on top of an upstream release tag. Upstream publishes almost
daily, so every line changed in an upstream file is a future conflict. Keep the stack thin.

- `main` mirrors upstream. Only `fork/run.sh sync` moves it.
- `fork-me` holds the stack. `git log --oneline "$(git describe --tags --abbrev=0 --match 'v[0-9]*')"..fork-me` lists it.
- `fork/` holds the fork's own tooling. `fork/tauri.conf.json` is merged over upstream's config at build time; a
  build setting goes there.
- `.cargo/config.toml` works around rust-lang/rust#157750: on macOS 27, Rust older than 1.98 strips proc-macro libraries
  into files that macOS refuses to load, and the build stops with `can't find crate`. Delete the file once
  `rust-toolchain.toml` names 1.98 or later.

`origin/fork-me` is the backup of the stack. Branches on `origin` use prefixes so kept work never mixes with temporary
PR branches:

- `feat/...`, `fix/...`: open upstream PR branches; delete on `origin` and locally once merged.
- `own/...`: standalone branches for own use that never go upstream; name them `own/...` from the start.
- `archive/...`: closed or declined PR branches kept for reference; move from `feat/...` or `fix/...` when the PR
  closes (or delete if `fork-me` already holds the commits and no standalone copy is needed).
- `own/...` and `archive/...` live on `origin` alone; delete the local branch once pushed.

The fork is public.
Pushing `fork-me` and cleaning up after it have the user's **standing yes**, within the limits under
[Finish a piece of work](#finish-a-piece-of-work). Everything else that leaves this machine waits for a yes to a question
that names what goes out: a PR branch, a PR, an issue, a comment, an image upload.

Some commits are for **own use**: they stay in the stack for good, move onto every release and are never offered as a PR.

- `feat(claude): restore the max effort toggle with a warning`
- `feat(settings): keep separate settings for each provider`: upstream declined it in farion1231/cc-switch#11007

## Add or change a feature

1. Before the first edit, run `git fetch --tags upstream main`. When a newer release is out, take it first (next section).
   Then read `git log <base tag>..upstream/main -- <files the change will touch>` and the open PRs on those files, and
   fit the design to what they change.
2. Work on `fork-me`. Put new code in new files and reach it from upstream files through the smallest hook that works.
3. Store new persistent state in its own file under the app config directory (`get_app_config_dir()`). `SCHEMA_VERSION`
   and the tables belong to upstream: it takes the next version number every week or so, and a database that already
   used that number skips upstream's migration.
4. Word new UI text with the terms and keys each locale file already uses for the same thing (English says "tick" for
   choosing an app), and leave upstream's own lines as they are.
5. While the user is still trying the feature, run the tests that cover the change plus the type check: a full run takes
   minutes and the user waits for it. The full suites run once, before the PR.
   - Run Rust tests as `CC_SWITCH_TEST_HOME="$(mktemp -d)" cargo test`; without it they write to the real `~/.cc-switch`.
   - Run frontend tests on the Node major in `.node-version`: on Node 26, tests that need `localStorage` fail on
     untouched upstream too.
   - `custom_npm_prefix_updates_in_place_without_sibling_npm` and
     `pnpm_only_claude_upgrades_via_pnpm_not_claude_update_or_npm` can fail in a full run, because this machine has
     several npm installs; rerun the failed one alone.
6. Commit the feature as one Conventional Commit in English that holds nothing fork-specific, so it can go upstream
   unchanged. Link its issue in the PR body only: in a commit message, `#123` notifies that issue again on every rebased
   push. Fold a later fix into it with `git commit --fixup <sha>` and
   `git rebase --autosquash "$(git describe --tags --abbrev=0 --match 'v[0-9]*')"`.

Done when the checks pass, the stack shows one commit per feature, and the work is [finished](#finish-a-piece-of-work).

## Take an upstream release

1. Run `fork/run.sh update` in the background: it rebases the stack onto the latest published release, then builds.
2. On a conflict, read what upstream changed and why before editing. When upstream now covers the feature, drop ours
   with `git rebase --skip`. Otherwise re-fit our hook to the new code, `git add`, `git rebase --continue`, then
   `fork/run.sh build`. `rerere` replays earlier resolutions: check a replayed file before you stage it.
3. Compare the stack before and after with `git range-diff '<old tag>..fork-me@{1}' <new tag>..fork-me`.

Done when the build succeeds, range-diff accounts for every commit (kept, re-fitted or dropped on purpose), the user knows
which, and the work is [finished](#finish-a-piece-of-work).

## Settings isolation

A per-app switch, off by default, gives each provider its own copy of the user's settings
(`services/provider/settings_isolation.rs`, `live/isolation.rs`). The compiler misses two gaps after an upstream release,
so check them by hand:

- An app that gained an editor view (`editorView` in `appSpecs.ts`) needs an entry in `isolated_files`, `strip_patches`
  and `ISOLATION_APPS`.
- A new path that changes the current provider goes through `AppWrite::run`. A bare `commit_target` leaves the previous
  provider's settings in the client file.

Its UI text sits in `SettingsIsolationSwitch.tsx`, in English and Turkish only, which is enough for own use. Upstream plans
its own way to the same goal in farion1231/cc-switch#10475: when a release brings it, ask the user whether ours can go.

## Install

`~/.cc-switch-backups/` is the one place for install backups. Each install adds a folder there, named by time and the
old app's version, with the old app, `data/` (a copy of `~/.cc-switch`) and `prompts/` (the live prompt files, by their
path under the home folder).

1. Ask the user first: `fork/run.sh install` quits the running CC Switch, which cuts any session routed through it.
2. Run it. It makes the backup, installs the new build and lists every backup with its size.
3. Give the user the exact clicks that exercise the new feature, and check the result in
   `~/.cc-switch/logs/cc-switch.log`.
4. Once the user says it works, offer to clean up: name each older backup and `src-tauri/target/debug`, with sizes. After
   their yes, list the backups again, because other sessions install too, then run `fork/run.sh prune`. It keeps the
   newest backup and deletes the older ones and the test build, which grows past 30 GB; the next test run rebuilds it.
   Try a change to `prune` itself with `HOME` set to a temporary folder: a plain run deletes real backups.

Done when the user has tried the feature, the log agrees, and they have answered the backup question.

To roll back, quit the app and put the app and `data/` of the same backup back together: an older app refuses a database
that a newer one migrated.

The app still announces upstream releases, but its update button fails on purpose: the updater key in
`fork/tauri.conf.json` is invalid, so an official build cannot replace this one.

## Send a feature upstream

Start once the user has tried the feature in the installed app. Send the smallest version that solves the problem:
maintainers closed a 2.9k-line PR over its maintenance cost.

A feature that splits into parts gets one commit per part in the stack and one PR per part. Upstream merges stacked PRs,
so prepare the next part as soon as the one before it is open, rather than after its merge. Build its branch on the head
of the open PR, run the checklist on the result of merging that branch into `upstream/main`, and start the Summary with
the line upstream uses:

```markdown
> **Stacked on #N.** Until it merges, the diff below also shows its commits. The change here is the last <n> commits only: **+a / −b in c files** ([compare](https://github.com/mahelbir/cc-switch/compare/<branch of #N>...<this branch>)).
```

Upstream squashes, so once #N is merged, its commits in the stacked PR conflict. Take them out with
`git rebase --onto upstream/main <head of #N> <this branch>`, run the checks, and ask for the force-push.

1. Open the issue first, through the `report-me` skill; upstream wants it before the PR.
2. Build the branch in a temporary worktree, so this checkout stays on `fork-me`: `git fetch upstream main`,
   `git worktree add -b fix/<name> <temp dir> upstream/main`, then `git cherry-pick <sha>` there.
3. Pass the whole "PR Checklist" in `CONTRIBUTING.md` in the worktree, all eight locale files included. It borrows from
   this checkout: symlink `node_modules`, point `CARGO_TARGET_DIR` at `src-tauri/target`, create `dist`, and run
   `git restore --source fork-me --worktree .cargo`. Remove all of these before the push.
4. Fill `.github/pull_request_template.md`. Every number in it comes from a log or a query, not from memory.
5. Host screenshots with `node ~/.agents/kit/upload/imgbb.mjs --rewrite <body file>` after the user's yes:
   `gh pr create --attach` needs write access to the upstream repo.
6. Show the user the final text. After their yes, push the branch to `origin` and run
   `gh pr create --repo farion1231/cc-switch --base main --head mahelbir:<branch>`. Then remove the worktree.

**Human Note.** Issues and PRs both have this field, and upstream bans AI text in it. The user writes it, in any language;
you fix spelling only. When they are stuck or ask you to write it, ask what they were doing, what happened and what they
want, and quote what they already said in chat.

**After opening.** Offer the watch once, as the user sometimes wants it off. After a yes, run
`timeout 604800 fork/run.sh watch` in the background. It covers every upstream PR and issue the
user opened or commented on, and exits when one of them changes: a comment, a review, the state, title or labels, a
conflict, CI that starts, fails or finishes. CI on a PR starts only after a maintainer approves the run. `gh event listen`
wakes it at once for an open PR; issues and the start of CI have no event, so it also looks every five minutes. On each
exit, read the thread it names in full, tell the user what it says and what you suggest, then start the watch again. The
last look is kept in `.git/fork-watch`, so a change between two runs still shows.

A review fix goes into the PR branch as a new commit, so the reviewer reads only what changed: upstream squashes a PR
into one commit when it merges. On `fork-me`, fold the same fix into the feature's commit.

The feature stays in the stack until a release contains it. The next `sync` drops an identical commit by itself; for one
that upstream merged with edits, take upstream's version and skip ours.

## Finish a piece of work

The user should never have to wonder whether something was deleted before it was pushed, or ask what is still open. So
close every piece of work here with these steps, in this order, without being asked.

1. **Push `fork-me`** once its commits are made and their checks pass.
   - Run `git fetch origin` first. `git log fork-me..origin/fork-me` lists what only GitHub has, and
     `git range-diff <tag>..origin/fork-me <tag>..fork-me` must show each of those commits in our stack, unchanged or
     changed on purpose. Another session may have pushed: when a commit has no match, stop and ask.
   - Read the diff that goes out for keys, private paths and names, because the fork is public.
   - Push with `git push --force-with-lease=fork-me:<hash of origin/fork-me> origin fork-me`, because the stack is rebased,
     and check that `git ls-remote origin fork-me` gives our hash.
2. **Clean up** after that push, never before it. Delete the worktree and the local branch of finished work when all of this
   holds:
   - each of its changes is in `origin/fork-me`, or in its PR branch on `origin`. A rebased copy has another hash, so
     compare `git show <sha> | git patch-id --stable`;
   - `git status --short --ignored` in the worktree shows only what a build or an install brings back;
   - no other session works in it.

   Anything less certain goes into a question, and so do branches on GitHub and install backups. A branch with an open PR
   stays until the PR is merged or closed; `own/...` and `archive/...` branches on `origin` stay, while their local copies
   are deleted once pushed.
3. **Say how things stand** in the last message, looked up rather than recalled, leaving out what is empty: what was pushed
   and deleted, one line each; every open upstream PR with its state and whose move it is
   (`gh pr list -R farion1231/cc-switch --author mahelbir`); a newer upstream release than the one the stack is on; the
   next step. When the user has already chosen that step, do every part of it that needs no yes first, so that one yes
   sends it all. Whether a feature goes upstream is their choice: ask it as a plain question and prepare nothing for it
   yet, because a branch made in advance is one more leftover.
