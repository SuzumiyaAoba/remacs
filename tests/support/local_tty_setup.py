"""Exercise terminal initialization and raw xterm input on a private PTY."""

import errno
import fcntl
import os
from pathlib import Path
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time

from daemon_tty import answer_terminal_queries

CSI_SEQUENCE = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]")


INIT = r''';;; -*- lexical-binding: t; -*-
(when (getenv "QA_LOCAL_LATE_REPLY")
  (setq xterm-query-timeout 0.14 xterm-query-redisplay-timeout 0.03))
(defvar qa-tty-startup '(init))
(add-hook 'after-init-hook (lambda () (push 'after qa-tty-startup)))
(add-hook 'tty-setup-hook
  (lambda ()
    (push 'tty qa-tty-startup)
    (let ((reply (getenv "QA_LOCAL_LATE_REPLY")))
      (when reply
        (let ((handler (symbol-function 'xterm--primary-da-handler)))
          (fset 'xterm--primary-da-handler
                (lambda ()
                  (funcall handler)
                  (write-region "handled" nil reply nil 'silent))))))
    (define-key input-decode-map "\e[A" [f9])
    (define-key input-decode-map "\e[61~"
      (lambda (prompt)
        (write-region (format "%S\n" (list prompt current-key-remap-sequence))
                      nil (getenv "QA_LOCAL_TRANSLATIONS") t 'silent)
        [3]))
    (setq xterm-store-paste-in-kill-ring t)
    (xterm--init-bracketed-paste-mode)))
(global-set-key [f9]
  (lambda () (interactive)
    (write-region (prin1-to-string (list (this-command-keys-vector) last-command-event)) nil
                  (getenv "QA_LOCAL_ARROW") nil 'silent)))
(global-set-key (kbd "C-c u")
  (lambda () (interactive)
    (write-region (prin1-to-string (list (this-command-keys-vector) (this-single-command-raw-keys)))
                  nil (getenv "QA_LOCAL_PREFIX") nil 'silent)))
(global-set-key (kbd "C-c v")
  (lambda () (interactive)
    (write-region (car kill-ring) nil (getenv "QA_LOCAL_PASTE") nil 'silent)))
(global-set-key (kbd "C-c w")
  (lambda ()
    (interactive)
    (let* ((first (selected-frame))
           (second (make-frame))
           (third (make-frame))
           (checks (list (eq (selected-frame) third)
                         (equal (frame-list) (list third second first))
                         (equal (visible-frame-list) (list first second third))
                         (eq (next-frame first) third)
                         (eq (previous-frame first) second))))
      (select-frame second)
      (select-frame third)
      (delete-frame third t)
      (setq checks (append checks (list (eq (selected-frame) second))))
      (delete-frame second t)
      (write-region (prin1-to-string checks) nil (getenv "QA_LOCAL_FRAME_NAVIGATION") nil 'silent))))
(global-set-key (kbd "C-c a")
  (lambda ()
    (interactive)
    (let ((frame (selected-frame)))
      (write-region (prin1-to-string
                     (list (eq (tty-top-frame) frame)
                           (eq (tty-top-frame (frame-terminal frame)) frame)
                           (terminal-parameter frame 'tty-focus-state)
                           (frame-focus-state frame)))
                    nil (getenv "QA_LOCAL_FRAME_FOCUS") nil 'silent))))
(defvar qa-local-redisplay-ran nil)
(defun qa-local-pre-redisplay (_window) (setq qa-local-redisplay-ran t))
(global-set-key (kbd "C-c r")
  (lambda () (interactive)
    (let ((pre-redisplay-functions '(qa-local-pre-redisplay)))
      (switch-to-buffer (get-buffer-create " Redisplay TTY Fixture"))
      (insert "redisplay tty fixture text\n")
      (let ((state (list (redisplay) qa-local-redisplay-ran
                         (let ((executing-kbd-macro "x")) (redisplay)))))
        (write-region (prin1-to-string state) nil (getenv "QA_LOCAL_REDISPLAY") nil 'silent)))
    (kill-emacs 0)))
(defun qa-local-menu-report ()
  (interactive)
  (let ((root (frame-root-window)))
    (write-region
     (prin1-to-string
      (list menu-bar-mode (frame-parameter nil 'menu-bar-lines)
            (frame-height) (frame-text-lines) (frame-total-lines)
            (window-top-line root) (window-pixel-top root) (window-body-height root)
            (menu-bar-menu-at-x-y 0 0) (menu-bar-menu-at-x-y 4 0)
            (menu-bar-menu-at-x-y 5 0)))
     nil (getenv "QA_LOCAL_MENU") nil 'silent)))
(global-set-key (kbd "C-c m") #'qa-local-menu-report)
(global-set-key (kbd "C-c o") (lambda () (interactive) (menu-bar-mode -1)))
(global-set-key (kbd "C-c p")
  (lambda () (interactive) (set-frame-parameter nil 'menu-bar-lines 2)))
(defun qa-local-popup-result (result)
  (write-region result nil (getenv "QA_LOCAL_POPUP") nil 'silent))
(defun qa-local-popup-first () (interactive) (qa-local-popup-result "first"))
(defun qa-local-popup-second () (interactive) (qa-local-popup-result "second"))
(defun qa-local-popup-edit () (interactive) (qa-local-popup-result "edit"))
(defun qa-local-popup-install ()
  (interactive)
  (define-key global-map [menu-bar file]
    '("File" keymap "File" (first menu-item "Choose fixture first" qa-local-popup-first)
                          (second menu-item "Choose fixture second" qa-local-popup-second)))
  (define-key global-map [menu-bar edit]
    '("Edit" keymap "Edit" (edit menu-item "Choose fixture edit" qa-local-popup-edit)))
  (define-key tty-menu-navigation-map "j" 'tty-menu-next-item))
(defun qa-local-popup-direct ()
  (interactive)
  (qa-local-popup-result
   (prin1-to-string
    (x-popup-menu (list '(2 3) (selected-frame))
                  (lookup-key global-map [menu-bar file])))))
(global-set-key (kbd "C-c f") #'qa-local-popup-install)
(global-set-key (kbd "C-c d") #'qa-local-popup-direct)
(global-set-key (kbd "C-c q") (lambda () (interactive) (qa-local-popup-result "cancelled")))
(global-set-key (kbd "C-c t")
  (lambda ()
    (interactive)
    (setq tab-bar-show t)
    (tab-bar-mode 1)
    (tab-bar-rename-tab "FixtureTab")))
(global-set-key (kbd "C-c b") (lambda () (interactive) (tab-bar-mode -1)))
(defun qa-local-keyboard-coding (coding)
  (set-keyboard-coding-system coding)
  (set-terminal-coding-system coding)
  (goto-char (point-max))
  (write-region (symbol-name (keyboard-coding-system)) nil (getenv "QA_LOCAL_CODING") nil 'silent))
(global-set-key (kbd "C-c l") (lambda () (interactive) (qa-local-keyboard-coding 'iso-latin-1)))
(global-set-key (kbd "C-c e") (lambda () (interactive) (qa-local-keyboard-coding 'iso-latin-9)))
(global-set-key (kbd "C-c j") (lambda () (interactive) (qa-local-keyboard-coding 'japanese-shift-jis)))
(global-set-key (kbd "C-c n") (lambda () (interactive) (qa-local-keyboard-coding 'japanese-iso-8bit)))
(global-set-key (kbd "C-c i") (lambda () (interactive) (qa-local-keyboard-coding 'iso-2022-jp)))
(global-set-key (kbd "C-c k") (lambda () (interactive) (qa-local-keyboard-coding 'utf-8)))
'''

STARTED = r'''
(write-region
 (prin1-to-string
  (list (reverse qa-tty-startup) (terminal-parameter nil 'terminal-initted)
        (lookup-key input-decode-map "\e[A") site-run-file))
 nil (getenv "QA_LOCAL_STARTED") nil 'silent)
'''


def run(binary, late_reply):
    with tempfile.TemporaryDirectory(prefix="remacs-local-setup-", dir="/tmp") as scratch:
        root = Path(scratch)
        started, arrow, paste, file = (root / name for name in ("start", "arrow", "paste", "local.txt"))
        translations, prefix = root / "translations", root / "prefix"
        reply = root / "reply"
        coding, menu, popup = root / "coding", root / "menu", root / "popup"
        redisplay = root / "redisplay"
        navigation = root / "navigation"
        focus = root / "focus"
        (root / "init.el").write_text(INIT)
        file.write_text("file\n")
        env = {
            **os.environ, "HOME": scratch, "TERM": "xterm-256color", "LC_ALL": "en_US.UTF-8",
            "QA_LOCAL_STARTED": str(started), "QA_LOCAL_ARROW": str(arrow), "QA_LOCAL_PASTE": str(paste),
            "QA_LOCAL_TRANSLATIONS": str(translations), "QA_LOCAL_PREFIX": str(prefix),
            "QA_LOCAL_CODING": str(coding), "QA_LOCAL_MENU": str(menu), "QA_LOCAL_POPUP": str(popup),
            "QA_LOCAL_REDISPLAY": str(redisplay),
            "QA_LOCAL_FRAME_NAVIGATION": str(navigation),
            "QA_LOCAL_FRAME_FOCUS": str(focus),
        }
        if late_reply:
            env["QA_LOCAL_LATE_REPLY"] = str(reply)
        else:
            env.pop("QA_LOCAL_LATE_REPLY", None)
        if os.getsid(0) != os.getpid():
            os.setsid()
        signal.signal(signal.SIGHUP, signal.SIG_IGN)
        master, slave = pty.openpty()
        editor = None
        output = bytearray()
        query_tail = b""

        def drain(wait):
            nonlocal query_tail
            if not select.select([master], [], [], wait)[0]:
                return False
            try:
                chunk = os.read(master, 8192)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                return False
            if not chunk:
                return False
            query_tail = answer_terminal_queries(
                master, query_tail, chunk, not late_reply and editor.poll() is None
            )
            output.extend(chunk)
            del output[:-65536]
            return True

        def await_event(predicate, description, seconds=6):
            deadline = time.monotonic() + seconds
            while not predicate():
                assert editor.poll() is None and time.monotonic() < deadline, (
                    description, editor.returncode, bytes(output[-1500:]),
                )
                drain(0.05)

        try:
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
            cooked = termios.ICANON | termios.ECHO
            original = termios.tcgetattr(slave)[3] & cooked
            editor = subprocess.Popen(
                [binary, "-nw", "--no-site-file", "--init-directory", root, file, "--eval", STARTED],
                cwd=root, env=env, stdin=slave, stdout=slave, stderr=slave,
            )
            await_event(lambda: started.is_file() and started.stat().st_size, "terminal setup", 60)
            assert started.read_text() == "((init after tty) terminal-init-xterm [f9] nil)"
            await_event(lambda: b"\x1b[?2004h" in output, "bracketed paste enable")
            if late_reply:
                os.write(master, b"\x1b[?1;2c")
                await_event(lambda: reply.is_file() and reply.read_text() == "handled", "late xterm reply")
            else:
                for notification, expected in (
                    (b"", "(t t nil unknown)"),
                    (b"\x1b[I", "(t t focused t)"),
                    (b"\x1b[O", "(t t defocused nil)"),
                ):
                    focus.unlink(missing_ok=True)
                    os.write(master, notification + b"\x03a")
                    await_event(lambda: focus.is_file() and focus.stat().st_size, "terminal focus")
                    assert focus.read_text() == expected
                os.write(master, b"\x03w")
                await_event(lambda: navigation.is_file() and navigation.stat().st_size, "terminal frame navigation")
                assert navigation.read_text() == "(t t t t t t)"

                def check_menu(keys, state, first_row):
                    output.clear()
                    menu.unlink(missing_ok=True)
                    os.write(master, keys)
                    await_event(lambda: menu.is_file() and menu.stat().st_size, "terminal menu geometry")
                    assert menu.read_text() == state
                    await_event(
                        lambda: any(
                            CSI_SEQUENCE.sub(b"", row).startswith(first_row)
                            for row in output.split(b"\x1b[1;1H")[1:]
                        ),
                        "terminal first row",
                    )

                check_menu(b"\x03m", "(t 1 23 23 24 1 1 21 file file edit)", b"File Edit Options")
                check_menu(b"\x03o\x03m", "(nil 0 24 24 24 0 0 22 nil nil nil)", b"file")
                check_menu(b"\x03p\x03m", "(nil 1 23 23 24 1 1 21 file file edit)", b"File Edit Options")

                def open_popup(keys=b"\x1b[21~"):
                    output.clear()
                    popup.unlink(missing_ok=True)
                    os.write(master, keys)
                    await_event(lambda: b"Choose fixture second" in output, "open terminal popup")

                def choose_popup(keys, expected):
                    os.write(master, keys)
                    await_event(
                        lambda: popup.is_file() and popup.read_text() == expected,
                        f"terminal popup result {expected}",
                    )

                open_popup(b"\x03f\x1b[21~")
                choose_popup(b"\x1b[B\r", "second")
                open_popup()
                choose_popup(b"j\r", "second")
                open_popup()
                os.write(master, b"\x1b[C")
                await_event(lambda: b"Choose fixture edit" in output, "adjacent terminal popup")
                choose_popup(b"\r", "edit")
                open_popup(b"\x03d")
                choose_popup(b"\r", "(first)")
                open_popup()
                choose_popup(b"\x07\x03q", "cancelled")

                output.clear()
                menu.unlink(missing_ok=True)
                os.write(master, b"\x03t\x03m")
                await_event(lambda: menu.is_file() and menu.stat().st_size, "tab bar geometry")
                assert menu.read_text() == "(nil 1 22 22 24 2 2 20 file file edit)"
                await_event(
                    lambda: any(
                        CSI_SEQUENCE.sub(b"", row).startswith(b"|FixtureTab        x| +")
                        for row in output.split(b"\x1b[2;1H")[1:]
                    ),
                    "tab bar caption below the menu",
                )
                check_menu(b"\x03b\x03m", "(nil 1 23 23 24 1 1 21 file file edit)", b"File Edit Options")
            os.write(master, b"\x1b[A")
            await_event(lambda: arrow.is_file() and arrow.stat().st_size, "remapped Up")
            assert arrow.read_text() == "([f9] f9)"
            os.write(master, b"\x1b[61~u")
            await_event(lambda: prefix.is_file() and prefix.stat().st_size, "translated prefix")
            assert prefix.read_text() == "([3 117] [27 91 54 49 126 117])"
            assert translations.read_text() == "(nil [27 91 54 49 126])\n"
            os.write(master, b"\x1b[200~" + "日本語😀\rsecond ".encode() + b"\x1b[201~")
            os.write(master, b"\x03v\x18\x13")
            await_event(lambda: paste.is_file() and paste.stat().st_size, "paste and kill ring")
            assert paste.read_text() == "日本語😀\nsecond "
            expected_text = "日本語😀\nsecond file\n"
            await_event(lambda: file.read_text() == expected_text, "saved text")
            for key, system, chunks, text in (
                (b"l", "iso-latin-1-unix", (b"latin1[\xe9\xa3]",), "latin1[é£]"),
                (b"e", "iso-latin-9-unix", (b"latin9[\xa4]",), "latin9[€]"),
                (b"j", "japanese-shift-jis-unix", (b"sjis[\x82", b"\xa0\xb1]"), "sjis[あｱ]"),
                (b"n", "japanese-iso-8bit-unix", (b"euc[\xa4", b"\xa2\x8e\xb1\x8f\xb0", b"\xa1]"), "euc[あｱ丂]"),
                (b"i", "iso-2022-jp-unix", (b"iso[\x1b$", b"B$\x22$", b"$\x1b(B]"), "iso[あい]"),
                (b"k", "utf-8-unix", ("utf8[あ]".encode(),), "utf8[あ]"),
            ):
                os.write(master, b"\x03" + key)
                await_event(lambda: coding.is_file() and coding.read_text() == system, system)
                if key == b"l":
                    await_event(lambda: rb"\u65E5\u672C\u8A9E\U01F600" in CSI_SEQUENCE.sub(b"", output),
                                "escaped display of unencodable characters")
                if key == b"i":
                    arrow.unlink()
                    os.write(master, b"\x1b$B\x1b[A\x1b(B")
                    await_event(lambda: arrow.is_file() and arrow.read_text() == "([f9] f9)",
                                "arrow while JIS is designated")
                for chunk in chunks[:-1]:
                    os.write(master, chunk)
                    drain(0.07)
                os.write(master, chunks[-1] + b"\r\x18\x13")
                expected_text += text + "\n"
                await_event(lambda: file.read_text() == expected_text, f"saved {system} input")
                await_event(lambda: b"".join(chunks) in CSI_SEQUENCE.sub(b"", output),
                            f"display bytes in {system}")
            settle_until = time.monotonic() + 0.35
            while time.monotonic() < settle_until:
                drain(0.02)
            output.clear()
            idle_until = time.monotonic() + 0.35
            while time.monotonic() < idle_until:
                drain(0.02)
            assert output.count(b"\x1b[1;1H") <= 2, bytes(output[-1500:])
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 26, 80, 0, 0))
            await_event(lambda: b"\x1b[26;1H" in output, "redraw after terminal resize")
            output.clear()
            os.write(master, b"\x03r")
            await_event(lambda: editor.poll() is not None, "normal exit")
            assert editor.returncode == 0
            while drain(0):
                pass
            assert redisplay.read_text() == "(t t nil)"
            assert b"redisplay tty fixture text" in CSI_SEQUENCE.sub(b"", output)
            assert b"\x1b[?2004l" in output
            assert termios.tcgetattr(slave)[3] & cooked == original
        finally:
            if editor is not None and editor.poll() is None:
                editor.terminate()
                editor.wait(timeout=3)
            os.close(slave)
            os.close(master)


if __name__ == "__main__":
    run(str(Path(sys.argv[1]).resolve()), "--late-reply" in sys.argv[2:])
