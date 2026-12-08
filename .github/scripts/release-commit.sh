#!/usr/bin/env bash
# Usage: release-commit.sh <commit>
# Says whether <commit> on main is a release: a commit that changes only the package's version in Cargo.toml and
# Cargo.lock, like the "Release 0.5.2" pull request release.sh opens. Prints "version=<version>" for a release that
# still needs its tag, and "version=" for any other commit, or a release already tagged at that commit.
# Fails when the commit is a release but its tag already points elsewhere.
set -euo pipefail

commit=$(git rev-parse "$1")

package_version() {
    git show "$1:Cargo.toml" | sed -n '/^\[package\]/,/^\[/ s/^version *= *"\([^"]*\)".*$/\1/p'
}

not_a_release() {
    echo "Not a release: $1" >&2
    echo "version="
    exit 0
}

parent=$(git rev-parse --verify --quiet "$commit^") || not_a_release "$commit has no parent here. Fetch at least two commits."
changed=$(git diff --name-only "$parent" "$commit" | sort | tr '\n' ' ')
[[ $changed == "Cargo.lock Cargo.toml " ]] || not_a_release "it changes ${changed:-nothing}, not only Cargo.toml and Cargo.lock."
before=$(package_version "$parent")
after=$(package_version "$commit")
[[ $before != "$after" ]] || not_a_release "the version stays $after."
bash "$(dirname "$0")/version-only.sh" "$parent" "$commit" || not_a_release "it changes more than the version."

# A release only moves forward: an older version would replace the newer Homebrew formula.
# shellcheck source=.github/scripts/semver.sh
source "$(dirname "$0")/semver.sh"
semver='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$'
if [[ ! $before =~ $semver || ! $after =~ $semver ]] || (($(compare_versions "$after" "$before") <= 0)); then
    echo "::error::$commit changes the version from $before to $after, which isn't a newer semver version, so it isn't released. Release a version newer than $before." >&2
    exit 1
fi

tag=v$after
existing=$(git ls-remote origin "refs/tags/$tag" "refs/tags/$tag^{}" | awk '{print $1}' | tail -1)
if [[ -n $existing ]]; then
    if [[ $existing == "$commit" ]]; then
        not_a_release "$tag already points at $commit."
    fi
    echo "::error::$commit changes the version from $before to $after, but the tag $tag already points at $existing, so it can't be released. Give the release a new version." >&2
    exit 1
fi

echo "Release $after: $commit changes the version from $before to $after, and $tag doesn't exist yet." >&2
echo "version=$after"
