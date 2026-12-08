#!/usr/bin/env bash
# Usage: version-only.sh <base> <head>
# Succeeds when Cargo.toml and Cargo.lock differ between the two commits in nothing but the package's version,
# so a version bump can skip the release build in CI: the Publish workflow builds the release from it anyway.
# Fails on any other difference, or when it can't read a file.
set -euo pipefail

base=$1
head=$2

package=$(git show "$head:Cargo.toml" | sed -n '/^\[package\]/,/^\[/ s/^name *= *"\([^"]*\)".*$/\1/p')
[[ -n $package ]]

# Replaces the version line of [package] in Cargo.toml.
manifest_without_version() {
    git show "$1:Cargo.toml" | awk '
        /^\[/ { section = $0 }
        section == "[package]" && /^version *=/ { print "version = <version>"; next }
        { print }
    '
}

# Replaces the version line of the package's own entry in Cargo.lock.
lock_without_version() {
    git show "$1:Cargo.lock" | awk -v name="name = \"$package\"" '
        /^\[\[package\]\]$/ { own = 0 }
        $0 == name { own = 1 }
        own && /^version = / { print "version = <version>"; own = 0; next }
        { print }
    '
}

base_manifest=$(manifest_without_version "$base")
head_manifest=$(manifest_without_version "$head")
base_lock=$(lock_without_version "$base")
head_lock=$(lock_without_version "$head")

[[ $base_manifest == "$head_manifest" && $base_lock == "$head_lock" ]]
