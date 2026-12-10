"""Suspend and resume a real emacsclient on a private controlling PTY."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import termios

from daemon_server import evaluate, wait_for
from daemon_tty import Client, stop


def check(binary, emacsclient):
    with tempfile.TemporaryDirectory(prefix="remacs-tty-suspend-", dir="/tmp") as scratch:
        root = Path(scratch)
        address = root / "suspend"
        env = {**os.environ, "HOME": scratch, "TERM": "xterm-256color", "LC_ALL": "en_US.UTF-8"}
        with (root / "startup.log").open("w+b") as log, ExitStack() as cleanup:
            server = subprocess.Popen(
                [binary, "-Q", "--fg-daemon=suspend", "--init-directory", scratch, "--eval",
                 "(setq server-socket-dir user-emacs-directory server-use-tcp nil)"],
                cwd=root, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
            )
            cleanup.callback(stop, server)
            client = None
            cooked = termios.ECHO | termios.ICANON

            def wait_with_output(predicate, description, timeout=8):
                def ready():
                    if client is not None:
                        client.drain()
                    return predicate()
                wait_for(ready, description, timeout)

            def query(expression):
                with ThreadPoolExecutor(max_workers=1) as executor:
                    result = executor.submit(evaluate, address, expression)
                    wait_with_output(result.done, "daemon evaluation")
                    return result.result()

            def stopped():
                assert client.proc.poll() is None, client.proc.returncode
                pid, status = os.waitpid(client.proc.pid, os.WNOHANG | os.WUNTRACED)
                if not pid:
                    return False
                if os.WIFSTOPPED(status):
                    return True
                client.proc.returncode = os.waitstatus_to_exitcode(status)
                raise AssertionError(f"emacsclient exited with {client.proc.returncode}")

            frame = "(car (delq terminal-frame (frame-list)))"

            def suspend():
                client.drain()
                client.capture.clear()
                os.write(client.master, b"\x1a")
                wait_with_output(stopped, "emacsclient to suspend")
                wait_with_output(
                    lambda: termios.tcgetattr(client.slave)[3] & cooked == cooked
                    and b"\x1b[?1049l" in client.capture,
                    "restored terminal while suspended",
                )
                assert query(f"(and (frame-live-p {frame}) "
                             f"(null (frame-visible-p {frame})))") == "t"

            def resume():
                client.drain()
                client.capture.clear()
                os.kill(client.proc.pid, signal.SIGCONT)
                wait_with_output(
                    lambda: not termios.tcgetattr(client.slave)[3] & cooked
                    and b"terminal-1" in client.capture,
                    "resumed editor grid",
                )
                assert query(f"(eq t (frame-visible-p {frame}))") == "t"

            try:
                wait_for(lambda: address.is_socket() or server.poll() is not None, "daemon socket", 28)
                assert server.poll() is None, server.returncode
                architecture = os.environ.get("REMACS_DAEMON_TEST_ARCH")
                if architecture:
                    assert query(f'(string-prefix-p "{architecture}-" system-configuration)') == "t"
                client = Client(cleanup, [emacsclient, "-s", address], root, env, 1, 24, 80)
                wait_with_output(client.ready, "file in terminal", 20)
                assert query(
                    f"(let ((tty (frame-terminal {frame}))) "
                    f"(list (tty--output-buffer-size tty) (tty--set-output-buffer-size 2048 {frame}) "
                    f"(tty--output-buffer-size tty) (tty--set-output-buffer-size 0 tty) "
                    f"(tty--output-buffer-size {frame})))"
                ) == "(0 nil 2048 nil 0)"
                raw = root / "raw-read"
                query("""(global-set-key (kbd "C-c r")
                          (lambda () (interactive)
                            (let ((lead (read-event "RAW>")))
                              (write-region (number-to-string lead) nil "raw-read" nil 'silent)
                              (let ((tail (read-char nil nil 3)))
                                (write-region (format " %d" tail) nil "raw-read" t 'silent)))))""")
                client.capture.clear()
                os.write(client.master, b"\x03r")
                wait_with_output(lambda: b"RAW>" in client.capture, "raw daemon input prompt")
                os.write(client.master, b"\xc3")
                wait_with_output(lambda: raw.exists() and raw.read_text() == "195", "raw lead byte")
                os.write(client.master, b"\xa9")
                wait_with_output(lambda: raw.read_text() == "195 169", "raw trailing byte")
                suspend()
                settings = termios.tcgetattr(client.slave)
                erase = settings[6][termios.VERASE]
                settings[6][termios.VERASE] = b"\x08" if erase == b"\x7f" else b"\x7f"
                termios.tcsetattr(client.slave, termios.TCSANOW, settings)
                client.resize(27, 83)
                resume()
                assert query(f"(list (frame-total-lines {frame}) "
                             f"(frame-total-cols {frame}))") == "(27 83)"
                suspend()
                assert termios.tcgetattr(client.slave)[6][termios.VERASE] == settings[6][termios.VERASE]
                resume()
                os.write(client.master, b"\x18#")
                wait_with_output(client.finished, "emacsclient to exit")
                assert client.proc.returncode == 0
                assert query("(length (frame-list))") == "1"
                query("(kill-emacs 0)")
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
