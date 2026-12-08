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

# Compares two numeric identifiers of any length. Semver forbids leading zeros, so the longer one is bigger.
compare_numbers() {
    if ((${#1} != ${#2})); then
        ((${#1} > ${#2})) && echo 1 || echo -1
    elif [[ $1 == "$2" ]]; then
        echo 0
    else
        [[ $1 > $2 ]] && echo 1 || echo -1
    fi
}

# Prints 1, 0 or -1 as $1 is newer than, the same as or older than $2, by semver precedence.
compare_versions() {
    local a_core=${1%%-*} b_core=${2%%-*} a_pre='' b_pre='' i result
    [[ $1 == *-* ]] && a_pre=${1#*-}
    [[ $2 == *-* ]] && b_pre=${2#*-}

    local -a a_parts b_parts
    IFS=. read -ra a_parts <<<"$a_core"
    IFS=. read -ra b_parts <<<"$b_core"
    for i in 0 1 2; do
        result=$(compare_numbers "${a_parts[i]}" "${b_parts[i]}")
        if ((result != 0)); then
            echo "$result"
            return
        fi
    done

    # A version without a prerelease suffix is newer than any prerelease of it.
    if [[ -z $a_pre || -z $b_pre ]]; then
        if [[ -z $a_pre && -z $b_pre ]]; then
            echo 0
        elif [[ -z $a_pre ]]; then
            echo 1
        else
            echo -1
        fi
        return
    fi

    IFS=. read -ra a_parts <<<"$a_pre"
    IFS=. read -ra b_parts <<<"$b_pre"
    for ((i = 0; i < ${#a_parts[@]} && i < ${#b_parts[@]}; i++)); do
        local a=${a_parts[i]} b=${b_parts[i]}
        if [[ $a =~ ^[0-9]+$ && $b =~ ^[0-9]+$ ]]; then
            result=$(compare_numbers "$a" "$b")
        elif [[ $a =~ ^[0-9]+$ ]]; then
            result=-1
        elif [[ $b =~ ^[0-9]+$ ]]; then
            result=1
        elif [[ $a == "$b" ]]; then
            result=0
        elif [[ $a > $b ]]; then
            result=1
        else
            result=-1
        fi
        if ((result != 0)); then
            echo "$result"
            return
        fi
    done
    if ((${#a_parts[@]} == ${#b_parts[@]})); then
        echo 0
    elif ((${#a_parts[@]} > ${#b_parts[@]})); then
        echo 1
    else
        echo -1
    fi
}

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
