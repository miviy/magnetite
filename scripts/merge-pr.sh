#!/usr/bin/env bash
# Merge a pull request without GitHub writing anyone's time zone into main.
#
# For a squash or merge-commit merge, GitHub dates the commit it writes in the
# merging account's last known time zone, taken from its browser on github.com;
# a Time-Zone header on the API call didn't change that. A rebase merge keeps
# each commit's own author date and records GitHub as committer. So this script
# checks that every commit on the pull request is dated in UTC, rebase-merges,
# and checks what landed. Squash a branch into one commit first to land one
# commit. See "Keeping commit metadata anonymous" in docs/DEV_NOTES.md.
#
# Usage: scripts/merge-pr.sh <pull request number>
set -euo pipefail
cd "$(dirname "$0")/.."

pr="${1:-}"
if [[ ! "$pr" =~ ^[1-9][0-9]*$ ]]; then
  echo "usage: scripts/merge-pr.sh <pull request number>" >&2
  exit 2
fi

# Resolve the repository once (from GH_REPO or the git remotes, as gh does) so
# the merge and the checks look at the same one.
repo="$(gh api 'repos/{owner}/{repo}' --jq .full_name)"
if [[ ! "$repo" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]]; then
  echo "couldn't tell which repository to merge in" >&2
  exit 1
fi

head="$(gh api "repos/$repo/pulls/$pr" --jq .head.sha)"
if [[ ! "$head" =~ ^[0-9a-f]{40}$ ]]; then
  echo "couldn't read the head commit of #$pr" >&2
  exit 1
fi
commits="$(gh api "repos/$repo/pulls/$pr/commits?per_page=100" --jq '.[].sha')"
count="$(wc -l <<<"$commits")"
if [[ -z "$commits" || "$count" -ge 100 ]]; then
  echo "couldn't list the commits of #$pr (squash a long branch first)" >&2
  exit 1
fi

# Prints each listed commit whose author or committer date isn't in UTC.
not_utc() {
  local c zones
  for c in "$@"; do
    zones="$(git log -1 --format='%ad %cd' --date=format:%z "$c")"
    [[ "$zones" == "+0000 +0000" ]] || echo "  $c: $zones"
  done
}

git fetch --quiet "https://github.com/$repo.git" "$head"
# shellcheck disable=SC2086 # one SHA per line
bad="$(not_utc $commits)"
if [[ -n "$bad" ]]; then
  echo "not merging #$pr: these commits aren't dated in UTC (see docs/DEV_NOTES.md):" >&2
  echo "$bad" >&2
  exit 1
fi

# `sha` makes GitHub refuse the merge if the branch moved since it was read.
tip="$(gh api -X PUT "repos/$repo/pulls/$pr/merge" \
  -f merge_method=rebase -f sha="$head" --jq .sha)"

if ! git fetch --quiet "https://github.com/$repo.git" "$tip"; then
  echo "#$pr merged as $tip, but it couldn't be fetched to check its dates" >&2
  exit 1
fi
# shellcheck disable=SC2046 # one SHA per line
bad="$(not_utc $(git rev-list -n "$count" "$tip"))"
if [[ -n "$bad" ]]; then
  echo "warning: #$pr merged up to $tip, but these commits aren't dated in UTC:" >&2
  echo "$bad" >&2
  exit 1
fi
echo "Merged #$pr up to $tip, dated in UTC"
