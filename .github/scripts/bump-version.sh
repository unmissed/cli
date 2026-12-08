#!/usr/bin/env bash
# Usage: bump-version.sh <version>
# Checks that <version> can be released from the commit checked out, then commits "Release <version>",
# which changes only the package's version in Cargo.toml and Cargo.lock. Pushes nothing.
# Fails, changing nothing, when the version isn't semver, isn't newer than Cargo.toml's,
# or its tag or release branch already exists on origin.
set -euo pipefail

fail() {
    echo "::error::$1" >&2
    exit 1
}

version=${1-}
[[ -n $version ]] || fail "Give the version to release, like 0.5.2."
[[ $version != v* ]] || fail "Give the version without the v: ${version#v}, not $version."

number='(0|[1-9][0-9]*)'
identifier='(0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)'
semver="^$number\.$number\.$number(-$identifier(\.$identifier)*)?$"
[[ $version =~ $semver ]] ||
    fail "$version isn't a version like 0.5.2 or 0.6.0-beta.1. Use MAJOR.MINOR.PATCH, optionally with a prerelease suffix and no build metadata."

[[ -z $(git status --porcelain) ]] || fail "The checkout has uncommitted changes. Run this from a clean checkout of main."

current=$(sed -n '/^\[package\]/,/^\[/ s/^version *= *"\([^"]*\)".*$/\1/p' Cargo.toml)
[[ -n $current ]] || fail "Couldn't read the version from Cargo.toml."

# shellcheck source=.github/scripts/semver.sh
source "$(dirname "$0")/semver.sh"
(($(compare_versions "$version" "$current") > 0)) ||
    fail "$version isn't newer than $current, the version in Cargo.toml. Give a higher version."

tag=v$version
branch=release/$tag
remote=$(git ls-remote origin "refs/tags/$tag" "refs/heads/$branch") ||
    fail "Couldn't read the tags and branches on origin. Check the network and try again."
if grep -q "refs/tags/$tag$" <<<"$remote"; then
    fail "The tag $tag already exists, so $version has been released. Give a higher version."
fi
if grep -q "refs/heads/$branch$" <<<"$remote"; then
    fail "The branch $branch already exists, so a release of $version started already. If it failed before merging, delete the branch and its pull request, then try again."
fi

manifest=$(mktemp)
awk -v version="$version" '
    /^\[/ { section = $0 }
    section == "[package]" && /^version *=/ { print "version = \"" version "\""; next }
    { print }
' Cargo.toml > "$manifest"
cat "$manifest" > Cargo.toml
rm -f "$manifest"

# Updates only the CLI's own entry in Cargo.lock, so no dependency changes.
cargo update --workspace --quiet

git add Cargo.toml Cargo.lock
git commit --quiet -m "Release $version"

script_dir=$(dirname "$0")
bash "$script_dir/version-only.sh" HEAD^ HEAD ||
    fail "Bumping the version changed more than the version in Cargo.toml and Cargo.lock. Check the commit."
changed=$(git diff --name-only HEAD^ HEAD | sort | tr '\n' ' ')
[[ $changed == "Cargo.lock Cargo.toml " ]] ||
    fail "Bumping the version changed $changed, not just Cargo.toml and Cargo.lock."

echo "Committed Release $version ($current to $version) as $(git rev-parse HEAD)."
