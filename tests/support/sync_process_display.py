"""Check synchronous subprocess redisplay and partial output on a real PTY."""
import errno
import fcntl
import os
from pathlib import Path
import pty
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time


FIXTURE = r""";;; -*- lexical-binding: t; -*-
(defun qa-sync-display ()
  (interactive)
  (let* ((mode (getenv "QA_SYNC_MODE"))
         (ready (expand-file-name "ready"))
         (gate (expand-file-name "gate"))
         (coding-system-for-read
          (if (equal mode "detect") 'utf-8 'utf-8-dos))
         (inhibit-redisplay (equal mode "inhibit"))
         (display (not (member mode '("quit-small" "quit-buffered"))))
         (command
          (concat
           "trap 'exit 73' INT; "
           "if [ \"$3\" = quit-buffered ]; then printf '%16384sTAIL' ' '; "
           "else printf 'QA-STREAM-BEGIN\\r\\n'; "
           "printf 'QA-STREAM-ERR\\r\\n' >&2; printf '\\343\\201'; fi; "
           ": > \"$1\"; n=0; "
           "while [ ! -f \"$2\" ]; do [ \"$n\" -lt 140 ] || exit 9; "
           "n=$((n+1)); sleep 0.05; done; "
           "printf '\\202\\r\\n'; if [ \"$3\" = region ]; then cat; fi")))
    (erase-buffer)
    (let* ((status
            (condition-case nil
                (if (equal mode "region")
                    (call-process-region "from-region" nil "/bin/sh" nil '(t t) display
                                         "-c" command "child" ready gate mode)
                  (call-process "/bin/sh" nil '(t t) display "-c"
                                command "child" ready gate mode))
              (quit :quit)))
           (text (substring-no-properties (buffer-string)))
           (result
            (cond
             ((equal mode "quit-buffered")
              (list status (<= 15360 (length text) 16384)
                    (string-match-p "[^ ]" text)))
             (t (list status text)))))
      (write-region (prin1-to-string result) nil "report" nil 'silent))
    (kill-emacs 0)))
(global-set-key (kbd "C-c q") #'qa-sync-display)
(write-region "" nil "armed" nil 'silent)
"""

PREFIX = "QA-STREAM-BEGIN\nQA-STREAM-ERR\n"
EXPECTED = {
    "region": f'(0 "{PREFIX}あ\nfrom-region")',
    "detect": f'(0 "{PREFIX}あ\n")',
    "inhibit": f'(0 "{PREFIX}あ\n")',
    "quit-live": f'(:quit "{PREFIX}")',
    "quit-small": '(:quit "")',
    "quit-buffered": '(:quit t nil)',
}


def run(mode, binary):
    with tempfile.TemporaryDirectory(prefix="remacs-sync-display-") as tmp:
        root = Path(tmp)
        fixture = root / "fixture.el"
        fixture.write_text(FIXTURE)
        env = {**os.environ, "TERM": "xterm-256color", "QA_SYNC_MODE": mode}
        env.pop("REMACS_NONINTERACTIVE", None)
        if os.getsid(0) != os.getpid():
            os.setsid()
        signal.signal(signal.SIGHUP, signal.SIG_IGN)
        master, slave = pty.openpty()
        editor = None
        transcript = bytearray()

        def await_event(test, seconds):
            deadline = time.monotonic() + seconds
            while not test() and editor.poll() is None and time.monotonic() < deadline:
                if select.select([master], [], [], 0.05)[0]:
                    try:
                        transcript.extend(os.read(master, 8192))
                        del transcript[:-16384]
                    except OSError as error:
                        if error.errno != errno.EIO:
                            raise
                        break
            return test()

        try:
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
            editor = subprocess.Popen(
                [binary, "-nw", "-Q", "--init-directory", root, "-l", fixture],
                cwd=root, env=env, stdin=slave, stdout=slave, stderr=slave,
            )
            assert await_event((root / "armed").is_file, 35), bytes(transcript)
            os.write(master, b"\x03q")
            assert await_event((root / "ready").is_file, 35), bytes(transcript)
            early = await_event(
                lambda: b"QA-STREAM-BEGIN" in transcript and b"QA-STREAM-ERR" in transcript, 1.2
            )
            if mode.startswith("quit-"):
                os.write(master, b"\x07")
            else:
                (root / "gate").touch()
            assert await_event(lambda: editor.poll() is not None, 5), bytes(transcript)
            assert editor.wait() == 0, bytes(transcript)
            result = (root / "report").read_text()
            assert early == (mode in {"region", "detect", "quit-live"}), (
                mode, early, bytes(transcript)
            )
            assert result == EXPECTED[mode], (mode, result, bytes(transcript))
        finally:
            if editor is not None and editor.poll() is None:
                (root / "gate").touch()
                try:
                    editor.wait(timeout=1)
                except subprocess.TimeoutExpired:
                    # The external guard owns the editor and its subprocess
                    # groups, including a child with a separate process group.
                    pass
            os.close(slave)
            os.close(master)


if __name__ == "__main__":
    run(sys.argv[1], sys.argv[2])
