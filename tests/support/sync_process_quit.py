"""Interrupt an owned synchronous child from a real editor PTY."""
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
(let* ((ready (getenv "QA_SYNC_READY"))
       (interrupted (getenv "QA_SYNC_INTERRUPTED"))
       (mode (getenv "QA_SYNC_QUIT_MODE"))
       (command (concat "trap 'printf int > \"$2\"; "
                        "if [ \"$3\" = once ]; then exit 73; fi' INT; "
                        "printf %s $$ > \"$1\"; n=0; "
                        "while [ \"$n\" -lt 140 ]; do sleep 0.05; n=$((n+1)); done; exit 74"))
       (during-quit nil)
       (result
        (condition-case _
            (handler-bind
                ((quit (lambda (_)
                         (setq during-quit
                               (condition-case problem
                                   (call-process "/bin/sh" nil nil nil "-c" "exit 0")
                                 (error (error-message-string problem)))))))
              (list :returned (call-process "/bin/sh" nil t nil "-c"
                                            command "child" ready interrupted mode)))
          (quit (list :quit (process-list) during-quit
                      (call-process "/bin/sh" nil nil nil "-c" "exit 0"))))))
  (write-region (prin1-to-string result) nil (getenv "QA_SYNC_REPORT") nil 'silent)
  (kill-emacs 0))
"""

EVALUATION_FIXTURE = r""";;; -*- lexical-binding: t; -*-
(defun qa-interrupt-lisp ()
  (interactive)
  (let ((result
         (condition-case nil
             (progn
               (write-region "ready" nil (getenv "QA_SYNC_READY") nil 'silent)
               (let ((deadline (+ (float-time) 3)))
                 (while (< (float-time) deadline)))
               'finished)
           (quit
            (write-region "quit" nil (getenv "QA_SYNC_INTERRUPTED") nil 'silent)
            (list 'quit (read-event nil nil 2) (read-event nil nil 2))))))
    (write-region (prin1-to-string result) nil (getenv "QA_SYNC_REPORT") nil 'silent)
    (kill-emacs 0)))
(if (equal (getenv "QA_SYNC_QUIT_MODE") "command")
    (progn
      (global-set-key (kbd "C-c u") #'qa-interrupt-lisp)
      (write-region "armed" nil (getenv "QA_SYNC_ARMED") nil 'silent))
  (qa-interrupt-lisp))
"""


def run(mode, binary):
    is_lisp = mode in ("evaluation", "command")
    with tempfile.TemporaryDirectory(prefix="remacs-sync-tty-") as tmp:
        root = Path(tmp)
        ready, interrupted, report = (root / name for name in ("pid", "interrupt", "report"))
        armed = root / "armed"
        fixture = root / "fixture.el"
        fixture.write_text(EVALUATION_FIXTURE if is_lisp else FIXTURE)
        env = {
            **os.environ,
            "TERM": "xterm-256color",
            "QA_SYNC_READY": str(ready),
            "QA_SYNC_ARMED": str(armed),
            "QA_SYNC_INTERRUPTED": str(interrupted),
            "QA_SYNC_QUIT_MODE": mode,
            "QA_SYNC_REPORT": str(report),
        }
        env.pop("REMACS_NONINTERACTIVE", None)
        if os.getsid(0) != os.getpid():
            os.setsid()
        signal.signal(signal.SIGHUP, signal.SIG_IGN)
        master, slave = pty.openpty()
        editor = None
        tail = bytearray()

        def await_event(test, seconds):
            deadline = time.monotonic() + seconds
            while not test() and editor.poll() is None and time.monotonic() < deadline:
                if select.select([master], [], [], 0.05)[0]:
                    try:
                        tail.extend(os.read(master, 8192))
                        del tail[:-4096]
                    except OSError as error:
                        if error.errno != errno.EIO:
                            raise
                        break
            return test()

        try:
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
            cooked = termios.ICANON | termios.ECHO | termios.ISIG
            original = termios.tcgetattr(slave)[3] & cooked
            editor = subprocess.Popen(
                [binary, "-nw", "-Q", "--init-directory", root, "-l", fixture],
                cwd=root, env=env, stdin=slave, stdout=slave, stderr=slave,
            )
            if mode == "command":
                assert await_event(armed.is_file, 60), bytes(tail)
                os.write(master, b"\x03u")
            assert await_event(lambda: ready.is_file() and ready.stat().st_size > 0, 60), bytes(tail)
            if is_lisp:
                pid = None
                os.write(master, b"y")
                time.sleep(0.03)
            else:
                pid = int(ready.read_text())
            os.write(master, b"\x07")
            assert await_event(interrupted.is_file, 4), ("Missing quit", mode, bytes(tail))
            if mode == "twice":
                assert editor.poll() is None
                os.write(master, b"\x07")
            if is_lisp:
                os.write(master, b"z")
            assert await_event(lambda: editor.poll() is not None, 4), ("Editor still running", bytes(tail))
            assert editor.wait() == 0, bytes(tail)
            expected = ("(quit 121 122)" if is_lisp else
                        '(:quit nil "call-process invoked recursively" 0)')
            assert report.read_text() == expected, (report.read_text(), bytes(tail))
            assert termios.tcgetattr(slave)[3] & cooked == original
            if pid is not None:
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    pass
                else:
                    raise AssertionError(f"Child {pid} was not reaped")
        finally:
            if editor is not None and editor.poll() is None:
                editor.terminate()
                editor.wait(timeout=3)
            os.close(slave)
            os.close(master)


if __name__ == "__main__":
    run(sys.argv[1], str(Path(sys.argv[2]).resolve()))
