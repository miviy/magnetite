#!/bin/sh
# Fails if a commit's author or committer, or a Co-authored-by, Signed-off-by
# or similar line anywhere in its message, could name a person. Allowed
# identities:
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

# Fail on a bad revision here: in the pipe below git's exit status is lost.
git rev-list "$@" >/dev/null

# One line per commit: its full ID, author, committer, then every line of its
# message, all separated by \037 (-z ends each commit with NUL, which becomes
# the newline). Every message line is scanned, not only the final trailer
# block, and a field's position, not its text, says what it is.
git log -z --no-show-signature --format='%H%x1f%an <%ae>%x1f%cn <%ce>%x1f%B' "$@" |
tr '\n\000' '\037\n' |
awk '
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
  BEGIN { FS = "\037" }
  {
    if (NF < 3 || $1 !~ /^[0-9a-f]+$/) { broken = 1; exit }
    commit = substr($1, 1, 12)
    check("author", $2)
    check("committer", $3)
    for (i = 4; i <= NF; i++) {
      line = tolower($i)
      sub(/^[ \t]+/, "", line)
      if (line ~ /^(co-authored|signed-off|reviewed|acked|tested|reported|suggested|helped)-by[ \t]*[:=]/) {
        value = $i
        sub(/^[^:=]*[:=][ \t]*/, "", value)
        sub(/[ \t\r]+$/, "", value)
        check("Co-authored-by or similar line", value)
      }
    }
  }
  END {
    if (broken) {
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
