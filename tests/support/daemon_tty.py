"""Edit and save through two real emacsclient connections on macOS PTYs."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import termios

from daemon_server import evaluate, wait_for

TERMINAL_REPLIES = {
    b"\x1b[>0c": b"\x1b[>0;390;0c",
    b"\x1b[c": b"\x1b[?1;2c",
    b"\x1b[>0q": b"\x1bP>|XTerm(390)\x1b\\",
    b"\x1b]10;?\x1b\\": b"\x1b]10;rgb:eeee/eeee/eeee\x1b\\",
    b"\x1b]11;?\x1b\\": b"\x1b]11;rgb:1111/1111/1111\x1b\\",
}
TERMINAL_QUERY = re.compile(b"|".join(map(re.escape, TERMINAL_REPLIES)))
QUERY_OVERLAP = max(map(len, TERMINAL_REPLIES)) - 1


def answer_terminal_queries(master, tail, chunk, active):
    data = tail + chunk
    last_end = 0
    for query in TERMINAL_QUERY.finditer(data):
        if active:
            os.write(master, TERMINAL_REPLIES[query[0]])
        last_end = query.end()
    return data[max(last_end, len(data) - QUERY_OVERLAP):]


def controlling_terminal():
    os.setsid()
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


class Client:
    def __init__(self, cleanup, command, root, env, number, rows, cols):
        self.file = root / f"tty-{number}.txt"
        self.initial = f"terminal-{number}\n"
        self.file.write_text(self.initial)
        self.master, self.slave = pty.openpty()
        cleanup.callback(os.close, self.slave)
        cleanup.callback(os.close, self.master)
        self.resize(rows, cols)
        self.original_termios = termios.tcgetattr(self.slave)
        self.capture = bytearray()
        self.query_tail = b""
        self.proc = subprocess.Popen(
            [*command, "--tty", self.file],
            cwd=root, env=env, stdin=self.slave, stdout=self.slave, stderr=self.slave,
            preexec_fn=controlling_terminal,
        )
        cleanup.callback(stop, self.proc)

    def resize(self, rows, cols):
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    def drain(self):
        while select.select([self.master], [], [], 0)[0]:
            try:
                chunk = os.read(self.master, 8192)
            except OSError as exc:
                if exc.errno == errno.EIO:
                    break
                raise
            if not chunk:
                break
            self.capture.extend(chunk)
            self.answer_queries(chunk)
            if len(self.capture) > 128 * 1024:
                del self.capture[:-64 * 1024]

    def answer_queries(self, chunk):
        self.query_tail = answer_terminal_queries(
            self.master, self.query_tail, chunk, self.proc.poll() is None
        )

    def ready(self):
        assert self.proc.poll() is None, self.proc.returncode
        return self.initial.strip().encode() in self.capture

    def finished(self):
        return self.proc.poll() is not None

    def check_restored(self):
        assert self.proc.returncode == 0
        self.drain()
        assert b"\x1b[?1049l" in self.capture
        if b"\x1b[?2004h" in self.capture:
            assert b"\x1b[?2004l" in self.capture
        try:
            restored = termios.tcgetattr(self.slave)
        except termios.error as exc:
            # Darwin can revoke a controlling slave when its session exits.
            assert exc.args[0] == errno.ENOTTY, exc
        else:
            assert restored == self.original_termios

    @property
    def frame(self):
        return f'(qa-tty-frame "{self.file.name}")'


def stop(proc):
    if proc.poll() is None:
        proc.kill()
        proc.wait(timeout=3)


def check_keymaps(query, first, second):
    assert query(fr'''(let* ((a {first.frame}) (b {second.frame})
                (input-a (with-selected-frame a input-decode-map))
                (input-b (with-selected-frame b input-decode-map))
                (local-a (with-selected-frame a local-function-key-map))
                (local-b (with-selected-frame b local-function-key-map))
                (override (make-sparse-keymap))
                (temporary (make-sparse-keymap))
                (sequence "\e[A"))
           (and (not (eq input-a input-b))
                (not (eq local-a local-b))
                (with-selected-frame a
                  (define-key input-decode-map sequence [f9])
                  (define-key input-decode-map "\e[61~" [f9])
                  (let ((original overriding-terminal-local-map))
                    (unwind-protect
                        (progn
                          (set-default 'overriding-terminal-local-map override)
                          (and (eq overriding-terminal-local-map override)
                               (with-selected-frame b
                                 (not (eq overriding-terminal-local-map override)))))
                      (setq overriding-terminal-local-map original))))
                (with-selected-frame a
                  (let ((input-decode-map temporary))
                    (set-default-toplevel-value 'input-decode-map input-a)
                    (and (eq (default-value 'input-decode-map) temporary)
                         (eq (default-toplevel-value 'input-decode-map) input-a)
                         (progn (select-frame b)
                                (eq (default-value 'input-decode-map) input-b)))))
                (with-selected-frame a
                  (and (eq input-decode-map input-a)
                       (equal (lookup-key input-decode-map sequence) [f9])))
                (with-selected-frame b
                  (and (eq input-decode-map input-b)
                       (not (equal (lookup-key input-decode-map sequence) [f9]))
                       (not (lookup-key input-decode-map "\e[61~"))))))''') == "t"

    for client, sequence, command in (
        (first, b"\x1b[A", "decoded"),
        (first, b"\x1b[61~", "decoded"),
        (second, b"\x1bOA", "arrow"),
    ):
        query("(setq qa-tty-commands nil)")
        os.write(client.master, sequence)
        name = os.ttyname(client.slave)
        wait_for(lambda: query(f'''(equal qa-tty-commands '(({command} "{name}" nil)))''') == "t",
                 f"terminal-local escape sequence {sequence!r}")


def check_bracketed_paste(query, clients):
    text = "日本語\nsecond line"
    previous = "prior kill"
    for client, store in zip(clients, (True, False), strict=True):
        setting = "t" if store else "nil"
        assert query(f'''(with-selected-frame {client.frame}
                          (setq xterm-store-paste-on-kill-ring {setting}
                                kill-ring (list "{previous}")
                                kill-ring-yank-pointer kill-ring)
                          (goto-char (point-max))
                          'ready)''') == "ready"
        os.write(client.master, b"\x1b[200~" + text.replace("\n", "\r").encode() + b"\x1b[201~")
        expected = json.dumps(client.initial + text, ensure_ascii=False)
        expected_kill = json.dumps(text if store else previous, ensure_ascii=False)
        wait_for(lambda: query(f'''(with-current-buffer "{client.file.name}"
                          (and (equal (buffer-string) {expected})
                               (equal (car kill-ring) {expected_kill})))''') == "t",
                 "bracketed paste and kill ring")
        initial = json.dumps(client.initial)
        query(f'''(with-current-buffer "{client.file.name}"
                   (erase-buffer) (insert {initial}) (set-buffer-modified-p nil))''')


def check(binary, emacsclient):
    with tempfile.TemporaryDirectory(prefix="remacs-daemon-tty-", dir="/tmp") as scratch:
        root = Path(scratch)
        address = root / "tty-qa"
        env = {**os.environ, "HOME": scratch, "TERM": "xterm-256color", "LC_ALL": "en_US.UTF-8"}
        with (root / "startup.log").open("w+b") as log, ExitStack() as cleanup:
            server = subprocess.Popen(
                [binary, "-Q", "--fg-daemon=tty-qa", "--init-directory", scratch, "--eval",
                 "(progn (setq server-socket-dir user-emacs-directory server-use-tcp nil "
                 "make-backup-files nil) "
                 "(defvar qa-tty-commands nil) "
                 "(defun qa-tty-command (action) "
                 "(push (list action (terminal-name) current-prefix-arg) qa-tty-commands)) "
                 "(global-set-key (kbd \"C-c v\") "
                 "(lambda () (interactive) (qa-tty-command 'sequence))) "
                 "(global-set-key (kbd \"b\") "
                 "(lambda () (interactive) (qa-tty-command 'standalone))) "
                 "(global-set-key [f9] (lambda () (interactive) (qa-tty-command 'decoded))) "
                 "(global-set-key [up] (lambda () (interactive) (qa-tty-command 'arrow))) "
                 "(defun qa-tty-frame (name) "
                 "(car (filtered-frame-list (lambda (f) "
                 "(equal name (buffer-name (window-buffer (frame-selected-window f)))))))))"],
                cwd=root, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
            )
            cleanup.callback(stop, server)
            clients = []

            def wait_with_pty_output(predicate, description, timeout=8):
                def ready():
                    for client in clients:
                        client.drain()
                    return predicate()
                wait_for(ready, description, timeout)

            def while_draining(operation, *args):
                # GNU can wait for a PTY's output queue before servicing
                # the Unix socket. Keep draining all displays meanwhile.
                with ThreadPoolExecutor(max_workers=1) as executor:
                    result = executor.submit(operation, *args)
                    wait_with_pty_output(result.done, "daemon evaluation")
                    return result.result()

            def query(expression):
                return while_draining(evaluate, address, expression)

            try:
                wait_for(lambda: address.is_socket() or server.poll() is not None, "daemon socket", 28)
                assert server.poll() is None, server.returncode
                architecture = os.environ.get("REMACS_DAEMON_TEST_ARCH")
                if architecture:
                    assert query(f'(string-prefix-p "{architecture}-" system-configuration)') == "t"
                for n, (rows, cols) in enumerate(((21, 73), (29, 91)), 1):
                    client = Client(cleanup, [emacsclient, "-s", address], root, env, n, rows, cols)
                    clients.append(client)
                    wait_with_pty_output(client.ready, f"terminal {n} to display its file", 20)
                    assert not termios.tcgetattr(client.slave)[3] & (termios.ICANON | termios.ECHO)
                    info = query(f'''(let* ((f {client.frame}) (tty (frame-terminal f)))
                              (list (terminal-name tty) (tty-type tty) (terminal-live-p tty)
                                    (eq (tty-top-frame tty) f)
                                    (eq tty (frame-terminal terminal-frame))
                                    (frame-total-lines f) (frame-total-cols f)))''')
                    expected = f'("{os.ttyname(client.slave)}" "xterm-256color" t t nil {rows} {cols})'
                    assert info == expected, (info, expected)
                first, second = clients
                ready = root / "resize-wait-ready"
                result = root / "resize-wait-result"
                query(f"""(global-set-key (kbd "C-c w")
                          (lambda () (interactive)
                            (write-region "ready" nil {json.dumps(str(ready))} nil 'silent)
                            (sleep-for 2)
                            (write-region (format "%S" (list (frame-total-lines) (frame-total-cols)))
                                          nil {json.dumps(str(result))} nil 'silent)))""")
                os.write(first.master, b"\x03w")
                wait_with_pty_output(ready.exists, "client sleep started")
                first.resize(26, 84)
                wait_with_pty_output(lambda: result.exists() and result.stat().st_size, "client sleep ended")
                assert result.read_text() == "(26 84)", result.read_text()
                first.resize(21, 73)
                for inherit, text in (("nil", "paste"), ("t", "日")):
                    paste_ready = root / f"paste-wait-ready-{inherit}"
                    paste_result = root / f"paste-wait-result-{inherit}"
                    sequence = "\x1b[200~" + text + "\x1b[201~"
                    query(f"""(global-set-key (kbd "C-c w")
                              (lambda () (interactive)
                                (write-region "ready" nil {json.dumps(str(paste_ready))} nil 'silent)
                                (let ((waited (sit-for 5)) events)
                                  (dotimes (_ {len(sequence)})
                                    (push (read-event nil {inherit} 0.5) events))
                                  (write-region (prin1-to-string (cons waited (nreverse events)))
                                                nil {json.dumps(str(paste_result))} nil 'silent))))""")
                    os.write(first.master, b"\x03w")
                    wait_with_pty_output(paste_ready.exists, "client waiting for paste")
                    os.write(first.master, sequence.encode())
                    wait_with_pty_output(lambda: paste_result.exists() and paste_result.stat().st_size,
                                         "client read paste delimiters")
                    expected = "(nil " + " ".join(str(ord(char)) for char in sequence) + ")"
                    assert paste_result.read_text() == expected, paste_result.read_text()
                assert query("(set-input-interrupt-mode nil)") == "nil"
                assert query("(car (current-input-mode))") == "nil"
                assert query("(set-input-interrupt-mode t)") == "nil"
                assert query("(car (current-input-mode))") == "t"
                assert query(f"(set-output-flow-control t (frame-terminal {first.frame}))") == "nil"
                assert termios.tcgetattr(first.slave)[0] & termios.IXON
                assert not termios.tcgetattr(second.slave)[0] & termios.IXON
                assert query(f"""(list (with-selected-frame {first.frame} (nth 1 (current-input-mode)))
                                        (with-selected-frame {second.frame} (nth 1 (current-input-mode))))""") == "(t nil)"
                assert query(f"(set-output-flow-control nil {first.frame})") == "nil"
                assert not termios.tcgetattr(first.slave)[0] & termios.IXON
                assert query(f"(set-input-meta-mode t (frame-terminal {first.frame}))") == "nil"
                assert query(f"(set-input-meta-mode 'encoded {second.frame})") == "nil"
                assert query(f"""(list (with-selected-frame {first.frame} (nth 2 (current-input-mode)))
                                        (with-selected-frame {second.frame} (nth 2 (current-input-mode))))""") == "(t encoded)"
                # An explicit target saves its own Meta mode even when
                # another terminal is selected.
                assert query(f"""(with-selected-frame {first.frame}
                                  (let ((target (frame-terminal {second.frame})))
                                    (set-keyboard-coding-system 'iso-2022-jp target)
                                    (set-input-meta-mode 'encoded target)
                                    (set-keyboard-coding-system 'utf-8 target)
                                    (terminal-parameter target 'keyboard-coding-saved-meta-mode)))""") == "(encoded)"
                assert query(f"""(with-selected-frame {first.frame}
                                  (set-keyboard-coding-system 'iso-2022-jp {second.frame})
                                  (list (nth 2 (current-input-mode))
                                        (with-selected-frame {second.frame} (nth 2 (current-input-mode)))))""") == "(t encoded)"
                assert query(f"(set-keyboard-coding-system 'utf-8 {second.frame})") == "utf-8-unix"
                for client in clients:
                    assert query(f"(set-input-meta-mode 8 {client.frame})") == "nil"
                gui = os.environ.get("REMACS_DAEMON_TEST_MIXED") == "1"
                if gui:
                    from daemon_gui import native_window_ids, native_windows, open_frame

                    assert native_windows(server.pid) == 0
                    while_draining(open_frame, address, "QA mixed")
                    gui_frame = "(car (filtered-frame-list #'display-graphic-p))"
                    window_id_form = f"(frame-parameter {gui_frame} 'outer-window-id)"
                    frame_window_id = None

                    def gui_window_ready():
                        nonlocal frame_window_id
                        reported_id = query(window_id_form)
                        if reported_id == "nil":
                            return False
                        frame_window_id = int(reported_id)
                        return frame_window_id in native_window_ids(server.pid, onscreen=True)

                    wait_with_pty_output(gui_window_ready, "AppKit window")
                assert query(f'''(let ((one (frame-terminal {first.frame}))
                                                   (two (frame-terminal {second.frame})))
                                             (set-terminal-parameter one 'qa-client 'one)
                                             (list (terminal-parameter one 'qa-client)
                                                   (terminal-parameter two 'qa-client)))''') == "(one nil)"
                assert query(f'''(let ((first {first.frame}) (second {second.frame}))
                                  (with-selected-frame first
                                    (list (equal (mapcar #'window-frame (window-list-1 nil 'nomini 'visible))
                                                 (list first))
                                          (not (null (memq second
                                                          (mapcar #'window-frame
                                                                  (window-list-1 nil 'nomini t))))))))''') == "(t t)"
                color_query = f"""(mapcar (lambda (frame)
                    (let ((cells (tty-display-color-cells frame)))
                      (and (> cells 0)
                           (= cells (display-color-cells frame))
                           (= cells (display-color-cells (frame-terminal frame))))))
                  (list {first.frame} {second.frame}))"""
                assert query(color_query) == "(t t)"
                assert query(f"""(mapcar (lambda (frame)
                    (display-supports-face-attributes-p '(:underline t) frame))
                  (list {first.frame} {second.frame}))""") == "(t t)"
                assert query(f"""(progn
                    (tty-no-underline (frame-terminal {first.frame}))
                    (mapcar (lambda (frame)
                        (display-supports-face-attributes-p '(:underline t) frame))
                      (list {first.frame} {second.frame})))""") == "(nil t)"
                assert query(f"""(progn
                    (set-frame-parameter {first.frame} 'tty-color-mode 8)
                    (set-frame-parameter {second.frame} 'tty-color-mode 'never)
                    (send-string-to-terminal "QA-COLORS-BEGIN" {first.frame})
                    (send-string-to-terminal "QA-COLORS-BEGIN" {second.frame})
                    (redisplay t)
                    (mapcar (lambda (frame)
                              (list (tty-display-color-cells frame)
                                    (display-color-cells (frame-terminal frame))))
                            (list {first.frame} {second.frame})))""") == "((8 8) (0 0))"

                def color_output(client):
                    return client.capture.partition(b"QA-COLORS-BEGIN")[2]

                wait_with_pty_output(lambda: all(
                    client.file.name.encode() in color_output(client) for client in clients
                ), "independent terminal color redisplay")
                assert re.search(rb"\x1b\[3[0-7]m", color_output(first))
                assert not re.search(rb"\x1b\[(?:38|48);[25];", color_output(first))
                assert not re.search(
                    rb"\x1b\[(?:[34][0-7]m|(?:38|48);[25];)", color_output(second)
                )
                assert query(f"""(progn
                    (set-frame-parameter {first.frame} 'tty-color-mode 0)
                    (set-frame-parameter {second.frame} 'tty-color-mode 0)
                    nil)""") == "nil"
                termscript = root / "client-termscript"
                assert query(f"""(progn
                    (with-selected-frame {first.frame}
                      (open-termscript {json.dumps(str(termscript))}))
                    (send-string-to-terminal "bell-start" {first.frame})
                    (with-selected-frame {first.frame} (let ((visible-bell nil)) (ding)))
                    (send-string-to-terminal "recorded client" {first.frame})
                    (send-string-to-terminal "other client" {second.frame})
                    (with-selected-frame {first.frame} (open-termscript nil))
                    (send-string-to-terminal "closed client" {first.frame}))""") == "nil"
                recorded = termscript.read_bytes()
                assert b"bell-start\x07recorded client" in recorded, repr(recorded[-300:])
                assert b"other client" not in recorded and b"closed client" not in recorded
                first.resize(25, 82)
                wait_for(lambda: query(f'''(let ((f {first.frame}))
                         (list (frame-total-lines f) (frame-total-cols f)))''') == "(25 82)", "PTY resize")

                # Exercise the device APIs independently of emacsclient's
                # job control forwarding, covered by daemon_tty_suspend.py.
                assert query(f"""(let ((suspend-tty-functions nil))
                    (suspend-tty {first.frame})
                    (list (frame-visible-p {first.frame}) (frame-visible-p {second.frame})))""") == "(nil t)"
                first.resize(27, 83)
                assert query(f"""(let* (geometry
                    (resume-tty-functions (list (lambda (_)
                      (setq geometry (list (frame-total-lines {first.frame})
                                           (frame-total-cols {first.frame})))))))
                    (resume-tty {first.frame})
                    (list (frame-visible-p {first.frame}) (frame-visible-p {second.frame}) geometry))""") == "(t t (27 83))"
                check_keymaps(query, first, second)
                check_bracketed_paste(query, clients)
                def focus_states():
                    return query(f'''(mapcar (lambda (frame)
                                      (list (eq (tty-top-frame frame) frame)
                                            (terminal-parameter frame 'tty-focus-state)
                                            (frame-focus-state frame)))
                                    (list {first.frame} {second.frame}))''')

                for client, notification, expected in (
                    (first, b"\x1b[I", "((t focused t) (t nil unknown))"),
                    (second, b"\x1b[I", "((t focused t) (t focused t))"),
                    (first, b"\x1b[O", "((t defocused nil) (t focused t))"),
                ):
                    os.write(client.master, notification)
                    wait_with_pty_output(lambda: focus_states() == expected, "independent terminal focus")

                first_name, second_name = [os.ttyname(client.slave) for client in clients]

                def wait_for_key(code):
                    expression = "(let ((keys (recent-keys))) (and (> (length keys) 0) (aref keys (1- (length keys)))))"
                    wait_for(lambda: query(expression) == str(code), f"input key {code}")

                for prefix, code, key, action, second_arg in (
                    (b"\x03", 3, b"v", "sequence", "nil"),
                    (b"\x15", 21, b"b", "standalone", "(4)"),
                ):
                    query("(setq qa-tty-commands nil)")
                    os.write(first.master, prefix)
                    wait_for_key(code)
                    os.write(second.master, b"b")
                    separate = f'(standalone "{second_name}" {second_arg})'
                    wait_for(lambda: query("qa-tty-commands") == f"({separate})", "second terminal command")
                    os.write(first.master, key)
                    resumed = f'({action} "{first_name}" nil)'
                    wait_for(lambda: query("qa-tty-commands") == f"({resumed} {separate})", "first terminal command")

                additions = ((first, "あい!", "iso-2022-jp", "iso2022_jp"),
                             (second, "入力-2", "utf-8", "utf-8"))
                for client, _, coding, _ in additions:
                    assert query(f'''(with-selected-frame {client.frame}
                                      (set-keyboard-coding-system '{coding})
                                      (set-terminal-coding-system '{coding})
                                      (with-current-buffer (window-buffer (selected-window))
                                        (goto-char (point-max)))
                                      'ready)''') == "ready"
                for n, (client, addition, _, encoding) in enumerate(additions, 1):
                    os.write(client.master, addition.encode(encoding))
                    expected = json.dumps(addition, ensure_ascii=False)
                    wait_for(lambda: query(f'''(with-current-buffer
                                 (window-buffer (frame-selected-window {client.frame}))
                               (string-suffix-p {expected} (buffer-string)))''') == "t",
                             f"terminal {n} keyboard coding")
                    wait_with_pty_output(lambda: addition.encode(encoding) in client.capture,
                                         f"terminal {n} display coding")

                disconnected = Client(cleanup, [emacsclient, "-s", address], root, env, 3, 24, 80)
                clients.append(disconnected)
                wait_with_pty_output(disconnected.ready, "third terminal to display its file", 20)
                unwound, surviving = root / "disconnected-read", root / "surviving-read"
                query(f"""(progn
                          (global-set-key (kbd "C-c w") (lambda () (interactive)
                            (unwind-protect
                                (read-string "QA-DISCONNECT>")
                              (write-region "unwound" nil {json.dumps(str(unwound))} nil 'silent))))
                          (global-set-key (kbd "C-c z") (lambda () (interactive)
                            (let ((text (read-string "QA-SURVIVING>")))
                              (write-region text nil {json.dumps(str(surviving))} nil 'silent)))))""")
                os.write(disconnected.master, b"\x03w")
                wait_with_pty_output(lambda: b"QA-DISCONNECT>" in disconnected.capture,
                                     "minibuffer on the terminal being disconnected")
                # Replacing the descriptor closes the PTY master while
                # keeping the cleanup callback's descriptor valid.
                with open(os.devnull, "rb") as replacement:
                    os.dup2(replacement.fileno(), disconnected.master)
                clients.remove(disconnected)
                wait_with_pty_output(lambda: unwound.exists() and unwound.stat().st_size,
                                     "disconnected terminal's read to unwind")
                os.write(second.master, b"\x03z")
                wait_with_pty_output(lambda: b"QA-SURVIVING>" in second.capture,
                                     "minibuffer on the remaining terminal")
                os.write(second.master, b"ok\r")
                wait_with_pty_output(lambda: surviving.exists() and surviving.stat().st_size,
                                     "remaining terminal's read to finish")
                assert surviving.read_text() == "ok", surviving.read_text()

                for n, (client, addition, _, _) in enumerate(additions, 1):
                    os.write(client.master, b"\x18\x13\x18#")
                    wait_with_pty_output(client.finished, f"terminal {n} to save and finish", 10)
                    assert client.file.read_text() == client.initial + addition + "\n"
                    client.check_restored()
                    assert query(f"(null {client.frame})") == "t"

                if gui:
                    assert query("(mapcar #'window-system (frame-list))") == "(ns nil)"
                    assert query(window_id_form) == str(frame_window_id)
                    assert frame_window_id in native_window_ids(server.pid, onscreen=True)
                    query(f"(delete-frame {gui_frame})")
                    wait_with_pty_output(
                        lambda: frame_window_id not in native_window_ids(server.pid),
                        "AppKit close",
                    )
                assert query("(eq terminal-frame (car (frame-list)))") == "t"
                assert query("(length (frame-list))") == "1"
                query("(kill-emacs 0)")
                assert server.wait(timeout=6) == 0 and not address.exists()
            except BaseException:
                log.seek(0)
                sys.stderr.write(log.read(16384).decode(errors="replace"))
                for client in clients:
                    client.drain()
                    print(f"{client.file.name}: {bytes(client.capture[-600:])!r}", file=sys.stderr)
                raise


if __name__ == "__main__":
    client = sys.argv[2] if len(sys.argv) > 2 else shutil.which("emacsclient")
    if not client:
        raise SystemExit("Set REMACS_EMACSCLIENT or add GNU emacsclient to PATH")
    check(str(Path(sys.argv[1]).resolve()), client)
