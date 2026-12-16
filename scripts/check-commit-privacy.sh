#!/bin/sh
# Fails if a commit's author, committer or Co-authored-by line could name a
# person. Allowed identities:
#   <login> <[id+]login@users.noreply.github.com>   (the name is the login)
#   Claude... <noreply@anthropic.com>
#   GitHub <noreply@github.com>                     (GitHub's own committer)
# It prints commit IDs only, never the name or email it found, because the CI
# logs of a public repository are public. See "Keeping commit metadata
# anonymous" in docs/DEV_NOTES.md.
#
# Usage: scripts/check-commit-privacy.sh <git log revisions>
#   e.g. scripts/check-commit-privacy.sh origin/main..HEAD
set -eu

if [ $# -eq 0 ]; then
  echo "usage: scripts/check-commit-privacy.sh <git log revisions>" >&2
  exit 2
fi

# Read everything first, so a bad revision fails here instead of passing as
# an empty list. Each commit is exactly four lines: full ID, author, committer,
# and its Co-authored-by values joined by \037 (unfolded, so one line). The
# position of a line, not its text, says what it is. The separator is pinned
# so a local trailer.separators setting can't hide a Co-authored-by line.
# The trailing "." keeps $(...) from dropping the last commit's empty line.
identities="$(git -c trailer.separators=: log --no-show-signature \
  --format='%H%n%an <%ae>%n%cn <%ce>%n%(trailers:key=Co-authored-by,valueonly,unfold,separator=%x1f)' \
  "$@" && echo .)"
identities="${identities%.}"
[ -n "$identities" ] || exit 0

printf '%s' "$identities" | awk '
  function check(role, line,    i, name, email, login, suffix) {
    i = index(line, " <")
    if (i == 0 || substr(line, length(line)) != ">") return report(role)
    name = tolower(substr(line, 1, i - 1))
    email = tolower(substr(line, i + 2, length(line) - i - 2))
    if (email == "noreply@anthropic.com")
      return (name == "claude" || substr(name, 1, 7) == "claude ") ? 0 : report(role)
    if (email == "noreply@github.com") return name == "github" ? 0 : report(role)
    suffix = "@users.noreply.github.com"
    if (length(email) <= length(suffix) || \
        substr(email, length(email) - length(suffix) + 1) != suffix) return report(role)
    login = substr(email, 1, length(email) - length(suffix))
    sub(/^[0-9]+\+/, "", login)
    # A login is letters, digits and hyphens (apps add [bot]), so no spaces.
    if (login !~ /^[a-z0-9][a-z0-9-]*(\[bot\])?$/) return report(role)
    return name == login ? 0 : report(role)
  }
  function report(role) {
    print "  " commit ": " role
    bad = 1
    return 1
  }
  {
    field = (NR - 1) % 4
    if (field == 0) {
      if ($0 !~ /^[0-9a-f]+$/) { broken = 1; exit }
      commit = substr($0, 1, 12)
    } else if (field == 1) {
      check("author", $0)
    } else if (field == 2) {
      check("committer", $0)
    } else {
      n = split($0, coauthors, "\037")
      for (i = 1; i <= n; i++) if (coauthors[i] != "") check("Co-authored-by", coauthors[i])
    }
  }
  END {
    if (broken || NR % 4 != 0) {
      print "check-commit-privacy: unexpected git log output"
      exit 2
    }
    if (bad) {
      print "These commits name someone other than a GitHub login with its noreply"
      print "email. Set git config user.name <login> and user.email"
      print "<id>+<login>@users.noreply.github.com, then rewrite them (see"
      print "\"Keeping commit metadata anonymous\" in docs/DEV_NOTES.md)."
    }
    exit bad
  }
' >&2
