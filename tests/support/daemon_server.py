"""Exercise daemon startup and the bundled server on a private Unix socket."""

import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import sys
import tempfile
import time


QUOTES = {"&": "&&", "-": "&-", "\n": "&n", " ": "&_"}
UNQUOTES = {quoted[1]: char for char, quoted in QUOTES.items()}


def evaluate(path, expression, options=("-current-frame",)):
    tokens = (*options, "-eval", expression)
    quoted = ["".join(QUOTES.get(char, char) for char in token) for token in tokens]
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(6)
        client.connect(str(path))
        client.sendall((" ".join(quoted) + " \n").encode())
        with client.makefile("rb") as replies:
            for raw in replies:
                command, _, argument = raw.decode().rstrip("\n").partition(" ")
                if command == "-print":
                    return re.sub(r"&(.)", lambda match: UNQUOTES[match[1]], argument).strip()
                if command in ("-error", "-window-system-unsupported"):
                    raise RuntimeError(f"{command} {argument}")
    return None  # The server can shut down before sending a reply.


def wait_for(predicate, description, waiting=8):
    deadline = time.monotonic() + waiting
    while not predicate():
        if time.monotonic() >= deadline:
            raise RuntimeError(f"Timed out waiting for {description}")
        time.sleep(0.025)


def process_gone(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    return False


def check(binary, mode, emacsclient=None, shutdown="client"):
    with tempfile.TemporaryDirectory(prefix="remacs-daemon-", dir="/tmp") as scratch:
        root = Path(scratch)
        socket_name = "qa-名前" if "=" in mode else "ordinary-qa"
        option = mode.split("=", 1)[0]
        if "=" in mode:
            option += f"={socket_name}"
        sock = root / socket_name
        ready = root / "hooks"
        stopped = root / "shutdown"
        foreground = option.startswith("--fg-daemon")
        image = os.environ.get("REMACS_DAEMON_TEST_IMAGE")
        dump_options = ["--dump-file", image] if image else []
        (root / "early-init.el").write_text(
            ";;; -*- lexical-binding: t; -*-\n"
            "(defvar qa-phases (list 'early))\n"
            "(add-hook 'before-init-hook (lambda () (push 'before qa-phases)))\n"
            "(defvar qa-too-early (condition-case err (daemon-initialized) "
            "(error (error-message-string err))))\n"
        )
        (root / "init.el").write_text(
            ";;; -*- lexical-binding: t; -*-\n"
            "(require 'server)\n"
            "(push 'init qa-phases)\n"
            "(setq server-name \"ordinary-qa\" server-socket-dir user-emacs-directory "
            "server-use-tcp nil)\n"
            "(add-hook 'after-init-hook (lambda () (push 'after qa-phases)))\n"
            "(defvar qa-timer-ran nil)\n"
            "(run-with-timer 0 nil (lambda () (setq qa-timer-ran t)))\n"
            "(add-hook 'kill-emacs-hook (lambda () "
            "(write-region (number-to-string (emacs-pid)) nil "
            "(expand-file-name \"shutdown\" user-emacs-directory) nil 'silent)))\n"
            "(add-hook 'window-setup-hook (lambda () "
            "(write-region (prin1-to-string (reverse qa-phases)) nil "
            "(expand-file-name \"hooks\" user-emacs-directory) nil 'silent)))\n"
        )
        with (root / "startup.log").open("w+b") as log:
            editor = subprocess.Popen(
                [binary, option, *dump_options, "--no-site-file", "--init-directory", str(root),
                 "--eval", "(push 'action qa-phases)"],
                cwd=root, env={**os.environ, "HOME": str(root)},
                stdin=subprocess.DEVNULL,
                stdout=log if foreground else subprocess.PIPE, stderr=log,
            )
            try:
                if foreground:
                    wait_for(lambda: sock.is_socket() or editor.poll() is not None, "server socket", 18)
                    assert editor.poll() is None, editor.returncode
                else:
                    editor.communicate(timeout=18)
                    assert editor.returncode == 0, editor.returncode
                assert sock.is_socket(), "launcher returned before the server was ready"
                expected = '"qa-名前"' if "=" in mode else "t"
                architecture = os.environ.get("REMACS_DAEMON_TEST_ARCH")
                architecture_check = f'(string-prefix-p "{architecture}-" system-configuration)' if architecture else "t"
                expression = f"""(if (and (equal (daemonp) {expected})
                                       (not noninteractive) (not window-system)
                                       (eq terminal-frame (selected-frame)) qa-timer-ran
                                       {architecture_check}
                                       (equal qa-too-early "This function can only be called after loading the init files")
                                       (equal qa-phases '(action after init before early))
                                       (equal (condition-case err (daemon-initialized)
                                                (error (error-message-string err)))
                                              "The daemon has already been initialized")
                                       (process-live-p server-process)) 'daemon-ok
                              (list (daemonp) noninteractive window-system qa-too-early qa-phases
                                    system-configuration qa-timer-ran))"""
                reply = evaluate(sock, expression)
                assert reply == "daemon-ok", reply
                child_pid = int(evaluate(sock, "(emacs-pid)"))
                wait_for(ready.exists, "startup hooks")
                assert ready.read_text() == "(early before init after action)", ready.read_text()
                if emacsclient:
                    result = subprocess.run(
                        [emacsclient, "--socket-name", sock, "--eval", expression],
                        check=True, capture_output=True, text=True, timeout=6,
                    )
                    assert result.stdout.strip() == "daemon-ok", result
                if not foreground:
                    # A second launcher must fail without disrupting the owner.
                    second = subprocess.run(
                        [binary, option, "--no-site-file", "--init-directory", str(root)],
                        cwd=root, env={**os.environ, "HOME": str(root)},
                        stdin=subprocess.DEVNULL, stdout=log, stderr=log, timeout=18,
                    )
                    assert second.returncode == 1, second.returncode
                    assert evaluate(sock, "'still-running") == "still-running"
                if shutdown == "signal":
                    assert foreground and child_pid == editor.pid
                    editor.send_signal(signal.SIGTERM)
                else:
                    evaluate(sock, "(kill-emacs 0)")
                wait_for(lambda: not sock.exists(), "socket cleanup")
                assert stopped.read_text() == str(child_pid)
                if foreground:
                    code = signal.SIGTERM if shutdown == "signal" else 0
                    assert editor.wait(timeout=4) == code, editor.returncode
                else:
                    wait_for(lambda: process_gone(child_pid), "daemon exit")
            except BaseException:
                log.seek(0)
                sys.stderr.write(log.read(64 * 1024).decode(errors="replace"))
                raise
            finally:
                # The external guard also tracks the daemon's separate session.
                if sock.is_socket():
                    try:
                        evaluate(sock, "(kill-emacs 0)")
                    except (OSError, RuntimeError):
                        pass
                if editor.poll() is None:
                    editor.kill()
                    editor.wait(timeout=3)


if __name__ == "__main__":
    check(*sys.argv[1:])
