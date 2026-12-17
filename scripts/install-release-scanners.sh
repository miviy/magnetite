#!/usr/bin/env bash
# GitHub-hosted runners only. The scanner and its inputs never need a signing key.
set -euo pipefail
rustup component add llvm-tools-preview --toolchain stable
readobj="$(rustc +stable --print target-libdir)/../bin/llvm-readobj"
if [[ "$RUNNER_OS" == Windows ]]; then
  readobj="$readobj.exe"
fi
"$readobj" --version
echo "LLVM_READOBJ=$readobj" >> "$GITHUB_ENV"

version=8.30.1
case "$RUNNER_OS-$RUNNER_ARCH" in
  Linux-X64)
    platform=linux_x64.tar.gz
    digest=551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb ;;
  macOS-ARM64)
    platform=darwin_arm64.tar.gz
    digest=b40ab0ae55c505963e365f271a8d3846efbc170aa17f2607f13df610a9aeb6a5 ;;
  macOS-X64)
    platform=darwin_x64.tar.gz
    digest=dfe101a4db2255fc85120ac7f3d25e4342c3c20cf749f2c20a18081af1952709 ;;
  Windows-X64)
    platform=windows_x64.zip
    digest=d29144deff3a68aa93ced33dddf84b7fdc26070add4aa0f4513094c8332afc4e ;;
  *) echo "Unsupported scanner platform" >&2; exit 1 ;;
esac
tools="$RUNNER_TEMP/release-tools"
mkdir "$tools"
cd "$tools"
curl -fsSL --retry 3 -o archive \
  "https://github.com/gitleaks/gitleaks/releases/download/v$version/gitleaks_${version}_$platform"
if [[ "$RUNNER_OS" == macOS ]]; then
  echo "$digest  archive" | shasum -a 256 -c -
else
  echo "$digest  archive" | sha256sum -c -
fi
if [[ "$RUNNER_OS" == Windows ]]; then
  # The Windows runner has Python but doesn't include unzip in Git Bash.
  python -m zipfile -e archive .
else
  tar -xzf archive gitleaks
fi
./gitleaks version
echo "$tools" >> "$GITHUB_PATH"
