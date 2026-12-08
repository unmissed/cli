# Releasing the CLI

The CLI is released with [dist](https://opensource.axo.dev/cargo-dist/), for Apple silicon Macs and for Linux on x64 and arm64. A release publishes a GitHub release with the install script and updates the formula in [unmissed/homebrew-tap](https://github.com/unmissed/homebrew-tap).

## Cut a release

Run the Publish workflow with the new version, without the `v`:

```sh
gh workflow run publish.yml -R unmissed/cli -f version=0.5.2
```

That's the only step. Publish:

1. Checks the version: it must be semver (like `0.5.2` or `0.6.0-beta.1`), newer than the version in `Cargo.toml` on `main`, and its tag, release and `release/v0.5.2` branch must not exist. A bad version fails here, before anything is pushed.
2. Plans the release with `dist plan`, so a release that wouldn't include every target, the install script and the formula fails here too.
3. Opens a pull request, "Release 0.5.2", that changes only the version in `Cargo.toml` and `Cargo.lock`, and runs CI on it. CI skips the release build for a change that touches only the version, so the targets aren't built twice.
4. Squash-merges the pull request once "All checks" passes, and tags the merged commit `v0.5.2`.
5. Runs the Release workflow on the tag, which builds every target once, publishes the GitHub release and updates the Homebrew formula.

The run succeeds only when the release is published. Its summary links the pull request, the CI run and the Release run. Follow it with `gh run watch -R unmissed/cli`.

To check a version without changing anything, add `-f dry-run=true`. That runs steps 1 and 2 and stops. A pull request that changes Publish or `.github/scripts/` runs the same dry run with the next patch version.

A version with a suffix, like `0.6.0-beta.1`, is published as a prerelease and skips Homebrew.

Publish runs one release at a time. If you start another while one is running, it waits. Don't start more than one at once: GitHub keeps only the newest waiting run and cancels the rest.

The install script is downloaded from the release marked latest, so that must always be the newest CLI release.

The release notes are dist's default: how to install. To add notes, edit the release on GitHub once it's published.

## If Publish fails

Go by what GitHub shows, not only by the step that failed: a run that was cancelled or lost its runner can stop after GitHub has already merged, tagged or started the release. Check, in this order:

```sh
gh pr view release/v0.5.2 -R unmissed/cli --json state,mergeCommit
git ls-remote origin refs/tags/v0.5.2
gh run list -R unmissed/cli --workflow release.yml --limit 5
```

**The pull request isn't merged**: nothing was released. Publish closes its pull request and deletes the `release/v0.5.2` branch when it fails. If it didn't, close the "Release 0.5.2" pull request and delete its branch. Fix what failed and run Publish again with the same version.

**The pull request is merged but there's no `v0.5.2` tag**: `main` already says 0.5.2, so don't run Publish again. If the run says another change reached `main` just before the merge, the merged commit isn't the one CI checked. Wait for CI on `main` to pass for that commit before tagging it. Then tag the commit the pull request merged as, and start the release:

```sh
git fetch origin
git tag v0.5.2 <merged commit>
git push origin v0.5.2
gh workflow run release.yml -R unmissed/cli --ref v0.5.2 -f tag=v0.5.2
```

Pushing a tag doesn't start the release by itself.

**The tag exists but the release isn't published**: the version is merged and tagged. The step's output links the Release run. Rerun its failed jobs with `gh run rerun <run id> --failed -R unmissed/cli`. If the Release workflow never started, start it as above, with `gh workflow run release.yml`. If the release was published but its files are incomplete, delete the release (not the tag) with `gh release delete v0.5.2 -R unmissed/cli`, then rerun.

**The Homebrew job failed**: the release is still published, so don't re-release. Publish the formula by hand: download `unmissed.rb` from the release (`gh release download v0.5.2 -R unmissed/cli -p unmissed.rb`), copy it to `Formula/unmissed.rb` in a clone of [unmissed/homebrew-tap](https://github.com/unmissed/homebrew-tap), commit it as `unmissed 0.5.2` and push.

Never rerun the Homebrew job of an older release, or publish its formula by hand, after a newer release is out. The job overwrites the formula without checking its version, so the tap would go back to the older CLI. Check `Formula/unmissed.rb` in the tap first.

## What Publish can do

Anyone with write access to this repository can run it, only on `main`. It uses the workflow's own token, with:

- `contents: write`, to push its `release/v<version>` branch and the `v<version>` tag, and to merge its pull request;
- `pull-requests: write`, to open, merge or close that pull request;
- `actions: write`, to start CI on that branch and the Release workflow on the tag.

It doesn't push to `main`. Its version bump goes through a pull request, "All checks" and a squash merge like any other change, so `main`'s protection is unchanged. It relies on the organization and repository setting "Allow GitHub Actions to create and approve pull requests". `main` needs no approvals, so approving gives the workflow nothing extra.

The Homebrew job in the Release workflow pushes to the tap with the `HOMEBREW_TAP_TOKEN` secret, a fine-grained token with Contents read and write on `unmissed/homebrew-tap` only. Publish doesn't use it.

## Changing the release setup

The settings live in `dist-workspace.toml`. The workflow in `.github/workflows/release.yml` is generated from them, so don't edit it by hand. After changing the settings, regenerate it with the dist version named in `cargo-dist-version`:

```sh
dist generate
```

Pull requests run `dist plan`, which fails if the workflow no longer matches the settings.

`dispatch-releases = true` makes the Release workflow run only when started with a tag, as Publish does, rather than on a pushed tag. That's because a tag pushed with a workflow's own token doesn't start other workflows.

Publish is `.github/workflows/publish.yml`. It checks and bumps the version with `.github/scripts/bump-version.sh`. CI's `.github/scripts/version-only.sh` tells a version-only change from any other.
