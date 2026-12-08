#!/usr/bin/env bash
# Releases the CLI. Run it from an up-to-date clean main of unmissed/cli, signed in with gh:
#
#   .github/scripts/release.sh 0.5.2 [--notes "What changed, for people using the CLI."] [--dry-run]
#
# It checks the version, pushes a release/v0.5.2 branch that changes only the version in Cargo.toml and Cargo.lock,
# opens the "Release 0.5.2" pull request and turns on auto-merge. When CI passes, the pull request merges and the
# Tag release workflow tags it v0.5.2 and publishes the release. --notes puts your notes on the GitHub release.
# --dry-run does every check and the version bump locally, then stops without pushing anything.
# See RELEASING.md.
set -euo pipefail

repo=unmissed/cli

fail() {
    echo "error: $1" >&2
    exit 1
}

usage() {
    echo "Usage: .github/scripts/release.sh <version> [--notes <text>] [--dry-run]" >&2
    echo "Example: .github/scripts/release.sh 0.5.2 --notes \"No changes to how the CLI works.\"" >&2
    exit 1
}

version=
notes=
dry_run=false
while (($# > 0)); do
    case $1 in
        --notes)
            (($# >= 2)) || usage
            notes=$2
            shift 2
            ;;
        --notes=*)
            notes=${1#--notes=}
            shift
            ;;
        --dry-run)
            dry_run=true
            shift
            ;;
        -h | --help) usage ;;
        -*) fail "Unknown option $1. $(usage 2>&1 | head -1)" ;;
        *)
            [[ -z $version ]] || fail "Give one version, not $version and $1."
            version=$1
            shift
            ;;
    esac
done
[[ -n $version ]] || usage
if [[ $notes == *"<!-- release-notes -->"* || $notes == *"<!-- /release-notes -->"* ]]; then
    fail "The notes can't contain the release-notes markers."
fi

cd "$(git rev-parse --show-toplevel)"

command -v gh > /dev/null || fail "Install the GitHub CLI, gh, and sign in with gh auth login."
command -v cargo > /dev/null || fail "Install Rust: the version bump updates Cargo.lock with cargo."
gh auth status --hostname github.com > /dev/null 2>&1 || fail "Sign in to GitHub with gh auth login."

origin=$(git remote get-url origin)
[[ $origin =~ [:/]unmissed/cli(\.git)?/?$ ]] || fail "origin is $origin, not $repo. Run this from a clone of $repo."
[[ $(git branch --show-current) == main ]] || fail "Switch to main first: git switch main"
[[ -z $(git status --porcelain) ]] || fail "The checkout has uncommitted changes. Commit or stash them first."
git fetch --quiet origin main || fail "Couldn't fetch main from origin. Check the network and try again."
[[ $(git rev-parse HEAD) == $(git rev-parse origin/main) ]] ||
    fail "Your main isn't the same as origin's. Run git pull --ff-only, then try again."
if gh release view "v$version" --repo "$repo" > /dev/null 2>&1; then
    fail "A release named v$version already exists. Give a higher version."
fi

# Bumps on a detached HEAD, so local main never changes, and comes back to main however this ends.
# The checkout was clean, so resetting drops only what a failed bump left behind.
git switch --quiet --detach
trap 'git reset --quiet --hard && git switch --quiet main' EXIT

bash .github/scripts/bump-version.sh "$version"
bump=$(git rev-parse HEAD)
git --no-pager show --stat --format='%h %s' HEAD

if [[ $dry_run == true ]]; then
    if command -v dist > /dev/null; then
        dist plan --tag="v$version" > /dev/null || fail "dist plan failed for v$version."
        echo "dist plan: v$version plans."
    fi
    echo
    echo "Dry run: $version is good to release. Nothing was pushed."
    [[ -z $notes ]] || printf 'Release notes:\n%s\n' "$notes"
    exit 0
fi

branch=release/v$version
git push --quiet origin "$bump:refs/heads/$branch"

body=$(mktemp)
{
    echo "Sets the version to $version. When CI passes, this merges and the Tag release workflow tags v$version and publishes the release."
    if [[ -n $notes ]]; then
        echo
        echo "Release notes, added to the GitHub release:"
        echo
        echo "<!-- release-notes -->"
        printf '%s\n' "$notes"
        echo "<!-- /release-notes -->"
    fi
} > "$body"

if ! url=$(gh pr create --repo "$repo" --base main --head "$branch" --title "Release $version" --body-file "$body"); then
    rm -f "$body"
    if git push --quiet origin --delete "$branch"; then
        fail "Couldn't open the pull request, so the branch $branch was deleted again. Try again."
    fi
    fail "Couldn't open the pull request, or delete the branch $branch. Delete it with git push origin --delete $branch, then try again."
fi
rm -f "$body"
number=${url##*/}

if ! gh pr merge "$number" --repo "$repo" --auto --squash --match-head-commit "$bump" \
    --subject "Release $version (#$number)" --body "Sets the version to $version."; then
    if gh pr close "$number" --repo "$repo" --delete-branch --comment "Couldn't turn on auto-merge, so this release stopped."; then
        fail "Couldn't turn on auto-merge for $url, so it was closed and its branch deleted. Try again."
    fi
    fail "Couldn't turn on auto-merge for $url, or close it. Close it and delete its branch with gh pr close $number -R $repo --delete-branch, then try again."
fi

echo
echo "Opened $url with auto-merge on."
echo "When CI passes it merges, and the Tag release workflow tags v$version and publishes the release."
echo "Follow it with: gh run list -R $repo --workflow tag-release.yml"
