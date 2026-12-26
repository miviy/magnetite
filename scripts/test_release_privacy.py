"""Run with python3 -B scripts/test_release_privacy.py. No production secrets needed."""

from contextlib import redirect_stderr, redirect_stdout
import io
from pathlib import Path
import plistlib
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import release_privacy as privacy


class ReleasePrivacy(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.asset = self.root / "magnetite-macos-arm64.tar.gz"
        self.app = self.root / "Magnetite.app"
        for directory in privacy.DIRECTORIES:
            (self.root / directory).mkdir(parents=True, exist_ok=True)
        (self.root / privacy.PROGRAM).write_bytes(b"demo")
        (self.root / privacy.PLIST).write_bytes(plistlib.dumps({"CFBundleExecutable": "magnetite"}))
        (self.root / privacy.SIGNATURE).write_bytes(b"signature")
        (self.root / privacy.ICON).write_bytes(b"icns")

    def test_sensitive_strings_and_wide_strings(self):
        for value in (
            "user@example.invalid", "first.last+tag@mail.example-site.invalid", "/Users/sample/path", "/home/sample/path",
            r"C:\Users\Sample\Documents", "sample-MacBook-Pro", "DESKTOP-123ABCD",
            "HOSTNAME=sample", "-----BEGIN PRIVATE KEY-----", "ghp_" + "A" * 36,
            "AKIA" + "A" * 16,
        ):
            for encoding in ("utf-8", "utf-16-le"):
                with self.subTest(value=value, encoding=encoding):
                    with self.assertRaises(privacy.Blocked):
                        privacy.check_strings(b"\xff" + value.encode(encoding) + b"\xff")

    @patch("release_privacy.subprocess.run")
    def test_known_resource_and_generic_build_paths(self, run):
        run.return_value.returncode = 0
        output = io.StringIO()
        with redirect_stdout(output):
            privacy.check_strings(b"/build/src /src/magnetite/ -NoLogo-EncodedCommandflatpak.local")
        self.assertEqual(output.getvalue(), "")
        self.assertIn(b"/build/src", run.call_args.kwargs["input"])

    @patch("release_privacy.subprocess.run")
    def test_binary_data_that_only_looks_like_an_address(self, run):
        run.return_value.returncode = 0
        privacy.check_strings(b"\x07w@m..xy\x00")
        # An address beside such data still blocks.
        with self.assertRaises(privacy.Blocked):
            privacy.check_strings(b"\x07w@m..xy user@example.invalid\x00")

    @patch("release_privacy.subprocess.run")
    def test_secret_and_tool_failure_both_block(self, run):
        for status in (1, 10):
            run.return_value.returncode = status
            with self.assertRaises(privacy.Blocked):
                privacy.check_strings(b"example")

    def test_debug_sections_and_pdb_paths(self):
        report = b"Format: COFF-x86-64\nSections [\n"
        privacy.check_metadata(report + b"PDBFileName: magnetite.pdb\n", b"COFF-x86-64")
        for item in (b"Name: .debug_info", b"Segment: __DWARF", b"Name: .zdebug_line",
                     rb"PDBFileName: D:\sample\magnetite.pdb"):
            with self.assertRaises(privacy.Blocked):
                privacy.check_metadata(report + item, b"COFF-x86-64")
        with self.assertRaises(privacy.Blocked):
            privacy.check_metadata(report, b"elf64-x86-64")

    def test_normalized_bundle(self):
        privacy.package(self.app, self.asset)
        self.assertEqual(privacy.bundle_files(self.asset)[privacy.PROGRAM], b"demo")
        with tarfile.open(self.asset) as archive:
            for member in archive:
                self.assertEqual((member.uid, member.gid, member.mtime), (0, 0, 0))
                self.assertFalse(member.uname or member.gname or member.pax_headers)

    def test_unexpected_files_and_links(self):
        extra = self.app / ".env"
        extra.touch()
        with self.assertRaises(privacy.Blocked):
            privacy.package(self.app, self.asset)
        extra.unlink()
        if sys.platform != "win32":
            extra.symlink_to(self.root / privacy.PROGRAM)
            with self.assertRaises(privacy.Blocked):
                privacy.package(self.app, self.asset)

    def test_reject_archive_owner(self):
        with tarfile.open(self.asset, "w:gz") as archive:
            entry = tarfile.TarInfo(privacy.PROGRAM)
            entry.uname = "sample"
            archive.addfile(entry)
        with self.assertRaisesRegex(privacy.Blocked, "ownership"):
            privacy.bundle_files(self.asset)

    def test_no_sensitive_output_or_digest_on_failure(self):
        asset = self.root / "magnetite-linux-x86_64"
        for content in (b"/home/fictional/value", b"ok"):
            asset.write_bytes(content)
            output = io.StringIO()
            with patch.object(sys, "argv", ["scanner", str(asset)]), \
                    patch("release_privacy.subprocess.run", side_effect=OSError("fictional")), \
                    redirect_stderr(output), redirect_stdout(output):
                self.assertEqual(privacy.main(), 1)
            self.assertNotIn("fictional", output.getvalue())
            self.assertFalse(asset.with_suffix(".sha256").exists())

    @patch("release_privacy.subprocess.run")
    def test_plist_also_scanned(self, run):
        run.return_value = subprocess.CompletedProcess([], 0)
        (self.root / privacy.PLIST).write_bytes(plistlib.dumps({
            "CFBundleExecutable": "magnetite", "extra": "user@example.invalid",
        }))
        privacy.package(self.app, self.asset)
        with self.assertRaisesRegex(privacy.Blocked, "email"):
            privacy.scan(self.asset)


if __name__ == "__main__":
    unittest.main()
