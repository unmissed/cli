# Releasing the CLI

The CLI is released with [dist](https://opensource.axo.dev/cargo-dist/). Pushing a tag like `v0.3.1` builds it for Apple silicon Macs and for Linux on x64 and arm64, publishes a GitHub release with the install script, and updates the formula in [unmissed/homebrew-tap](https://github.com/unmissed/homebrew-tap).

To cut a release:

1. Bump `version` in `Cargo.toml`, run `cargo check` to update `Cargo.lock`, and merge that to `main`.
2. Tag the merged commit and push the tag:

   ```sh
   git switch main && git pull
   git tag v0.3.1
   git push origin v0.3.1
   ```

3. Watch the Release workflow in Actions. When it's green, the release and the formula are live.

The tag must match the version in `Cargo.toml`, or the release fails before it builds anything.

A version with a suffix, like `v0.3.1-beta.1`, is published as a prerelease and skips Homebrew.

Wait for one release to finish before you tag the next, so an older run can't overwrite a newer formula.

The install script is downloaded from the release marked latest, so that must always be the newest CLI release.

## If the Homebrew job fails

The release is still published, so don't re-release. Publish the formula by hand: download `unmissed.rb` from the release (`gh release download v0.3.1 -R unmissed/cli -p unmissed.rb`), copy it to `Formula/unmissed.rb` in a clone of [unmissed/homebrew-tap](https://github.com/unmissed/homebrew-tap), commit it as `unmissed 0.3.1` and push.

## Changing the release setup

The settings live in `dist-workspace.toml`. The workflow in `.github/workflows/release.yml` is generated from them, so don't edit it by hand. After changing the settings, regenerate it with the dist version named in `cargo-dist-version`:

```sh
dist generate
```

Pull requests run `dist plan`, which fails if the workflow no longer matches the settings.

The Homebrew job pushes to the tap with the `HOMEBREW_TAP_TOKEN` secret, a fine-grained token with Contents read and write on `unmissed/homebrew-tap` only.
