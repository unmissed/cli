# Contributing

Thanks for wanting to help. Pull requests are welcome.

The CLI is very early, so commands and options change fast. A few habits keep your work from going to waste.

## Before you open a pull request

- **Small fixes**, like a typo or an obvious bug: open the pull request straight away.
- **Anything bigger**, like a new command or a change in behaviour: [open an issue](https://github.com/unmissed/cli/issues/new/choose) first, so we can agree on the approach before you write the code.
- **Keep it small and focused.** One change per pull request. Small pull requests get reviewed sooner.
- **Run the checks** before you push. `cargo fmt` fixes the formatting. CI runs the same checks, and a pull request merges only when they pass:

  ```sh
  cargo fmt --check
  cargo clippy --all-targets -- -D warnings
  cargo test
  ```

The CLI talks to an [Unmissed](https://github.com/unmissed/unmissed) server. If your change needs the server to change too, that goes to the server first.

You don't need to sign a CLA. By contributing, you agree your work is released under the [MIT licence](LICENSE).

Maintainers cutting a release: see [RELEASING.md](RELEASING.md).

## Other ways to help

- **Report a bug.** [Open a bug report](https://github.com/unmissed/cli/issues/new?template=bug_report.yml) with the steps that cause it.
- **Ask for something.** [Open a feature request](https://github.com/unmissed/cli/issues/new?template=feature_request.yml).
- **Something wrong on the server or in the dashboard?** Report it in [unmissed/unmissed](https://github.com/unmissed/unmissed/issues/new/choose).

Found a security problem? Don't open an issue or a pull request. Follow [SECURITY.md](SECURITY.md) instead.
