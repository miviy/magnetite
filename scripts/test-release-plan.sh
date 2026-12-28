#!/usr/bin/env bash
# Tests for scripts/release-plan.sh, with made-up answers from GitHub.
set -euo pipefail
script="$(cd "$(dirname "$0")" && pwd)/release-plan.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"
mkdir bin

cat > bin/gh <<'FAKE'
#!/usr/bin/env bash
case "$2" in
  */pulls) [[ -z "$TITLE" ]] || printf 'headsha\t%s\t%s\n' "$SOURCE" "$TITLE" ;;
  */git/commits/headsha) if [[ "$4" == .message* ]]; then echo "$SUBJECT"; else echo "$HEAD_TREE"; fi ;;
  */compare/before...headsha) echo "$BEHIND" ;;
  */git/commits/*) echo maintree ;;
  *head_sha=headsha*) echo "$PR_TESTS" ;;
  *head_sha=mainsha*) echo "$MAIN_TESTS" ;;
  *) exit 1 ;;
esac
FAKE
cat > bin/git <<'FAKE'
#!/usr/bin/env bash
printf '%b' "$TAGS"
FAKE
chmod +x bin/gh bin/git

export PATH="$work/bin:$PATH" GITHUB_REPOSITORY=owner/app GITHUB_OUTPUT="$work/output" RELEASE_PLAN_WAIT=0

# check <name> <true, false or fail> [VARIABLE=value...]: what a merge of
# "Release 1.10.0" gives, with the changes listed.
check() {
  local name="$1" want="$2" got
  shift 2
  : > output
  printf '[package]\nversion = "1.10.0"\n' > Cargo.toml
  if env GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main GITHUB_SHA=mainsha \
    MAIN_BEFORE=before BEHIND=0 PR_HEAD=headsha SUBJECT="Release 1.10.0" TITLE="Release 1.10.0" SOURCE=owner/app HEAD_TREE=maintree PR_TESTS=success MAIN_TESTS= \
    TAGS='a\trefs/tags/v1.2.0\nb\trefs/tags/v1.9.0\n' "$@" bash "$script" > log 2>&1; then
    got="$(sed -n 's/^release=//p' output)"
  else
    got=fail
    if grep -q 'release=true' output; then got="fail, but with release=true"; fi
  fi
  if [[ "$got" != "$want" ]]; then
    echo "$name: expected $want, got $got"
    cat log
    exit 1
  fi
}

check "a merged release" true
check "an ordinary merge" false TITLE="Update a dependency"
check "an ordinary merge about releases" false TITLE="Release the mouse"
check "a title in the middle" false TITLE="Undo Release 1.10.0"
check "a title with more after it" fail TITLE="Release 1.10.0 notes"
check "another version in the title" fail TITLE="Release 1.11.0"
check "a title with code in it" fail TITLE='Release 1.10.0$(touch ran)'
[[ ! -e ran ]]
check "a title changed after the review" fail SUBJECT="Update a dependency"
check "no pull request" fail TITLE=
check "a fork" fail SOURCE=stranger/app
check "a deleted fork" fail SOURCE=deleted
check "an older version" fail TAGS='a\trefs/tags/v1.11.0\n'
check "a version tagged elsewhere" fail TAGS='a\trefs/tags/v1.10.0\n'
check "tags that aren't releases" true TAGS='a\trefs/tags/v1.10.0-rc.1\nb\trefs/tags/vnext\n'
check "a second try" true TAGS='mainsha\trefs/tags/v1.10.0\n'
check "failed tests" fail PR_TESTS=failure
check "tests on other files" fail HEAD_TREE=othertree
check "tests while behind main" fail BEHIND=1
check "tests on main instead" true HEAD_TREE=othertree MAIN_TESTS=success
check "another branch" fail GITHUB_REF=refs/heads/other
check "a tag" fail GITHUB_REF=refs/tags/v1.10.0
check "an open release" false GITHUB_EVENT_NAME=pull_request PR_TITLE="Release 1.10.0"
check "an open release with a wrong title" fail GITHUB_EVENT_NAME=pull_request PR_TITLE="Release 1.11.0"
check "an open release with a wrong commit" fail GITHUB_EVENT_NAME=pull_request PR_TITLE="Release 1.10.0" SUBJECT="Bump"
check "an open ordinary pull request" false GITHUB_EVENT_NAME=pull_request PR_TITLE="Fix a typo"
echo "release-plan: all passed"
