#!/usr/bin/env bash
# Squash-merge a pull request with the merge commit dated in UTC.
#
# GitHub dates a commit it makes for an API call (a merge, "Update branch", a
# file edit) in the caller's last known time zone, taken from their browser on
# github.com, unless the call names one in a Time-Zone header. This repository
# is public, so merge through this script rather than the website or a plain
# `gh api .../merge`. See "Keeping commit metadata anonymous" in docs/DEV_NOTES.md.
#
# Usage: scripts/merge-pr.sh <pull request number> [commit message]
# The commit title is the pull request's title followed by " (#<number>)".
set -euo pipefail
cd "$(dirname "$0")/.."

pr="${1:-}"
message="${2:-}"
if [[ ! "$pr" =~ ^[1-9][0-9]*$ ]]; then
  echo "usage: scripts/merge-pr.sh <pull request number> [commit message]" >&2
  exit 2
fi

# Resolve the repository once (from GH_REPO or the git remotes, as gh does) so
# the merge and the check below look at the same one.
repo="$(gh api 'repos/{owner}/{repo}' --jq .full_name)"
if [[ ! "$repo" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]]; then
  echo "couldn't tell which repository to merge in" >&2
  exit 1
fi

info="$(gh api "repos/$repo/pulls/$pr" --jq '.head.sha, .title')"
head="${info%%$'\n'*}"
title="${info#*$'\n'}"
if [[ ! "$head" =~ ^[0-9a-f]{40}$ ]]; then
  echo "couldn't read the head commit of #$pr" >&2
  exit 1
fi

# `sha` makes GitHub refuse the merge if the branch moved since it was read.
sha="$(gh api -X PUT -H 'Time-Zone: Etc/UTC' "repos/$repo/pulls/$pr/merge" \
  -f merge_method=squash -f sha="$head" \
  -f commit_title="$title (#$pr)" -f commit_message="$message" --jq .sha)"

if ! git fetch --quiet "https://github.com/$repo.git" "$sha"; then
  echo "#$pr merged as $sha, but it couldn't be fetched to check its dates" >&2
  exit 1
fi
zones="$(git log -1 --format='%ad %cd' --date=format:%z "$sha")"
if [[ "$zones" != "+0000 +0000" ]]; then
  echo "warning: #$pr merged as $sha, but its dates carry the offsets $zones, not +0000" >&2
  exit 1
fi
echo "Merged #$pr as $sha, dated in UTC"
