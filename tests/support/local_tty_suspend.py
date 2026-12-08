"""Put a local -nw editor in a foreground job on a private PTY."""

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


HOOKS = r'''
(progn
  (let ((terminal (frame-terminal)))
    (write-region
     (format "initial %S\n"
             (list (terminal-name terminal) (tty-type terminal) (controlling-tty-p terminal)
                   (tty-display-pixel-width (selected-frame)) (tty-display-pixel-height)
                   tty-erase-char (terminal-parameter terminal 'normal-erase-is-backspace)
                   (tty-display-color-cells terminal) (display-color-cells terminal) (display-color-p)))
     nil (getenv "QA_SUSPEND_HOOKS") nil 'silent)
    (let* ((events nil)
           (suspend-tty-functions (list (lambda (term) (push (eq term terminal) events))))
           (resume-tty-functions (list (lambda (term) (push (eq term terminal) events)))))
      (write-region
       (format "output %S\n"
               (list (tty--output-buffer-size)
                     (tty--set-output-buffer-size 1536 terminal)
                     (tty--output-buffer-size (selected-frame))
                     (tty--set-output-buffer-size 0)
                     (tty--output-buffer-size terminal) events))
       nil (getenv "QA_SUSPEND_HOOKS") t 'silent)))
  (add-hook 'suspend-hook
    (lambda ()
      (write-region "suspend\n" nil (getenv "QA_SUSPEND_HOOKS") t 'silent)))
  (add-hook 'suspend-resume-hook
    (lambda ()
      (write-region (format "resume %S\n"
                            (list (frame-total-lines) (frame-total-cols)
                                  (tty-display-pixel-height) (tty-display-pixel-width)
                                  tty-erase-char))
                    nil (getenv "QA_SUSPEND_HOOKS") t 'silent)))
  (global-set-key (kbd "C-c r")
    (lambda () (interactive)
      (let ((resume-tty-functions
             (list (lambda (_)
                     (write-region
                      (format "explicit resume %S\n" (list (frame-total-lines) (frame-total-cols)))
                      nil (getenv "QA_SUSPEND_HOOKS") t 'silent)))))
        (suspend-tty)
        (write-region "explicit stop\n" nil (getenv "QA_SUSPEND_HOOKS") t 'silent)
        (sleep-for 1)
        (resume-tty)))))
'''


def foreground_job(binary, root):
    os.setsid()
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)
    # The shell can change the foreground group even while its editor
    # job owns the terminal.
    signal.signal(signal.SIGTTOU, signal.SIG_IGN)
    read_gate, write_gate = os.pipe()
    editor = None
    try:
        with os.fdopen(read_gate, "rb") as reader, os.fdopen(write_gate, "wb") as writer:
            # Let the child exec the editor only after its group owns
            # the tty. Otherwise startup I/O can stop a background job.
            editor = subprocess.Popen(
                [sys.executable, "-B", __file__, "--start-editor", str(reader.fileno()),
                 binary, root / "local.txt"],
                process_group=0, pass_fds=(reader.fileno(),),
            )
            os.tcsetpgrp(0, editor.pid)
            writer.write(b"1")
        _, status = os.waitpid(editor.pid, os.WUNTRACED)
        if not os.WIFSTOPPED(status):
            editor.returncode = os.waitstatus_to_exitcode(status)
            (root / "state").write_text(f"exited {editor.returncode}")
            return 1
        os.tcsetpgrp(0, os.getpgrp())
        (root / "state").write_text("stopped")
        deadline = time.monotonic() + 15
        while not (root / "resume").exists():
            assert time.monotonic() < deadline, "no foreground request"
            time.sleep(0.025)
        os.tcsetpgrp(0, editor.pid)
        os.kill(editor.pid, signal.SIGCONT)
        status = editor.wait(timeout=15)
        assert termios.tcgetattr(0)[6][termios.VERASE] == b"\x7f"
        return status
    finally:
        if editor is not None and editor.poll() is None:
            editor.kill()
            editor.wait(timeout=3)


def check(binary):
    with tempfile.TemporaryDirectory(prefix="remacs-local-suspend-", dir="/tmp") as scratch:
        root = Path(scratch)
        (root / "local.txt").write_text("local-terminal\n")
        hooks = root / "hooks"
        env = {**os.environ, "HOME": scratch, "TERM": "xterm-256color", "LC_ALL": "en_US.UTF-8",
               "COLORTERM": "TRUECOLOR", "QA_SUSPEND_HOOKS": str(hooks)}
        master, slave = pty.openpty()

        def resize(rows, columns):
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))

        worker = None
        try:
            resize(24, 80)
            original = termios.tcgetattr(slave)
            original[6][termios.VERASE] = b"\x08"
            termios.tcsetattr(slave, termios.TCSANOW, original)
            worker = subprocess.Popen(
                [sys.executable, "-B", __file__, "--shell", binary, root],
                stdin=slave, stdout=slave, stderr=slave, cwd=root, env=env,
            )
            capture = bytearray()
            cooked = termios.ICANON | termios.ECHO

            def wait_for(predicate, description, timeout=12):
                deadline = time.monotonic() + timeout
                while not predicate():
                    assert time.monotonic() < deadline, (description, bytes(capture[-1000:]))
                    if select.select([master], [], [], 0.05)[0]:
                        try:
                            capture.extend(os.read(master, 8192))
                        except OSError as error:
                            if error.errno != errno.EIO:
                                raise
                    if len(capture) > 65536:
                        del capture[:-32768]

            state = root / "state"

            def first_screen():
                if b"local-terminal" in capture:
                    return True
                assert not state.is_file(), ("editor changed state before drawing", state.read_text())
                assert worker.poll() is None, ("shell exited during startup", worker.returncode)
                return False

            wait_for(first_screen, "first editor screen", 42)
            initial = 'initial ("/dev/tty" "xterm-256color" t 80 24 8 1 16777216 16777216 t)\n'
            initial += "output (0 nil 1536 nil 0 (t t t t))\n"
            assert hooks.read_text() == initial, hooks.read_text()
            assert not termios.tcgetattr(slave)[3] & cooked
            os.write(master, b"\x1a")
            wait_for(lambda: state.is_file() and state.stat().st_size > 0, "job control state")
            assert state.read_text() == "stopped", state.read_text()
            assert hooks.read_text() == initial + "suspend\n"
            assert termios.tcgetattr(slave)[3] & cooked == original[3] & cooked
            wait_for(lambda: b"\x1b[?1049l" in capture, "terminal screen to be restored")

            capture.clear()
            resize(28, 87)
            shell_settings = termios.tcgetattr(slave)
            shell_settings[6][termios.VERASE] = b"\x7f"
            termios.tcsetattr(slave, termios.TCSANOW, shell_settings)
            (root / "resume").touch()
            wait_for(lambda: b"local-terminal" in capture, "editor after foregrounding")
            wait_for(lambda: "resume" in hooks.read_text(), "resume hook")
            assert hooks.read_text() == initial + "suspend\nresume (28 87 28 87 127)\n", hooks.read_text()
            assert not termios.tcgetattr(slave)[3] & cooked
            os.write(master, b"\x03r")
            wait_for(lambda: "explicit stop" in hooks.read_text(), "explicit suspend")
            resize(26, 89)
            wait_for(lambda: "explicit resume" in hooks.read_text(), "explicit resume hook")
            assert hooks.read_text().endswith("explicit stop\nexplicit resume (26 89)\n")
            assert not termios.tcgetattr(slave)[3] & cooked
            os.write(master, b"\x18\x03")
            wait_for(lambda: worker.poll() is not None, "ordinary editor exit")
            assert worker.returncode == 0
        finally:
            if worker is not None and worker.poll() is None:
                worker.kill()
                try:
                    worker.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    # The outer guard also reaps the actual editor job.
                    pass
            os.close(slave)
            os.close(master)


if __name__ == "__main__":
    if sys.argv[1] == "--shell":
        raise SystemExit(foreground_job(sys.argv[2], Path(sys.argv[3])))
    if sys.argv[1] == "--start-editor":
        with os.fdopen(int(sys.argv[2]), "rb") as gate:
            assert gate.read(1) == b"1", "editor job was not foregrounded"
        binary, file = sys.argv[3:]
        os.execv(binary, [binary, "-nw", "-Q", "--eval", HOOKS, file])
    check(str(Path(sys.argv[1]).resolve()))
