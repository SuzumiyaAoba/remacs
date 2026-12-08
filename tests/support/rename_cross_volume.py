"""Exercise rename-file with a disposable macOS volume."""

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def check(binary):
    scratch = Path(tempfile.mkdtemp(prefix="remacs-rename-volume-", dir="/tmp"))
    mount = scratch / "mount"
    source = scratch / "source"
    image = scratch / "test.dmg"
    mounted = False
    try:
        mount.mkdir()
        source.mkdir()
        subprocess.run(
            ["hdiutil", "create", "-quiet", "-size", "80m", "-fs", "HFS+",
             "-volname", "RemacsRenameQA", image],
            check=True,
        )
        subprocess.run(
            ["hdiutil", "attach", "-quiet", "-nobrowse", "-owners", "off",
             "-mountpoint", mount, image],
            check=True,
        )
        mounted = True
        cpu = os.environ.get("QA_CPU")
        arch = ["/usr/bin/arch", f"-{cpu}"] if cpu else []
        subprocess.run(
            [*arch, binary, "-Q", "--batch", "-l",
             Path(__file__).with_suffix(".el").resolve()],
            env={**os.environ, "QA_MOVE_SOURCE": str(source),
                 "QA_MOVE_DESTINATION": str(mount)},
            check=True,
            timeout=25,
        )
    finally:
        if mounted:
            subprocess.run(["hdiutil", "detach", mount], check=True, timeout=15)
        shutil.rmtree(scratch)


if __name__ == "__main__":
    check(str(Path(sys.argv[1]).resolve()))
