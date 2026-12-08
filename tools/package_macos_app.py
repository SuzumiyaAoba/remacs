#!/usr/bin/env python3
"""Assemble and sign a relocatable macOS application."""

from __future__ import annotations

import argparse
import ctypes
import errno
import os
import plistlib
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


def resource_ignore(root: Path, name: str):
    ignore_temporary = shutil.ignore_patterns(".DS_Store", ".#*", "#*#", "*~", "__pycache__")
    if name != "etc" or not (root / ".git").exists():
        return ignore_temporary

    # A checkout's etc/ can contain output written by Lisp probes. Package
    # the shipped assets, including local edits to them, without those files.
    # Source archives have no index and already supply the distribution tree.
    indexed = subprocess.check_output(["git", "-C", root, "ls-files", "-z", "--", "etc"])
    entries = set()
    for filename in indexed.split(b"\0"):
        if filename:
            path = Path(os.fsdecode(filename))
            entries.add(path)
            entries.update(path.parents)

    def ignore(directory, names):
        source = Path(directory).relative_to(root)
        return set(ignore_temporary(directory, names)) | {
            child for child in names if source / child not in entries
        }

    return ignore


def publish_bundle(staged: Path, destination: Path) -> None:
    try:
        staged.rename(destination)
    except OSError as error:
        if error.errno not in (errno.EEXIST, errno.ENOTEMPTY):
            raise
        # macOS can atomically exchange two populated directories on the
        # same volume. The old build is then owned by the staging directory.
        swap = ctypes.CDLL(None, use_errno=True).renamex_np
        swap.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
        swap.restype = ctypes.c_int
        if swap(os.fsencode(staged), os.fsencode(destination), 2):  # RENAME_SWAP
            code = ctypes.get_errno()
            raise OSError(code, os.strerror(code), destination)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", default="fast-dev")
    parser.add_argument(
        "--universal-with", metavar="EXECUTABLE", type=Path,
        help="combine the profile binary with a build for the other Mac architecture",
    )
    args = parser.parse_args()

    if sys.platform != "darwin":
        parser.error("Remacs.app can only be assembled on macOS")

    root = Path(__file__).resolve().parents[1]
    target = Path(os.environ.get("CARGO_TARGET_DIR", root / "target"))
    profile_dir = target / ("debug" if args.profile == "dev" else args.profile)
    executable = profile_dir / "remacs"
    info_plist = root / "packaging" / "macos" / "Info.plist"
    if not executable.is_file():
        parser.error(f"GUI executable not found: {executable}")
    if args.universal_with is not None and not args.universal_with.is_file():
        parser.error(f"Additional GUI executable not found: {args.universal_with}")

    with info_plist.open("rb") as source:
        metadata = plistlib.load(source)
    if metadata.get("CFBundleExecutable") != executable.name:
        parser.error("CFBundleExecutable does not match the built Remacs binary")

    bundle = profile_dir / "Remacs.app"
    with tempfile.TemporaryDirectory(prefix=".remacs-build-", dir=profile_dir) as staging:
        staged = Path(staging) / bundle.name
        contents = staged / "Contents"
        (contents / "MacOS").mkdir(parents=True)
        launcher = contents / "MacOS" / executable.name
        if args.universal_with is None:
            shutil.copy2(executable, launcher)
        else:
            subprocess.run(
                ["/usr/bin/lipo", "-create", executable, args.universal_with, "-output", launcher],
                check=True,
            )
            subprocess.run(["/usr/bin/lipo", launcher, "-verify_arch", "arm64", "x86_64"], check=True)
        shutil.copy2(info_plist, contents / "Info.plist")
        for name in ("etc", "info", "lisp", "include"):
            shutil.copytree(
                root / name,
                contents / "Resources" / name,
                ignore=resource_ignore(root, name),
            )
        shutil.copyfile(
            root / "crates/runtime/src/lisp/prelude.el",
            contents / "Resources/lisp/remacs-prelude.el",
        )
        subprocess.run(["/usr/bin/codesign", "--force", "--sign", "-", staged], check=True)
        subprocess.run(["/usr/bin/codesign", "--verify", "--strict", staged], check=True)
        publish_bundle(staged, bundle)
    print(f"Created {bundle}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
