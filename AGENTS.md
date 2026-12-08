# Unmissed CLI

The `unmissed` command-line tool for an [Unmissed](https://github.com/unmissed/unmissed) server, written in Rust. It talks to the server's HTTP API and never touches its database.

## Project layout

- `src/main.rs`: the commands and their options (clap), and how each one runs.
- `src/api.rs`: calls to the server's API and the errors they turn into.
- `src/http.rs`: the HTTP client and which certificates it trusts.
- `src/auth.rs` and `src/login.rs`: the saved sign-in and the browser sign-in flow.
- `src/listen.rs` and `src/sse.rs`: `unmissed listen`, which streams new webhooks and forwards them.
- `src/webhooks.rs`, `src/sources.rs`, `src/destinations.rs`: the commands for each resource.
- `src/ids.rs`: the ID prefixes (`src_`, `dst_`, `wh_`) and the check for the wrong kind.
- `src/output.rs`: text and `--json` output.
- `src/test_server.rs`: a small HTTP and TLS server the tests run the CLI against.
- `tests/`: tests that run the built binary.
- `dist-workspace.toml`, `.github/build-setup.yml` and `.github/workflows/release.yml`: the release setup. `.github/scripts/release.sh` and `.github/workflows/tag-release.yml` cut a release in one step. See [RELEASING.md](RELEASING.md).

## Checks

Run these before you push. CI runs the same ones on every pull request, and a pull request merges only when they pass.

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

`cargo fmt` fixes the formatting. On macOS, if the build can't find the system SDK, run `export SDKROOT=$(xcrun --show-sdk-path)` first.

CI also runs `dist plan`, and builds every release target when a pull request changes `Cargo.toml`, `Cargo.lock`, the dist config, the toolchain, a workflow or an action in `.github/actions/`. It skips them when the only change is the package's version in `Cargo.toml` and `Cargo.lock`, because the release builds that version anyway. A pull request that changes only Markdown, images, `LICENSE` or GitHub's issue and pull request templates skips the work in Clippy and the tests: those jobs still start and succeed, but stop after the check. It changes no release file, so the release builds don't start. `.github/actions/changes/action.yml` lists those paths. Jobs use the runner's Rust when it's a stable release at least as new as `rust-version`, and install the latest stable otherwise.

## Releases

`.github/scripts/release.sh 0.5.2 --notes "..."`, run from a clean `main`, releases the CLI in one step. It opens a pull request that bumps only the version, with auto-merge on. Once it merges, the Tag release workflow tags it `v0.5.2` and runs the Release workflow on the tag. That workflow builds the CLI with dist for Apple silicon Macs and for Linux on x64 and arm64, publishes a GitHub release with the install script, and updates the formula in [unmissed/homebrew-tap](https://github.com/unmissed/homebrew-tap). [RELEASING.md](RELEASING.md) has the details and what to do if a step fails. Don't edit `.github/workflows/release.yml` by hand: change `dist-workspace.toml` and run `dist generate`.

## Conventions

- The CLI works against the server's API, so a change that needs the server to change too lands in the server first, then here.
- Every error says what went wrong and what to do next. A command that fails writes its error to stderr and exits with code 1.
- Every command but `listen` takes `--json`. Where a command shows what the server returned, print the server's JSON unchanged, so scripts can rely on it.
- Write plain, direct Rust. Comments explain a non-obvious why, never what the code does.
- Test behaviour through the commands, against `src/test_server.rs`, rather than with throwaway scripts.

## Commits and pull requests

- Write the commit subject as the outcome for someone using the CLI, in plain words, like "Resend every failed webhook from the last hour". Put the details in a short list in the body.
- One change per pull request. Squash-merge, so the pull request title becomes the commit on `main`.
