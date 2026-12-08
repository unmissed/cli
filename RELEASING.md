# Releasing the CLI

The CLI is released with [dist](https://opensource.axo.dev/cargo-dist/), for Apple silicon Macs and for Linux on x64 and arm64. A release publishes a GitHub release with the install script and updates the formula in [unmissed/homebrew-tap](https://github.com/unmissed/homebrew-tap).

## Cut a release

From a clean, up-to-date `main` of this repository, with Rust installed and `gh` signed in as someone with write access:

```sh
.github/scripts/release.sh 0.5.2 --notes "What changed, for people using the CLI."
```

That's the only step. `--notes` is optional: the notes go above the install instructions on the GitHub release, as you wrote them. Without it the release has dist's install instructions only.

1. The script checks the version. It must be semver (like `0.5.2` or `0.6.0-beta.1`, without the `v`), newer than the version in `Cargo.toml`, and its tag, release and `release/v0.5.2` branch must not exist. It also checks that you're on `main` with no changes and level with `origin/main`. Anything wrong stops it before it pushes.
2. It pushes a `release/v0.5.2` branch that changes only the version in `Cargo.toml` and `Cargo.lock`, opens the "Release 0.5.2" pull request with your notes, and turns on auto-merge for that exact commit. Your local `main` doesn't change.
3. CI runs on the pull request like on any other. It skips the release build, because only the version changed. When "All checks" passes, the pull request squash-merges.
4. The Tag release workflow sees the version change land on `main`. It tags the merged commit `v0.5.2` and runs the Release workflow on the tag, which builds every target once, publishes the GitHub release and updates the Homebrew formula. Then it adds your notes to the release.

Follow it with `gh run list -R unmissed/cli --workflow tag-release.yml`. The Tag release run succeeds only when the release is published.

To check a version without pushing anything, add `--dry-run`. It runs every check and the version bump locally, and `dist plan` too if you have dist installed, then puts you back on `main`.

A version with a suffix, like `0.6.0-beta.1`, is published as a prerelease and skips Homebrew.

Tag release handles one release at a time, in the order they merged, so an older release can't overwrite a newer formula. A version-only change to a version that isn't newer than the one before fails there and isn't released.

The install script is downloaded from the release marked latest, so that must always be the newest CLI release.

## If a release fails

Go by what GitHub shows, not only by which step failed. A run that was cancelled can stop after GitHub has already merged, tagged or published. Check, in this order:

```sh
gh pr view release/v0.5.2 -R unmissed/cli --json state,mergeCommit
git ls-remote origin refs/tags/v0.5.2
gh run list -R unmissed/cli --workflow tag-release.yml --limit 3
gh run list -R unmissed/cli --workflow release.yml --limit 3
```

**The script stopped before it pushed**: nothing changed. Fix what it says and run it again.

**The pull request is open but CI failed**: fix the cause on `main` first. Then close the "Release 0.5.2" pull request with `gh pr close release/v0.5.2 -R unmissed/cli --delete-branch`, and run the script again.

**The script stopped after pushing the branch**: if opening the pull request or turning on auto-merge failed, the script deletes the branch or closes the pull request itself, and says if it couldn't. Then close the pull request as above, or, if there's no pull request, delete the branch with `git push origin --delete release/v0.5.2`, and run it again.

**The pull request merged but there's no `v0.5.2` tag**: `main` already says 0.5.2, so don't run the script again. Rerun the failed Tag release run with `gh run rerun <run id> --failed -R unmissed/cli`. It tags and releases a merged version bump whose tag doesn't exist yet.

**The tag exists but the release isn't published**: first look for a draft. A run stopped while it uploaded the files can leave a draft release, and a new run can't publish over it. If `gh release list -R unmissed/cli` shows a draft for v0.5.2, delete the draft (not the tag) with `gh release delete v0.5.2 -R unmissed/cli`, then start a new run on the tag as below. With no draft, open the Release run that Tag release linked, and rerun its failed jobs with `gh run rerun <run id> --failed -R unmissed/cli`. If no Release run started, start one on the tag:

```sh
gh workflow run release.yml -R unmissed/cli --ref v0.5.2 -f tag=v0.5.2
```

If the release was published but its files are incomplete, delete the release (not the tag) with `gh release delete v0.5.2 -R unmissed/cli`, then rerun. To add the notes afterwards, edit the release on GitHub.

**The Homebrew job failed**: the release is still published, so don't re-release. Publish the formula by hand: download `unmissed.rb` from the release (`gh release download v0.5.2 -R unmissed/cli -p unmissed.rb`), copy it to `Formula/unmissed.rb` in a clone of [unmissed/homebrew-tap](https://github.com/unmissed/homebrew-tap), commit it as `unmissed 0.5.2` and push.

Never rerun the Homebrew job of an older release, or publish its formula by hand, after a newer release is out. The job overwrites the formula without checking its version, so the tap would go back to the older CLI. Check `Formula/unmissed.rb` in the tap first.

## What runs where

- `release.sh` runs with your own `gh` sign-in. It pushes only its `release/v<version>` branch, and opens and auto-merges only its pull request. `main` keeps its protection: the bump merges through a pull request and "All checks" like any other change.
- Tag release (`.github/workflows/tag-release.yml`) runs on pushes to `main` that change `Cargo.toml`. It does nothing unless the pushed commit changes only the package's version, to a newer one whose tag doesn't exist yet. Its token can push tags, run the Release workflow and edit releases (`contents: write`, `actions: write`). It can read pull requests to get the notes, but can't open or change them.
- The Release workflow (`.github/workflows/release.yml`) runs when it's started with a tag. A tag pushed with a workflow's own token doesn't start workflows, which is why Tag release starts it. Its build jobs first run `.github/scripts/release-guard.sh`. That fails, before anything is built, unless the run started on the tag itself, the tag points at the commit being built, and that commit is on `main`. A failed build job keeps the release from being published. So a run started by hand on a branch, with a made-up tag or as a dry run builds and publishes nothing.
- The Homebrew job in the Release workflow pushes to the tap with the `HOMEBREW_TAP_TOKEN` secret, a fine-grained token with Contents read and write on `unmissed/homebrew-tap` only. Nothing else uses it.

## Changing the release setup

The settings live in `dist-workspace.toml`. The workflow in `.github/workflows/release.yml` is generated from them, so don't edit it by hand. After changing the settings, regenerate it with the dist version named in `cargo-dist-version`:

```sh
dist generate
```

Pull requests run `dist plan`, which fails if the workflow no longer matches the settings.

`.github/build-setup.yml` holds the steps dist adds to each build job: the release guard, then the Rust update. CI's release build repeats the Rust step but not the guard. The scripts in `.github/scripts/` check and bump the version (`bump-version.sh`), tell a version-only change from any other (`version-only.sh`, which CI uses too), spot a release commit on `main` (`release-commit.sh`), and compare versions (`semver.sh`).
