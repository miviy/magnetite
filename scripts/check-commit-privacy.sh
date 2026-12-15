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
# an empty list.
identities="$(git log --no-show-signature \
  --format='@@ %h%n%an <%ae>%n%cn <%ce>%n%(trailers:key=Co-authored-by,valueonly)' "$@")"

printf '%s\n' "$identities" | awk '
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
    return name == login ? 0 : report(role)
  }
  function report(role) {
    print "  " commit ": " role
    bad = 1
    return 1
  }
  /^@@ / { commit = substr($0, 4); n = 0; next }
  $0 == "" { next }
  {
    n++
    check(n == 1 ? "author" : (n == 2 ? "committer" : "Co-authored-by"), $0)
  }
  END {
    if (bad) {
      print "These commits name someone other than a GitHub login with its noreply"
      print "email. Set git config user.name <login> and user.email"
      print "<id>+<login>@users.noreply.github.com, then rewrite them (see"
      print "\"Keeping commit metadata anonymous\" in docs/DEV_NOTES.md)."
    }
    exit bad
  }
' >&2
