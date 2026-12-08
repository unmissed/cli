# Unmissed CLI

The Unmissed CLI brings your webhook inbox to the terminal. Send the webhooks a source receives to the app on your machine, find the ones that failed and resend them, and set up sources and destinations, without opening the browser.

It works with an [Unmissed](https://github.com/unmissed/unmissed) server, the one you or your team already run. The full guide is in the [CLI docs](https://unmissed.dev/docs/cli).

## Install

On a Mac with Apple silicon, or on Linux (x64 or arm64):

```sh
brew install unmissed/tap/unmissed
```

Or with the install script:

```sh
curl -fsSL https://github.com/unmissed/cli/releases/latest/download/unmissed-cli-installer.sh | sh
```

The script puts `unmissed` in `~/.local/bin`. Builds for each release are also on the [releases page](https://github.com/unmissed/cli/releases). The Linux builds are static, so they run on any Linux.

On an Intel Mac, build it from source with [Rust](https://rustup.rs) instead:

```sh
cargo install --locked --git https://github.com/unmissed/cli
```

The CLI needs an up-to-date Unmissed server. If a command doesn't work, [update Unmissed on your server](https://unmissed.dev/docs/upgrade) first.

## Sign in

```sh
unmissed login https://hooks.example.com
```

Your browser opens on your Unmissed server. Pick full access or read-only and you're signed in. Viewers get read-only. The CLI keeps the sign-in fresh by itself, so you only sign in again if you sign out or go 90 days without using it.

```sh
unmissed whoami   # the server, who you are and what you can do
unmissed logout   # sign out and disconnect the CLI from your server
```

The sign-in is saved in `~/.config/unmissed/credentials.json`, which only you can read. Set `UNMISSED_CONFIG_DIR` to keep it somewhere else.

### Scripts and CI

Create a token on the CLI page of your Unmissed server instead, and set it with the server's address:

```sh
export UNMISSED_URL=https://hooks.example.com
export UNMISSED_TOKEN=unm_...
```

A token wins over a sign-in, so unset `UNMISSED_TOKEN` to use your sign-in again. It always needs `UNMISSED_URL` (or `--server`), so it only goes to the server you name. Revoke it on the CLI page to stop it working.

### Your own certificate authority

The CLI trusts the same certificates your system does. If your server's certificate comes from your own certificate authority, like a company's or a homelab's, add that to your system's trusted certificates:

- macOS: open it in Keychain Access and set it to Always Trust, or run `sudo security add-trusted-cert -d -r trustRoot -k /Library/Keychains/System.keychain ca.pem`.
- Debian, Ubuntu and Alpine: copy it to `/usr/local/share/ca-certificates/ca.crt` and run `sudo update-ca-certificates`.
- Fedora and RHEL: copy it to `/etc/pki/ca-trust/source/anchors/` and run `sudo update-ca-trust`.

To trust the certificates in a file instead of the system's, set `SSL_CERT_FILE` to it. The public certificate authorities are always trusted.

## Send webhooks to your app

```sh
unmissed listen Stripe --forward http://localhost:3000/webhooks
```

New webhooks from Stripe go to your app as they arrive, with the body exactly as sent and the sender's headers, so signature checks still pass. Rejected webhooks and duplicates are skipped. Viewers and read-only sign-ins can't listen.

Unmissed never shares a Supabase source's secret, so its webhooks come with `hidden` in the secret header. Give `listen` your Supabase webhook secret and it puts the secret back before your app sees the webhook:

```sh
unmissed listen Orders --forward http://localhost:3000/webhooks --secret "$SUPABASE_WEBHOOK_SECRET"
```

To keep the secret out of your shell history, set `UNMISSED_SECRET` instead. Other sources don't need it.

## Find and resend webhooks

```sh
unmissed webhooks list --status failed --since 1h
unmissed webhooks list --source Stripe -q cus_123
unmissed webhooks show wh_01m8tg8fsmeegv9dm2v41zzgs0     # add --full for the whole body
unmissed webhooks failures                              # what's failing, grouped by destination and response
unmissed webhooks resend wh_01m8tg8fsmeegv9dm2v41zzgs0
unmissed webhooks resend --status failed --since 1h
```

Resending many first counts what matches and asks before it sends. Add `--dry-run` to only count, or `--yes` to skip the question. The count stops at 100,000, so past that it means 100,000 or more. It keeps going past the server's 1,000-a-request cap until every match is resent. If it stops partway, it says how many it resent and prints the command that resends the rest from where it stopped, rather than from the start again. The batch it stopped on may have gone too.

Every ID starts with what it's for: `src_` for a source, `dst_` for a destination and `wh_` for a webhook. Pass the wrong kind and the CLI says which kind it got before sending anything.

## Set up sources and destinations

```sh
unmissed sources                    # list them
unmissed sources create Stripe --forward-url https://app.example.com/webhooks --signature-scheme stripe --signing-secret -
unmissed sources show Stripe
unmissed sources update Stripe --retention-days 30
unmissed destinations create https://app.example.com/billing
unmissed sources connect Stripe dst_01m8qtdxn8fej9xaw69mkc37sz --filter-field type --filter-values "invoice.*"
unmissed sources filter Stripe dst_01m8qtdxn8fej9xaw69mkc37sz --every
unmissed sources disconnect Stripe dst_01m8qtdxn8fej9xaw69mkc37sz
unmissed destinations list
```

`--signing-secret -` reads the secret from stdin, so it stays out of your shell history. Only admins can change sources and destinations.

## For scripts and agents

Add `--json` to any command but `listen` for JSON instead of text. Where a command shows what the server returned, the JSON is the server's, unchanged. With `--json`, commands that would ask first need `--yes`. When a command fails, the error goes to stderr with a plain reason and what to do next, and the exit code is 1. A mistyped command or option exits with 2.

Run `unmissed --help`, or `--help` after any command, for every option.

## Contributing

Pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md), and report security problems as [SECURITY.md](SECURITY.md) says.

## Licence

[MIT](LICENSE).
