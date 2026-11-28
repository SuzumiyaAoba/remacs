"""Send C-g from a real emacsclient terminal during Lisp and child execution."""

from contextlib import ExitStack
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from daemon_server import evaluate, process_gone, wait_for
from daemon_tty import Client, stop


CHILD = """\
import os
from pathlib import Path
import signal
import sys
import time

def interrupt(_signal, _frame):
    Path(sys.argv[2]).write_text("INT")
    if sys.argv[3] == "once":
        sys.exit(5)

signal.signal(signal.SIGINT, interrupt)
Path(sys.argv[1]).write_text(str(os.getpid()))
time.sleep(5.5)
"""


INIT = r'''
(progn
  (setq server-socket-dir user-emacs-directory server-use-tcp nil)
  (defun qa-tty-quit (target mode)
    (let* ((dir user-emacs-directory)
           (entered (expand-file-name (concat target ".ready") dir))
           (signal-file (expand-file-name (concat target ".int") dir))
           (report (expand-file-name target dir))
           (value
            (condition-case _
                (progn
                  (if mode
                      (call-process (getenv "QA_TTY_PYTHON") nil nil nil "-c"
                                    (getenv "QA_TTY_CHILD") entered signal-file mode)
                    (write-region "entered" nil entered nil 'silent)
                    (let ((until (+ (float-time) 3)))
                      (while (< (float-time) until))))
                  'finished)
              (quit 'interrupted))))
      (write-region (symbol-name value) nil report nil 'silent)))
  (global-set-key (kbd "C-c u") (lambda () (interactive) (qa-tty-quit "cpu" nil)))
  (global-set-key (kbd "C-c v") (lambda () (interactive) (qa-tty-quit "child" "once")))
  (global-set-key (kbd "C-c w") (lambda () (interactive) (qa-tty-quit "child-twice" "twice"))))
'''


def nonempty(path):
    return path.is_file() and path.stat().st_size > 0


def check(binary, emacsclient):
    with tempfile.TemporaryDirectory(prefix="remacs-tty-quit-", dir="/tmp") as scratch:
        root = Path(scratch)
        address = root / "tty-quit"
        env = {
            **os.environ, "HOME": scratch, "TERM": "xterm-256color", "LC_ALL": "en_US.UTF-8",
            "QA_TTY_PYTHON": sys.executable, "QA_TTY_CHILD": CHILD,
        }
        with (root / "startup.log").open("w+b") as log, ExitStack() as cleanup:
            server = subprocess.Popen(
                [binary, "-Q", "--fg-daemon=tty-quit", "--init-directory", scratch, "--eval", INIT],
                cwd=root, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
            )
            cleanup.callback(stop, server)
            client = None

            def wait_with_pty_output(predicate, description, timeout):
                def ready():
                    client.drain()
                    return predicate()
                wait_for(ready, description, timeout)

            try:
                wait_for(lambda: address.is_socket() or server.poll() is not None, "daemon socket", 28)
                assert server.poll() is None, server.returncode
                architecture = os.environ.get("REMACS_DAEMON_TEST_ARCH")
                if architecture:
                    assert evaluate(address, f'(string-prefix-p "{architecture}-" system-configuration)') == "t"
                client = Client(cleanup, [emacsclient, "-s", address], root, env, 1, 24, 80)
                wait_with_pty_output(client.ready, "file in terminal", 20)
                for target, key in (("cpu", b"u"), ("child", b"v"), ("child-twice", b"w")):
                    os.write(client.master, b"\x03" + key)
                    entered = root / f"{target}.ready"
                    wait_with_pty_output(lambda: nonempty(entered), f"{target} to start", 4)
                    os.write(client.master, b"\x07")
                    if target != "cpu":
                        mark = root / f"{target}.int"
                        wait_with_pty_output(lambda: nonempty(mark), f"{target} to receive SIGINT", 3)
                        if target == "child-twice":
                            os.write(client.master, b"\x07")
                    report = root / target
                    wait_with_pty_output(lambda: nonempty(report), f"{target} to exit", 6)
                    assert report.read_text() == "interrupted", (target, report.read_text())
                    if target != "cpu":
                        assert process_gone(int(entered.read_text()))
                os.write(client.master, b"\x18#")
                wait_with_pty_output(client.finished, "emacsclient to exit", 8)
                client.check_restored()
                evaluate(address, "(kill-emacs 0)")
                assert server.wait(timeout=6) == 0 and not address.exists()
            except BaseException:
                log.seek(0)
                sys.stderr.write(log.read(16384).decode(errors="replace"))
                if client is not None:
                    client.drain()
                    print(repr(bytes(client.capture[-600:])), file=sys.stderr)
                raise


if __name__ == "__main__":
    client = sys.argv[2] if len(sys.argv) > 2 else shutil.which("emacsclient")
    if not client:
        raise SystemExit("Set REMACS_EMACSCLIENT or add GNU emacsclient to PATH")
    check(str(Path(sys.argv[1]).resolve()), client)
