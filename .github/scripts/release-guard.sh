#!/usr/bin/env bash
# Runs first in each build job of the Release workflow (dist copies it from .github/build-setup.yml).
# Fails unless the run started on the tag $TAG, the tag points at the commit being built and that commit is on main.
# A failed build job keeps the release from being published, so a run started by hand on a branch,
# with a made-up tag or as a dry run builds and publishes nothing.
# Needs GH_TOKEN, GITHUB_REPOSITORY and GITHUB_SHA, which every Actions job has.
set -euo pipefail

fail() {
    echo "::error::$1"
    exit 1
}

tag=${TAG-}
commit=$GITHUB_SHA
repo=$GITHUB_REPOSITORY

[[ -n $tag ]] ||
    fail "The Release workflow builds only a release tag, and this run has none (a dry run, or not started with a tag). To release, run .github/scripts/release.sh. See RELEASING.md."
[[ $tag =~ ^[0-9A-Za-z._-]+$ ]] || fail "$tag isn't a release tag like v0.5.2."
# Only a run started on the tag itself releases, not one on a branch that happens to be at the same commit.
[[ ${GITHUB_REF-} == "refs/tags/$tag" ]] ||
    fail "This run started on ${GITHUB_REF:-an unknown ref}, not on the tag $tag. Start the Release workflow on the tag itself: gh workflow run release.yml -R $repo --ref $tag -f tag=$tag"

if ! target=$(gh api "repos/$repo/git/ref/tags/$tag" --jq '.object.type + " " + .object.sha'); then
    fail "The tag $tag doesn't exist, so there's nothing to release. Releases start from a tag the Tag release workflow pushed on main. See RELEASING.md."
fi
type=${target%% *}
sha=${target#* }
# An annotated tag points at a tag object, which points at the commit.
if [[ $type == tag ]]; then
    sha=$(gh api "repos/$repo/git/tags/$sha" --jq .object.sha)
fi
[[ $sha == "$commit" ]] ||
    fail "The tag $tag points at $sha, but this run is building $commit. Start the Release workflow on the tag itself: gh workflow run release.yml -R $repo --ref $tag -f tag=$tag"

status=$(gh api "repos/$repo/compare/$commit...main" --jq .status)
[[ $status == identical || $status == ahead ]] ||
    fail "$commit isn't on main (main is $status of it), so it isn't released. Release only what has merged to main."

echo "$tag points at $commit, which is on main. Building it."
