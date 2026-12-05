# unmissed

The Unmissed CLI sends every webhook a source receives to the app on your machine, so you can debug with real traffic.

## Install

On macOS or Linux:

```sh
brew install unmissed/tap/unmissed
```

Or with the install script:

```sh
curl -fsSL https://github.com/unmissed/unmissed/releases/latest/download/unmissed-cli-installer.sh | sh
```

Builds for each release are also on the [releases page](https://github.com/unmissed/unmissed/releases).

## Use it

Create a token on the CLI page of your Unmissed server. Viewers can't use the CLI. Ask an admin to make you a member. Then:

```sh
export UNMISSED_URL=https://hooks.example.com
export UNMISSED_TOKEN=unm_...

unmissed sources
unmissed listen "My source" --forward http://localhost:3000/webhooks
```

Run `unmissed --help` for every option.

## Licence

[MIT](LICENSE).
