"""Inspect a finished release asset locally, before it leaves the build runner."""

import argparse
import gzip
import hashlib
import os
from pathlib import Path
import plistlib
import re
import socket
import subprocess
import sys
import tarfile
import tempfile


class Blocked(Exception):
    """Only fixed, non-sensitive messages may be shown in public logs."""


FORMATS = {
    "magnetite-linux-x86_64": b"elf64-x86-64",
    "magnetite-windows-x86_64.exe": b"COFF-x86-64",
    "magnetite-macos-arm64.tar.gz": b"Mach-O arm64",
    "magnetite-macos-x86_64.tar.gz": b"Mach-O 64-bit x86-64",
}
CONTENTS = "Magnetite.app/Contents"
PROGRAM = CONTENTS + "/MacOS/magnetite"
PLIST = CONTENTS + "/Info.plist"
SIGNATURE = CONTENTS + "/_CodeSignature/CodeResources"
ICON = CONTENTS + "/Resources/Magnetite.icns"
FILES = {PROGRAM, PLIST, SIGNATURE, ICON}
DIRECTORIES = {
    "Magnetite.app", CONTENTS, CONTENTS + "/MacOS",
    CONTENTS + "/Resources", CONTENTS + "/_CodeSignature",
}


def package(app, asset):
    # Rebuild headers from scratch. No local names, timestamps, xattrs or PAX.
    with asset.open("wb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as gz:
        with tarfile.open(fileobj=gz, mode="w", format=tarfile.USTAR_FORMAT) as archive:
            for path in [app, *sorted(app.rglob("*"))]:
                name = path.relative_to(app.parent).as_posix()
                entry = tarfile.TarInfo(name)
                if path.is_symlink():
                    raise Blocked("unexpected link")
                if path.is_dir() and name in DIRECTORIES:
                    entry.type = tarfile.DIRTYPE
                    entry.mode = 0o755
                    archive.addfile(entry)
                elif path.is_file() and name in FILES:
                    entry.mode = 0o755 if name == PROGRAM else 0o644
                    entry.size = path.stat().st_size
                    with path.open("rb") as source:
                        archive.addfile(entry, source)
                else:
                    raise Blocked("unexpected bundle content")


def bundle_files(asset):
    # Read members without extracting paths from the archive onto disk.
    files = {}
    seen = set()
    with tarfile.open(asset, "r:gz") as archive:
        for member in archive:
            name = member.name
            if member.uid or member.gid or member.uname or member.gname or member.pax_headers:
                raise Blocked("archive ownership or extended metadata")
            if name in seen or member.linkname:
                raise Blocked("duplicate or linked archive member")
            seen.add(name)
            if member.isdir() and name in DIRECTORIES:
                continue
            if not member.isfile() or name not in FILES:
                raise Blocked("unexpected archive content")
            if name == PROGRAM and not member.mode & 0o111:
                raise Blocked("missing executable permission")
            files[name] = archive.extractfile(member).read()
    if seen != DIRECTORIES | FILES:
        raise Blocked("incomplete bundle")
    if plistlib.loads(files[PLIST]).get("CFBundleExecutable") != "magnetite":
        raise Blocked("unexpected bundle executable")
    return files


def check_metadata(report, expected):
    # llvm-readobj emits the original local path for a Windows CodeView record.
    if b"Format: " + expected not in report.splitlines() or b"Sections [" not in report:
        raise Blocked("unexpected program format")
    if re.search(rb"(?:Name|Segment): (?:\.(?:z?debug|stab|gnu_debug)|__DWARF|__debug)", report):
        raise Blocked("debug sections")
    for path in re.findall(rb"PDBFileName: ([^\r\n]*)", report):
        if path != b"magnetite.pdb":
            raise Blocked("unexpected debug database path")


def check_strings(data):
    # Scan raw bytes as well as Windows wide strings. A normal strings utility
    # drops the latter and most secret scanners skip binary files entirely.
    wide = re.findall(rb"(?:[ -~]\x00){4,}", data)
    text = data + b"\n" + b"\n".join(value[::2] for value in wide)
    if re.search(rb"(?i)[/\\](?:home|users|root|documents and settings)[/\\]", text):
        raise Blocked("home directory")
    # No part of a domain is empty. A font's outlines can hold "@x..yz".
    if re.search(rb"(?i)[\w.+-]@[\w-]+(?:\.[\w-]+)*\.[a-z]{2,}", text):
        raise Blocked("email address")
    hostname = socket.gethostname().lower().encode()
    if len(hostname) >= 6 and hostname in text.lower():
        raise Blocked("build machine name")
    if re.search(rb"(?i)(?:-(?:macbook|imac|mac-mini)\b|"
                 rb"\b(?:desktop|laptop)-[a-z0-9]{6,}\b|"
                 rb"\b(?:hostname|computername)\s*=\s*[\w-]+)", text):
        raise Blocked("machine name")
    # A .local label can also be an application resource or protocol string.
    # Rust can concatenate unrelated constants directly before flatpak.local.
    if re.search(rb"(?i)\b\w{1,32}-[\w-]{1,63}(?<!flatpak)\.local\b", text):
        print("::warning::Possible local hostname. Inspect the asset privately.")
    if re.search(rb"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----|"
                 rb"untrusted comment: minisign (?:encrypted )?secret key|"
                 rb"(?:AKIA|ASIA)[A-Z0-9]{16}|gh[pousr]_[a-zA-Z0-9]{36}|github_pat_\w{82}", text):
        raise Blocked("credential or private key")
    # Keep all tool diagnostics private, including source snippets on errors.
    printable = b"\n".join(re.findall(rb"[ -~]{4,}", text))
    result = subprocess.run(
        ["gitleaks", "stdin", "--redact", "--no-banner", "--ignore-gitleaks-allow",
         "--exit-code=10"], input=printable, capture_output=True, timeout=90,
    )
    if result.returncode == 10:
        raise Blocked("possible credential")
    if result.returncode:
        raise Blocked("secret scanner failed")


def scan(asset):
    if asset.name not in FORMATS or not asset.is_file() or asset.is_symlink():
        raise Blocked("unexpected release asset")
    if asset.suffix == ".gz":
        files = bundle_files(asset)
        program = files.pop(PROGRAM)
        check_strings(b"\n".join([program, *files.values()]))
    else:
        program = asset.read_bytes()
        check_strings(program)
    with tempfile.TemporaryDirectory() as directory:
        binary = Path(directory) / "program"
        binary.write_bytes(program)
        report = subprocess.run(
            [os.environ.get("LLVM_READOBJ", "llvm-readobj"), "--sections",
             "--coff-debug-directory", str(binary)],
            capture_output=True, timeout=30, check=True,
        )
        check_metadata(report.stdout, FORMATS[asset.name])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("asset", type=Path)
    parser.add_argument("--bundle", type=Path, help="Package a signed macOS app before scanning")
    args = parser.parse_args()
    try:
        if args.bundle:
            package(args.bundle, args.asset)
        scan(args.asset)
        digest = hashlib.sha256(args.asset.read_bytes()).hexdigest()
        args.asset.with_name(args.asset.name + ".sha256").write_bytes(
            f"{digest}  {args.asset.name}\n".encode("ascii")
        )
    except Blocked as error:
        print(f"Release blocked: {error} (value withheld).", file=sys.stderr)
        return 1
    except Exception:
        # Parser errors can include unsanitized member names or binary data.
        print("Release blocked: inspection failed. Check the tools and package locally.", file=sys.stderr)
        return 1
    print("Release privacy checks passed.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
