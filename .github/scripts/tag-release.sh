#!/usr/bin/env bash
# Usage: tag-release.sh tag|publish|notes
# The steps of the Tag release workflow's release job, for the version $VERSION at the commit $GITHUB_SHA.
# Each step can run again after a failure, so "Re-run failed jobs" finishes a release:
#   tag      tags the commit v$VERSION, or does nothing if the tag already points at it. Fails if it points elsewhere.
#   publish  runs the Release workflow on the tag and waits for it to succeed. If a Release run for the tag at this
#            commit already exists, it follows the newest one instead of starting another. It doesn't start one for a
#            version older than a published release.
#   notes    adds the release notes from the merged pull request above the release's body, unless they're already there.
# Needs GH_TOKEN, VERSION, GITHUB_SHA, GITHUB_REPOSITORY, GITHUB_RUN_ATTEMPT, GITHUB_SERVER_URL, GITHUB_STEP_SUMMARY and
# RUNNER_TEMP.
set -euo pipefail

fail() {
    echo "::error::$1" >&2
    exit 1
}

tag=v$VERSION
commit=$GITHUB_SHA
repo=$GITHUB_REPOSITORY
run_url=$GITHUB_SERVER_URL/$repo/actions/runs

tag_release() {
    local existing
    existing=$(git ls-remote origin "refs/tags/$tag" "refs/tags/$tag^{}" | awk '{print $1}' | tail -1)
    if [[ $existing == "$commit" ]]; then
        echo "$tag already points at $commit." | tee -a "$GITHUB_STEP_SUMMARY"
        return
    fi
    [[ -z $existing ]] ||
        fail "The tag $tag already points at $existing, not at $commit, so this can't be released. Give the release a new version."
    git push origin "$commit:refs/tags/$tag"
    echo "Tagged $commit as $tag." >> "$GITHUB_STEP_SUMMARY"
}

# Prints the newest Release run started on the tag at this commit, as "<id> <status> <conclusion>", or nothing.
latest_release_run() {
    gh api "repos/$repo/actions/workflows/release.yml/runs?branch=$tag&head_sha=$commit&event=workflow_dispatch&per_page=1" \
        --jq '.workflow_runs[0] // empty | "\(.id) \(.status) \(.conclusion // "")"'
}

# A run just started can't be read for a moment, and a long wait can hit a passing API error,
# so only this many reads in a row that fail, 30 seconds apart, give up.
max_failed_reads=10

wait_for_run() {
    local run=$1 failed_reads=0 state
    while :; do
        if state=$(gh api "repos/$repo/actions/runs/$run" --jq '"\(.status) \(.conclusion // "")"'); then
            failed_reads=0
            case $state in
            "completed success") return ;;
            completed*)
                fail "The Release run $run_url/$run ended with ${state#completed }. See \"If a release fails\" in RELEASING.md, then rerun this run's failed jobs to finish the release."
                ;;
            esac
        else
            failed_reads=$((failed_reads + 1))
            ((failed_reads < max_failed_reads)) ||
                fail "Couldn't read the Release run $run_url/$run $max_failed_reads times in a row. Check it on GitHub, then rerun this run's failed jobs to finish the release."
        fi
        sleep 30
    done
}

# A Release run overwrites the Homebrew formula without checking its version, so an older release that only starts
# its Release run after a newer one is out (say, one recovered by a rerun) would put the older CLI back in the tap.
refuse_if_newer_published() {
    local tags published
    # shellcheck source=.github/scripts/semver.sh
    source "$(dirname "$0")/semver.sh"
    tags=$(gh api "repos/$repo/releases?per_page=100" --jq '.[] | select(.draft or .prerelease | not) | .tag_name')
    for published in $tags; do
        [[ ${published#v} =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || continue
        if (($(compare_versions "${published#v}" "$VERSION") > 0)); then
            fail "$published is already published and is newer than $tag. Starting $tag's Release run now would put the older CLI back in the Homebrew tap, so it isn't released. Release a new version instead."
        fi
    done
}

publish() {
    local found run attempt
    found=$(latest_release_run)
    # On a rerun, an earlier attempt may have started a Release run that the list doesn't show yet.
    if [[ -z $found ]] && ((${GITHUB_RUN_ATTEMPT:-1} > 1)); then
        for attempt in 1 2 3; do
            echo "No Release run for $tag yet. Looking again in 20 seconds ($attempt of 3), in case an earlier attempt started one."
            sleep 20
            found=$(latest_release_run)
            [[ -z $found ]] || break
        done
    fi
    if [[ -n $found ]]; then
        run=${found%% *}
        echo "Following the Release run for $tag that already exists ($found), instead of starting another."
    else
        refuse_if_newer_published
        # A tag pushed with this workflow's token doesn't start the Release workflow, so this runs it on the tag.
        # Its build jobs check that the tag points at a commit on main before they build anything.
        run=$(gh api --method POST "repos/$repo/actions/workflows/release.yml/dispatches" \
            -f ref="$tag" -f "inputs[tag]=$tag" -F return_run_details=true --jq .workflow_run_id)
    fi
    [[ $run =~ ^[0-9]+$ ]] || fail "Got \"$run\" as the Release run's ID, which isn't a number."
    echo "Release run: $run_url/$run" | tee -a "$GITHUB_STEP_SUMMARY"
    wait_for_run "$run"
    echo "Published $GITHUB_SERVER_URL/$repo/releases/tag/$tag" >> "$GITHUB_STEP_SUMMARY"
}

# release.sh --notes puts a person's notes in the pull request. They go above dist's install instructions.
add_notes() {
    local body notes current
    body=$(gh api "repos/$repo/commits/$commit/pulls" --jq '.[0].body // ""')
    # A description edited on github.com has Windows line endings.
    body=${body//$'\r'/}
    notes=$(awk '/^<!-- release-notes -->$/ { inside = 1; next } /^<!-- \/release-notes -->$/ { inside = 0 } inside' <<<"$body")
    if [[ -z ${notes//[[:space:]]/} ]]; then
        echo "The pull request has no release notes, so the release keeps dist's."
        return
    fi
    current=$(gh release view "$tag" --repo "$repo" --json body --jq .body)
    if [[ ${current//$'\r'/} == "$notes"* ]]; then
        echo "The release already starts with the notes from the pull request." | tee -a "$GITHUB_STEP_SUMMARY"
        return
    fi
    printf '%s\n\n%s\n' "$notes" "$current" > "$RUNNER_TEMP/notes.md"
    gh release edit "$tag" --repo "$repo" --notes-file "$RUNNER_TEMP/notes.md"
    echo "Added the release notes from the pull request." >> "$GITHUB_STEP_SUMMARY"
}

case ${1-} in
tag) tag_release ;;
publish) publish ;;
notes) add_notes ;;
*) fail "Usage: tag-release.sh tag|publish|notes" ;;
esac
