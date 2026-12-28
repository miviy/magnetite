#!/usr/bin/env bash
# Decides whether this run of .github/workflows/release.yml publishes a release.
#
# Only a merged pull request titled exactly "Release X.Y.Z" does, from a branch
# of this repository, when its last commit has the same title, Cargo.toml says
# X.Y.Z, no newer version is tagged and the tests passed on exactly the files
# being released. Any other merge ends with release=false. A release that can't
# go ahead fails, so it isn't missed.
#
# A title can be edited after the review, a commit can't. So both have to say it.
#
# On a pull request it only checks the titles against Cargo.toml and the tags,
# so a mistake shows before the merge.
#
# Titles are anyone's text: they are only compared, never printed or evaluated.
set -euo pipefail

fail() {
  echo "::error::$1"
  exit 1
}

ordinary() {
  echo "Not a release: $1"
  echo "release=false" >> "$GITHUB_OUTPUT"
  exit 0
}

repo="$GITHUB_REPOSITORY"
number='(0|[1-9][0-9]*)'
version="$(grep -m1 '^version' Cargo.toml | cut -d '"' -f2)"
[[ "$version" =~ ^$number\.$number\.$number$ ]] || fail "Cargo.toml has no plain X.Y.Z version."

if [[ "$GITHUB_EVENT_NAME" == push && "$GITHUB_REF" == refs/heads/main ]]; then
  # The pull request whose merge ended in this commit. GitHub can take a moment
  # to connect the two.
  pr=""
  for wait in 0 5 15 30; do
    sleep "${RELEASE_PLAN_WAIT:-$wait}"
    pr="$(gh api "repos/$repo/commits/$GITHUB_SHA/pulls" --jq \
      ".[] | select(.merged_at != null and .base.ref == \"main\" and .merge_commit_sha == \"$GITHUB_SHA\")
        | [.head.sha, (.head.repo.full_name // \"deleted\"), .title] | @tsv")"
    [[ -z "$pr" ]] || break
  done
  [[ -n "$pr" ]] || fail "No merged pull request ends in this commit. Run this again if there is one."
  [[ "$pr" != *$'\n'* ]] || fail "More than one pull request ends in this commit."
  IFS=$'\t' read -r head source PR_TITLE <<<"$pr"
elif [[ "$GITHUB_EVENT_NAME" == pull_request ]]; then
  head="$PR_HEAD"
else
  fail "Releases come only from pull requests merged into main."
fi

[[ "$PR_TITLE" =~ ^Release\ [0-9] ]] || ordinary "the pull request isn't titled \"Release X.Y.Z\"."
[[ "$PR_TITLE" == "Release $version" ]] || fail "The pull request's title doesn't match version $version in Cargo.toml."
subject="$(gh api "repos/$repo/git/commits/$head" --jq '.message | split("\n")[0]')"
[[ "$subject" == "Release $version" ]] || fail "The pull request's last commit isn't titled \"Release $version\" too."

# A tag that is already on this commit is fine: that is a second try.
tags="$(git ls-remote --tags --refs "https://github.com/$repo.git" 'v*')"
tagged="$(awk -v ref="refs/tags/v$version" '$2 == ref { print $1 }' <<<"$tags")"
[[ -z "$tagged" || "$tagged" == "$GITHUB_SHA" ]] || fail "v$version is already tagged on another commit."
# Other tags, such as v1.2.3-rc.1, say nothing about the order.
newest="$( (sed 's|.*refs/tags/||' <<<"$tags"; echo "v$version") | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sort -V | tail -n 1)"
[[ "$newest" == "v$version" ]] || fail "$version isn't newer than $newest."

[[ "$GITHUB_EVENT_NAME" == push ]] || ordinary "this pull request isn't merged yet."
[[ "$source" == "$repo" ]] || fail "A release has to come from a branch of this repository."

tree() {
  gh api "repos/$repo/git/commits/$1" --jq .tree.sha
}

# Whether the newest run of the tests on a commit passed, for a push or a pull request.
tested() {
  local result
  result="$(gh api "repos/$repo/actions/workflows/test.yml/runs?head_sha=$1&event=$2&per_page=1" \
    --jq '.workflow_runs[0].conclusion // ""')"
  [[ "$result" == success ]]
}

# A pull request's tests run on its merge with main. They count if it held all of
# main, since that merge then has the same files as its last commit and as this
# one. Otherwise the tests of this commit itself do.
here="$(tree "$GITHUB_SHA")"
there="$(tree "$head")"
behind="$(gh api "repos/$repo/compare/$MAIN_BEFORE...$head" --jq .behind_by)"
if ! { [[ "$behind" == 0 && -n "$here" && "$here" == "$there" ]] && tested "$head" pull_request; } &&
  ! tested "$GITHUB_SHA" push; then
  fail "The tests haven't passed on these files. Run this again once they have on main."
fi

echo "Releasing $version"
{
  echo "version=$version"
  echo "release=true"
} >> "$GITHUB_OUTPUT"
