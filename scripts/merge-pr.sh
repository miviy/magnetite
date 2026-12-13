#!/usr/bin/env bash
# Land a pull request without GitHub rewriting its commits.
#
# Every merge GitHub makes (squash, merge commit or rebase) records the merging
# account with that account's last known time zone, taken from its browser on
# github.com, whatever Time-Zone header the API call sends. So this script
# fast-forwards the base branch to the pull request's head with a plain git
# push: the base branch gets exactly the commits that were reviewed and tested,
# and GitHub marks the pull request merged. It first checks that every commit
# that would land is dated in UTC. Run it once reviews and CI are done.
# See "Keeping commit metadata anonymous" in docs/DEV_NOTES.md.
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
# every step looks at the same one.
repo="$(gh api 'repos/{owner}/{repo}' --jq .full_name)"
if [[ ! "$repo" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]]; then
  echo "couldn't tell which repository to merge in" >&2
  exit 1
fi
url="https://github.com/$repo.git"

info="$(gh api "repos/$repo/pulls/$pr" --jq '.state, .head.sha, .base.ref')"
{ read -r state; read -r head; read -r base; } <<<"$info"
if [[ "$state" != open || ! "$head" =~ ^[0-9a-f]{40}$ || -z "$base" ]]; then
  echo "#$pr isn't an open pull request" >&2
  exit 1
fi
base_tip="$(gh api "repos/$repo/branches/$base" --jq .commit.sha)"
if [[ ! "$base_tip" =~ ^[0-9a-f]{40}$ ]]; then
  echo "couldn't read the tip of $base" >&2
  exit 1
fi

git fetch --quiet "$url" "$head" "$base_tip"
if ! git merge-base --is-ancestor "$base_tip" "$head"; then
  echo "#$pr isn't on top of $base: rebase it (TZ=UTC git rebase) and push the branch first" >&2
  exit 1
fi

# Exactly these commits land.
landed="$(git rev-list "$base_tip..$head")"
if [[ -z "$landed" ]]; then
  echo "#$pr has nothing that isn't on $base already" >&2
  exit 1
fi
bad=""
while read -r c; do
  zones="$(git log -1 --format='%ad %cd' --date=format:%z "$c")"
  [[ "$zones" == "+0000 +0000" ]] || bad+="  $c: $zones"$'\n'
done <<<"$landed"
if [[ -n "$bad" ]]; then
  echo "not merging #$pr: these commits aren't dated in UTC (see docs/DEV_NOTES.md):" >&2
  printf '%s' "$bad" >&2
  exit 1
fi

# A push can't be pinned to the pull request the way a merge call can, so
# read it again: if it was updated, retargeted or closed meanwhile, stop.
if [[ "$(gh api "repos/$repo/pulls/$pr" --jq '.state, .head.sha, .base.ref')" != "$info" ]]; then
  echo "#$pr changed while it was being checked; run the script again" >&2
  exit 1
fi
# No force: git refuses unless this is a fast-forward of what was checked.
git push --quiet "$url" "$head:refs/heads/$base"

# GitHub notices the pull request's head on the base branch on its own.
for _ in 1 2 3 4 5 6; do
  if [[ "$(gh api "repos/$repo/pulls/$pr" --jq .merged)" == true ]]; then
    echo "Merged #$pr: $base is now at $head"
    exit 0
  fi
  sleep 5
done
echo "Pushed #$pr to $base ($head); GitHub hasn't marked it merged yet" >&2
