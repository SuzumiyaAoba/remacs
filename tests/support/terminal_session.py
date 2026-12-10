#!/usr/bin/env python3
"""Drive an owned terminal editor and report its saved bytes."""
import argparse
import errno
import fcntl
import json
import os
import pty
import re
import select
import signal
import struct
import subprocess
import tempfile
import termios
import time
from pathlib import Path


HIDDEN_LINE_FOLLOW_UP = {
    "elisp-hidden-motion": b"\x10",
    "elisp-hidden-page": b"\x1bv",
    "elisp-hidden-page-repeat": b"\x1bv\x16",
    "elisp-hidden-recenter": b"\x03c",
    "elisp-hidden-page-preserve": b"",
    "elisp-hidden-auto-scroll": b"\x03c",
}


def plain(data):
    data = re.sub(rb"\x1b\].*?(?:\x07|\x1b\\)", b"", data, flags=re.S)
    data = re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", data)
    data = re.sub(rb"\x1b[ -/]+[0-~]", b"", data)
    return data.decode("utf-8", "replace")


def run(binary, case):
    directory = "/tmp" if case in ("unicode-file-completion", "recover-session") else None
    with tempfile.TemporaryDirectory(prefix="remacs-terminal-", dir=directory) as root:
        target = Path(root) / "sample.dat"
        target.write_bytes(b"")
        master, slave = pty.openpty()
        rows, cols = (3, 3) if case == "startup-narrow-tty" else (24, 80)
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

        def setup():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        environment = os.environ.copy()
        environment["TERM"] = "xterm-256color"
        environment.pop("REMACS_NONINTERACTIVE", None)
        if case in ("terminal-hangup", "terminal-termination", "recover-session"):
            environment["HOME"] = root
        editor_arguments = [binary, "-Q", "-nw", str(target)]
        startup_form = '(insert (if noninteractive "wrong-batch" "startup"))'
        if case == "bracketed-paste-macro":
            paste_bytes = "日本語\tline\r\nsecond\n".encode()
            bracketed_paste = b"\x1b[200~" + paste_bytes + b"\x1b[201~"
            macro_events = " ".join(map(str, bracketed_paste))
            editor_arguments += ["--eval", f"""(progn
              (defvar qa-paste-metadata nil)
              (add-hook 'pre-command-hook
                        (lambda ()
                          (when (and (eq this-command 'xterm-paste)
                                     (not executing-kbd-macro))
                            (let* ((recent (recent-keys))
                                   (expected [{macro_events}])
                                   (offset (- (length recent) (length expected))))
                              (setq qa-paste-metadata
                                    (and (eq last-input-event ?~)
                                         (eq last-event-frame (selected-frame))
                                         (equal (this-single-command-raw-keys) [27 91 50 48 48 126])
                                         (eq (car-safe last-command-event) 'xterm-paste)
                                         (equal (this-command-keys-vector) (vector last-command-event))
                                         (>= offset 0)
                                         (equal (substring recent offset) expected)))))))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (insert (if (and qa-paste-metadata (equal last-kbd-macro [{macro_events}]))
                              "raw" "unexpected paste metadata")))))"""]
        elif case in ("isearch-paste-macro", "isearch-paste-binding"):
            search_form = """(progn
              (insert "before 日本語 after")
              (goto-char (point-min))
              (defvar qa-search-end nil)
              (add-hook 'isearch-mode-end-hook
                        (lambda () (push (list (point) isearch-string) qa-search-end)))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (let ((report (list (reverse qa-search-end) last-kbd-macro)))
                    (erase-buffer)
                    (insert (prin1-to-string report))))))"""
            if case == "isearch-paste-binding":
                paste_marker = Path(root) / "search-paste-observed"
                search_form = search_form.replace(
                    "(defvar qa-search-end nil)",
                    """(defvar qa-search-end nil)
                      (define-key isearch-mode-map [xterm-paste]
                        (lambda (event) (interactive "e")
                          (let ((query (condition-case err
                                           (progn (isearch-yank-string "after") isearch-string)
                                         (error err))))
                            (write-region (concat (prin1-to-string (list event query)) "\n")
                                          nil PASTE-MARKER t 'silent))))""",
                ).replace(
                    "PASTE-MARKER", json.dumps(str(paste_marker)),
                )
            editor_arguments += ["--eval", search_form]
        elif case in ("truncated-split-coordinates", "hscroll-split-coordinates",
                      "hscroll-end-coordinates", "hscroll-right-margin", "numbered-split-hit",
                      "numbered-offset-wrap", "numbered-offset-crossing", "numbered-offset-motion"):
            state_form = r"""(progn
              (menu-bar-mode -1)
              SETUP-MOUSE
              (setq truncate-partial-width-windows TRUNCATE-PARTIAL)
              INSERT-TEXT
              (goto-char (point-min))
              (global-set-key (kbd "C-c s")
                (lambda () (interactive)
                  (delete-other-windows)
                  SETUP-NUMBERS
                  (let ((right (split-window-right)))
                    (set-window-buffer right (current-buffer))
                    (set-window-margins right 3 2)
                    (set-window-start right (point-min))
                    SET-RIGHT-SCROLL)
                  SET-LEFT-SCROLL
                  (message "QA-SPLIT")))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (let ((report MAKE-REPORT))
                    (erase-buffer)
                    (insert (prin1-to-string report))))))"""
            insert_text = (
                r'(insert "one\n" (make-string 70 ?x))'
                if case == "hscroll-end-coordinates"
                else r'(dotimes (n 50) (insert (format "%02d %s\n" n (make-string 70 ?x))))'
            )
            offset_case = case in ("numbered-offset-wrap", "numbered-offset-crossing",
                                   "numbered-offset-motion")
            horizontally_scrolled = case != "truncated-split-coordinates" and not offset_case
            setup_numbers = ""
            if case == "hscroll-right-margin":
                setup_mouse = """(xterm-mouse-mode 1)
                  (defvar qa-margin-hit nil)
                  (global-set-key [right-margin mouse-1]
                    (lambda (event) (interactive "e")
                      (let ((pos (event-start event)))
                        (setq qa-margin-hit (list (posn-point pos) (posn-area pos)))
                        (message "QA-MARGIN-HIT"))))"""
                report = """(list qa-margin-hit
                    (mapcar (lambda (column)
                              (let ((hit (posn-at-x-y column 1 (next-window) t)))
                                (list (posn-point hit) (posn-area hit))))
                            '(37 38 39)))"""
            else:
                setup_mouse = ""
                report = """(let ((right (next-window))
                                   (positions '(1 35 39 74 75 100 500 t)))
                    (list (mapcar (lambda (pos) (pos-visible-in-window-p pos nil t)) positions)
                          (mapcar (lambda (pos) (pos-visible-in-window-group-p pos right t))
                                  positions)))"""
            if case == "numbered-split-hit":
                setup_numbers = "(setq-local display-line-numbers t)"
                report = """(let ((right (next-window)))
                    (mapcar (lambda (column)
                              (let ((hit (posn-at-x-y column 1 right t)))
                                (list (posn-point hit) (posn-area hit)
                                      (posn-x-y hit) (posn-object-x-y hit))))
                            '(0 3 4 6 8 12 37 38 39)))"""
            elif offset_case:
                setup_numbers = """(setq-local display-line-numbers t display-line-numbers-offset 100)
                    (goto-char (point-min))
                    (forward-line 7)
                    (narrow-to-region (point) (point-max))
                    (global-set-key (kbd "C-c n")
                      (lambda () (interactive)
                        (setq-local display-line-numbers-offset -100)
                        (message "QA-NEGATIVE")))"""
                report = """(list (pos-visible-in-window-p (point-min) nil t)
                                 (pos-visible-in-window-p (point-min) (next-window) t))"""
                if case in ("numbered-offset-crossing", "numbered-offset-motion"):
                    setup_numbers = setup_numbers.replace("display-line-numbers-offset 100",
                                                          "display-line-numbers-offset 990")
                if case == "numbered-offset-crossing":
                    report = """(let* ((right (next-window))
                                       (start (point-min))
                                       (crossing (save-excursion
                                                   (goto-char start)
                                                   (forward-line 2)
                                                   (point))))
                        (list (pos-visible-in-window-p start right t)
                              (pos-visible-in-window-p crossing right t)
                              (posn-point (posn-at-x-y 7 0 right t))
                              (posn-point (posn-at-x-y 8 6 right t))))"""
                elif case == "numbered-offset-motion":
                    setup_numbers += """
                      (defvar qa-motion nil)
                      (add-hook 'post-command-hook
                                (lambda ()
                                  (when (memq this-command '(next-line previous-line))
                                    (push (list (point) (current-column)) qa-motion))))
                      (global-set-key (kbd "C-c g")
                        (lambda () (interactive)
                          (select-window (next-window))
                          (goto-char (point-min))
                          (forward-line 1)
                          (forward-char 26)
                          (message "QA-POINT")))"""
                    report = "(reverse qa-motion)"
            state_form = (state_form.replace("INSERT-TEXT", insert_text)
                          .replace("TRUNCATE-PARTIAL", "nil" if offset_case else "50")
                          .replace("SETUP-NUMBERS", setup_numbers)
                          .replace("SETUP-MOUSE", setup_mouse)
                          .replace("MAKE-REPORT", report)
                          .replace("SET-RIGHT-SCROLL", "(set-window-hscroll right 12)" if horizontally_scrolled else "")
                          .replace("SET-LEFT-SCROLL", "(set-window-hscroll (selected-window) 8)" if horizontally_scrolled else ""))
            editor_arguments += ["--eval", state_form]
        elif case in ("resize-split-windows", "resize-fixed-window", "resize-too-small",
                      "resize-tiny-minibuffer", "resize-live-minibuffer", "resize-live-wrapped-minibuffer",
                      "resize-live-growing-minibuffer", "resize-live-minibuffer-viewport",
                      "resize-live-minibuffer-cancel"):
            resize_marker = Path(root) / "frame-size"
            measure_marker = Path(root) / "frame-measured"
            state_form = r"""(progn
              (menu-bar-mode -1)
              (dotimes (n 80) (insert (format "%02d %s\n" n (make-string 65 ?x))))
              (goto-char (point-min))
              (defvar qa-layout nil)
              (add-hook 'window-size-change-functions
                        (lambda (frame)
                          (write-region (format "%d %d" (frame-width frame) (frame-height frame))
                                        nil RESIZE-MARKER nil 'silent)))
              (global-set-key (kbd "C-c s")
                (lambda () (interactive)
                  (delete-other-windows)
                  (let* ((left (selected-window))
                         (right (split-window-right 30))
                         (bottom (split-window-below 9)))
                    (set-window-buffer right (current-buffer))
                    (set-window-buffer bottom (current-buffer))
                    (set-window-margins right 2 1)
                    (set-window-point right 16)
                    (set-window-point bottom 9)
                    (select-window left))
                  (message "QA-SPLIT")))
              (global-set-key (kbd "C-c m")
                (lambda () (interactive)
                  (push (list (frame-width) (frame-height)
                              (mapcar (lambda (window)
                                        (list (window-edges window)
                                              (window-start window)
                                              (window-point window)
                                              (pos-visible-in-window-p nil window t)))
                                      (window-list)))
                        qa-layout)
                  (write-region (number-to-string (length qa-layout)) nil MEASURE-MARKER nil 'silent)))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (erase-buffer)
                  (insert (prin1-to-string (reverse qa-layout))))))"""
            if case != "resize-split-windows":
                state_form = state_form.replace(
                    "(set-window-buffer right (current-buffer))",
                    """(let ((fixed (get-buffer-create "*fixed pane*")))
                        (with-current-buffer fixed
                          (insert (make-string 60 ?f))
                          (setq-local window-size-fixed 'width))
                        (set-window-buffer right fixed))""",
                )
            if case in ("resize-too-small", "resize-tiny-minibuffer", "resize-live-minibuffer", "resize-live-wrapped-minibuffer",
                      "resize-live-growing-minibuffer", "resize-live-minibuffer-viewport",
                      "resize-live-minibuffer-cancel"):
                state_form = state_form.replace(
                    "(bottom (split-window-below 9)))",
                    "(bottom (split-window-below 9))\n                         (middle (split-window-below 4)))",
                ).replace("(set-window-buffer bottom (current-buffer))",
                          "(set-window-buffer bottom (current-buffer))\n                    (set-window-buffer middle (current-buffer))")
            if case in ("resize-tiny-minibuffer", "resize-live-minibuffer", "resize-live-wrapped-minibuffer",
                      "resize-live-growing-minibuffer", "resize-live-minibuffer-viewport",
                      "resize-live-minibuffer-cancel"):
                state_form = state_form.replace(
                    "(defvar qa-layout nil)",
                    """(defvar qa-layout nil)
                      (defvar qa-prompt-result nil)
                      (defvar qa-mini-scrolled nil)
                      (add-hook 'minibuffer-setup-hook
                        (lambda ()
                          (setq-local truncate-lines t hscroll-margin 0)
                          (local-set-key (kbd "C-c h")
                            (lambda () (interactive)
                              (setq qa-mini-scrolled (> (window-hscroll) 0))))))
                      (global-set-key (kbd "C-c p")
                        (lambda () (interactive)
                          (setq qa-prompt-result (read-from-minibuffer "Q>"))))""",
                ).replace("(reverse qa-layout)", "(list qa-prompt-result qa-mini-scrolled)")
            if case in ("resize-live-minibuffer", "resize-live-wrapped-minibuffer", "resize-live-growing-minibuffer", "resize-live-minibuffer-viewport",
                      "resize-live-minibuffer-cancel"):
                mini_measurement = Path(root) / "minibuffer-measurement"
                fields = "(frame-width) (frame-height) (point) (> (window-hscroll) 0)"
                if case in ("resize-live-wrapped-minibuffer", "resize-live-growing-minibuffer", "resize-live-minibuffer-viewport",
                      "resize-live-minibuffer-cancel"):
                    fields = "(frame-width) (frame-height) (point) (window-total-height) (window-start)"
                    state_form = state_form.replace("truncate-lines t hscroll-margin", "truncate-lines nil hscroll-margin")
                if case in ("resize-live-growing-minibuffer", "resize-live-minibuffer-viewport",
                      "resize-live-minibuffer-cancel"):
                    fields += " (mapcar #'window-edges (window-list))"
                state_form = state_form.replace(
                    "(setq qa-mini-scrolled (> (window-hscroll) 0))",
                    f"""(push (list {fields})
                              qa-mini-scrolled)
                       (write-region (number-to-string (length qa-mini-scrolled))
                                     nil MINI-MARKER nil 'silent)""",
                ).replace(
                    "(list qa-prompt-result qa-mini-scrolled)",
                    "(list qa-prompt-result (reverse qa-mini-scrolled))",
                ).replace("MINI-MARKER", json.dumps(str(mini_measurement)))
                if case in ("resize-live-growing-minibuffer", "resize-live-minibuffer-viewport",
                      "resize-live-minibuffer-cancel"):
                    state_form = state_form.replace(
                        "(list qa-prompt-result (reverse qa-mini-scrolled))",
                        "(list qa-prompt-result (reverse qa-mini-scrolled) (mapcar #'window-edges (window-list)))",
                    )
                if case == "resize-live-minibuffer-viewport":
                    state_form = state_form.replace(
                        "(defvar qa-prompt-result nil)",
                        "(defvar qa-prompt-result nil) (setq max-mini-window-height 2)",
                    ).replace(
                        '(local-set-key (kbd "C-c h")',
                        """(local-set-key (kbd "C-c b")
                            (lambda () (interactive)
                              (goto-char (max (minibuffer-prompt-end) (- (point) 40)))))
                          (local-set-key (kbd "C-c h")""",
                    ).replace("(reverse qa-mini-scrolled)", "(cdr (reverse qa-mini-scrolled))")
                if case == "resize-live-minibuffer-cancel":
                    state_form = state_form.replace(
                        "(defvar qa-prompt-result nil)",
                        """(defvar qa-prompt-result nil)
                          (defvar qa-next-prompt nil)
                          (setq max-mini-window-height 10)
                          (global-set-key (kbd "C-c q")
                            (lambda () (interactive)
                              (setq qa-next-prompt (read-from-minibuffer "R>"))))""",
                    ).replace(
                        '(setq qa-prompt-result (read-from-minibuffer "Q>"))',
                        f"""(condition-case nil
                              (setq qa-prompt-result (read-from-minibuffer "Q>"))
                            (quit
                              (setq qa-prompt-result 'quit)
                              (write-region "aborted" nil {json.dumps(str(mini_measurement))} nil 'silent)))""",
                    ).replace("(list qa-prompt-result (reverse qa-mini-scrolled)",
                              "(list qa-prompt-result qa-next-prompt (reverse qa-mini-scrolled)")
            state_form = state_form.replace("RESIZE-MARKER", json.dumps(str(resize_marker)))
            editor_arguments += ["--eval", state_form.replace("MEASURE-MARKER", json.dumps(str(measure_marker)))]
        elif case == "split-terminal-utf8":
            result_file = Path(root) / "split-terminal-input"
            state_form = r"""(progn
              (set-keyboard-coding-system 'utf-8)
              (defvar qa-meta-hit nil)
              (global-set-key (kbd "M-é") (lambda () (interactive) (setq qa-meta-hit t)))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (write-region (prin1-to-string
                                  (list qa-meta-hit (buffer-substring-no-properties
                                                      (point-min) (point-max))))
                                nil RESULT-FILE nil 'silent)
                  (set-buffer-modified-p nil))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case in ("raw-paste-after-sit-for", "inherited-paste-after-sit-for"):
            result_file = Path(root) / "raw-paste"
            inherit = "t" if case == "inherited-paste-after-sit-for" else "nil"
            paste = "日" if inherit == "t" else "paste"
            after_paste = b"\x1bx" if inherit == "t" else b""
            state_form = """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (message "QA-WAIT-PASTE")
                (let ((waited (sit-for 5))
                      (events nil))
                  (dotimes (_ EVENT-COUNT) (push (read-event nil INHERIT 1) events))
                  (write-region (prin1-to-string (cons waited (nreverse events)))
                                nil RESULT-FILE nil 'silent))))"""
            editor_arguments += ["--eval", state_form.replace("INHERIT", inherit)
                                 .replace("EVENT-COUNT", str(12 + len(paste) + len(after_paste)))
                                 .replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "terminal-input-method-minibuffer-exit":
            result_file = Path(root) / "method-minibuffer-exit"
            state_form = """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (let* ((minibuffer-setup-hook
                        (list (lambda ()
                                (setq-local input-method-function
                                            (lambda (key)
                                              (if (= key ?a) (list 13 ?x) (list key)))))))
                       (result (read-string "QA-METHOD-EXIT>"))
                       (following (read-event nil nil 1)))
                  (write-region (prin1-to-string (list result following))
                                nil RESULT-FILE nil 'silent))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "terminal-input-method-following":
            result_file = Path(root) / "method-following"
            method_ready_file = Path(root) / "method-read"
            state_form = """(progn
              (defvar qa-following nil)
              (setq-local input-method-function
                          (lambda (key) (if (= key ?a) (list ?b ?c) (list key))))
              (global-set-key [98]
                (lambda () (interactive)
                  (setq qa-following (read-event nil nil 1))
                  (write-region "ready" nil METHOD-READY nil 'silent)))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (write-region (prin1-to-string (list qa-following
                                               (buffer-substring-no-properties (point-min) (point-max))))
                                nil RESULT-FILE nil 'silent)
                  (set-buffer-modified-p nil))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))
                                 .replace("METHOD-READY", json.dumps(str(method_ready_file)))]
        elif case == "terminal-command-input-method":
            result_file = Path(root) / "command-input-method"
            state_form = """(progn
              (defvar qa-method-context nil)
              (setq-local input-method-function
                          (lambda (key)
                            (cond ((= key ?a)
                                   (setq qa-method-context
                                         (list input-method-previous-message (current-message)
                                               (this-command-keys-vector)))
                                   (list ?é ?日))
                                  ((> key 255) (list ?!))
                                  (t (list key)))))
              (global-set-key (kbd "C-c b")
                (lambda () (interactive) (message "QA-BEFORE-INPUT-METHOD")))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (write-region (concat (buffer-substring-no-properties (point-min) (point-max))
                                        "|" (prin1-to-string qa-method-context))
                                nil RESULT-FILE nil 'silent)
                  (set-buffer-modified-p nil))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "quoted-terminal-input":
            result_file = Path(root) / "quoted-input"
            state_form = """(progn
              (set-keyboard-coding-system 'utf-8)
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (let* ((contents (string-to-list (buffer-string)))
                        (event (read-event "QA-INHERITED>" t 5))
                        (context nil)
                        (input-method-function
                         (lambda (key)
                           (cond ((= key ?a)
                             (setq context (list input-method-previous-message (current-message)
                                                 (this-command-keys-vector)))
                             (list ?b ?c))
                             ((= key ?d) (list ?e ?f))))))
                    (let* ((first (read-event "QA-METHOD>" t 5))
                           (second (read-event nil t 1))
                           (keys (this-command-keys-vector))
                           (sequence (read-key-sequence-vector "QA-SEQUENCE>"))
                           (remaining (read-event nil t 1))
                           (prefix (read-key-sequence-vector "QA-PREFIX>")))
                      (write-region (prin1-to-string
                                     (list contents event first second context keys sequence remaining prefix))
                                    nil RESULT-FILE nil 'silent)))
                  (set-buffer-modified-p nil))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "raw-terminal-input":
            result_file = Path(root) / "raw-terminal-input"
            raw_marker = Path(root) / "raw-event"
            state_form = r"""(progn
              (set-keyboard-coding-system 'utf-8)
              (defvar qa-first nil)
              (defvar qa-following nil)
              (defvar qa-sequence nil)
              (global-set-key (kbd "C-c a")
                (lambda () (interactive)
                  (setq qa-first (read-event "RAW>"))
                  (write-region (prin1-to-string qa-first) nil RAW-MARKER nil 'silent)
                  (setq qa-following (list (read-char nil nil 2) (read-event nil nil 2)))
                  (write-region "done" nil RAW-MARKER nil 'silent)))
              (global-set-key (kbd "C-c b")
                (lambda () (interactive)
                  (setq qa-sequence (read-key-sequence-vector "KEY>"))))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (write-region (prin1-to-string
                                  (list qa-first qa-following qa-sequence
                                        (buffer-substring-no-properties (point-min) (point-max))))
                                nil RESULT-FILE nil 'silent)
                  (set-buffer-modified-p nil))))"""
            state_form = state_form.replace("RAW-MARKER", json.dumps(str(raw_marker)))
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "invalid-terminal-utf8":
            result_file = Path(root) / "invalid-keyboard-bytes"
            state_form = r"""(progn
              (set-keyboard-coding-system 'utf-8)
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (let ((events (list (read-event "QSTR>" nil 2))))
                    (dotimes (_ 8) (push (read-event nil nil 0.5) events))
                    (write-region (prin1-to-string (reverse events))
                                  nil RESULT-FILE nil 'silent)))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "unicode-file-completion":
            result_file = Path(root) / "unicode-file-result"
            unicode_file = Path(root) / "cafe\u0301-$資料.txt"
            unicode_file.write_text("元の内容\n")
            state_form = r"""(progn
              (set-keyboard-coding-system 'utf-8)
              (set-terminal-coding-system 'utf-8)
              (set-file-name-coding-system 'utf-8-hfs-unix)
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (goto-char (point-max))
                  (insert "✓\n")
                  (save-buffer)
                  (write-region (prin1-to-string
                                  (list (file-name-nondirectory (buffer-file-name))
                                        (buffer-substring-no-properties (point-min) (point-max))))
                                nil RESULT-FILE nil 'silent))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "recover-session":
            target.write_text("original\n")
            autosave = Path(root) / "#sample.dat#"
            autosave.write_text("original\ndraft\n")
            newer = target.stat().st_mtime + 1
            os.utime(autosave, (newer, newer))
            session_prefix = Path(root) / ".saves-"
            session = session_prefix.with_name(".saves-lost")
            session.write_text(f"{target}\n{autosave}\n")
            result_file = Path(root) / "recovered"
            editor_arguments += ["--eval", f"""(progn
              (setq auto-save-list-file-prefix {json.dumps(str(session_prefix))}
                    read-answer-short nil)
              (global-set-key (kbd "C-c o")
                (lambda () (interactive)
                  (recover-session)
                  (unless (dired-goto-file {json.dumps(str(session))})
                    (error "Recovery session not listed"))
                  (message "QA-SESSION-SELECTED")))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (with-current-buffer
                      (find-buffer-visiting {json.dumps(str(target))})
                    (write-region (point-min) (point-max)
                                  {json.dumps(str(result_file))} nil 'silent)
                    (set-buffer-modified-p nil)))))"""]
        elif case in ("terminal-hangup", "terminal-termination"):
            target.write_text("original")
            ready_file = Path(root) / "shutdown-ready"
            result_file = Path(root) / "shutdown-hooks"
            state_form = """(progn
              (setq auto-save-file-name-transforms nil
                    auto-save-interval 100000
                    auto-save-timeout 0)
              (add-hook 'kill-emacs-hook
                        (lambda () (write-region "hook" nil HOOK-FILE t 'silent)))
              (add-hook 'kill-emacs-query-functions
                        (lambda () (write-region "query" nil HOOK-FILE t 'silent) nil))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (auto-save-mode 1)
                  (insert "draft")
                  (write-region "ready" nil READY-FILE nil 'silent))))"""
            state_form = state_form.replace("HOOK-FILE", json.dumps(str(result_file)))
            editor_arguments += ["--eval", state_form.replace("READY-FILE", json.dumps(str(ready_file)))]
        elif case == "startup-eval":
            editor_arguments += ["--eval", startup_form]
        elif case == "startup-load":
            startup_file = Path(root) / "startup.el"
            startup_file.write_text(startup_form + "\n")
            editor_arguments += ["-l", str(startup_file)]
        elif case == "startup-funcall":
            editor_arguments += ["-f", "newline"]
        elif case == "startup-hook-quit":
            result_file = Path(root) / "startup-hook-result"
            state_form = """(progn
              (add-hook 'emacs-startup-hook (lambda () (signal 'quit nil)))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (write-region "editor-ready" nil RESULT-FILE nil 'silent))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case in ("startup-init-order", "startup-ansi8", "startup-ansi256"):
            result_file = Path(root) / "startup-order"
            settings = Path(root) / "init"
            settings.mkdir()
            (settings / "early-init.el").write_text(";;; -*- lexical-binding: t; -*-\n(setq qa-startup-order '(early))\n")
            (settings / "init.el").write_text(""";;; -*- lexical-binding: t; -*-
              (setq qa-startup-order (append qa-startup-order '(init)))
              (add-hook 'emacs-startup-hook
                        (lambda () (setq qa-startup-order (append qa-startup-order '(startup-hook)))))""")
            editor_arguments = [
                binary, "-nw", "--no-site-file", "--no-site-lisp", "--no-build-details",
                "--foreground-color=red", "--background-color", "blue", "--reverse-video",
                "--init-directory", str(settings), str(target),
            ]
            if case in ("startup-ansi8", "startup-ansi256"):
                color_cells = 8 if case == "startup-ansi8" else 256
                editor_arguments.insert(2, f"--color={color_cells}")
                environment["COLORTERM"] = "truecolor"
            state_form = """(progn
              (when (or emacs-build-time emacs-build-system)
                (error "Build details were not omitted"))
              (setq qa-startup-order (append qa-startup-order '(argument)))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (write-region
                                (prin1-to-string
                                 (list qa-startup-order (frame-parameter nil 'reverse)
                                       (frame-parameter nil 'foreground-color)
                                       (frame-parameter nil 'background-color)
                                       (face-foreground 'default) (face-background 'default)))
                                nil RESULT-FILE nil 'silent))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
            if case in ("startup-ansi8", "startup-ansi256"):
                color = "red" if case == "startup-ansi8" else "#5f87af"
                color_form = """(global-set-key (kbd "C-c r")
                  (lambda () (interactive)
                    (insert (propertize "QA-INDEXED-COLOR" 'face '(:foreground TEST-COLOR)))
                    (redisplay t)
                    (write-region (prin1-to-string
                                   (list (frame-parameter nil 'tty-color-mode)
                                         (tty-display-color-cells) (display-color-cells)))
                                  nil RESULT-FILE nil 'silent)
                    (set-buffer-modified-p nil)))""".replace("TEST-COLOR", json.dumps(color))
                editor_arguments += ["--eval", color_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "terminal-popup-resize":
            result_file = Path(root) / "popup-resize"
            state_form = """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (let ((result (x-popup-menu (list '(8 5) (selected-frame))
                                            '("QA-RESIZE-MENU" ("Choices" ("Yes" . chosen))))))
                  (write-region (prin1-to-string
                                 (list result (frame-total-lines) (frame-total-cols)))
                                nil RESULT-FILE nil 'silent))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "terminal-popup-history":
            result_file = Path(root) / "popup-history"
            state_form = """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (let* ((before num-nonmacro-input-events)
                       (result (x-popup-menu (list '(8 5) (selected-frame))
                                             '("QA-HISTORY-MENU" ("Choices" ("Yes" . first) ("No" . second)))))
                       (recent (recent-keys)))
                  (write-region (prin1-to-string
                                 (list result last-input-event last-command-event last-nonmenu-event
                                       (- num-nonmacro-input-events before)
                                       (this-command-keys-vector) (this-single-command-raw-keys)
                                       (aref recent (1- (length recent)))))
                                nil RESULT-FILE nil 'silent))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "terminal-popup-macro":
            result_file = Path(root) / "popup-macro"
            state_form = """(progn
              (defvar qa-popup-choices nil)
              (global-set-key (kbd "C-c m")
                (lambda () (interactive)
                  (push (x-popup-menu (list '(8 5) (selected-frame))
                                      '("QA-MACRO-MENU" ("Choices" ("Yes" . chosen))))
                        qa-popup-choices)))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (let* ((recorded (listify-key-sequence last-kbd-macro))
                         (_ (execute-kbd-macro last-kbd-macro))
                         (exhausted (condition-case nil
                                        (execute-kbd-macro [3 109])
                                      (quit 'quit))))
                    (write-region (prin1-to-string
                                   (list recorded (reverse qa-popup-choices) exhausted))
                                  nil RESULT-FILE nil 'silent)))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "terminal-popup-function":
            result_file = Path(root) / "popup-function"
            state_form = """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (let* ((events nil)
                       (menu '("QA-CUSTOM-MENU" ("Choices" ("Yes" . builtin))))
                       (x-pre-popup-menu-hook (list (lambda () (push 'hook events))))
                       (x-popup-menu-function
                        (lambda (position items) (push (list position (eq items menu)) events)
                          'custom))
                       (result (x-popup-menu t menu)))
                  (write-region (prin1-to-string (cons result (nreverse events)))
                                nil RESULT-FILE nil 'silent))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case in ("terminal-mouse-confirmation", "terminal-mouse-confirmation-click", "terminal-mouse-confirmation-wheel"):
            result_file = Path(root) / "mouse-confirmation"
            state_form = """(progn
              (menu-bar-mode -1)
              (xterm-mouse-mode 1)
              (global-set-key [mouse-1]
                (lambda () (interactive)
                  (let ((result (condition-case err
                                    (map-y-or-n-p "QA-MOUSE-QUESTION %s? " (lambda (_) t) '(one))
                                  ((error quit) err))))
                    (write-region (prin1-to-string result) nil RESULT-FILE nil 'silent)))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case in ("terminal-double-click", "terminal-triple-click"):
            result_file = Path(root) / "mouse-selection"
            target.write_text("alpha beta\n")
            state_form = """(progn
              (menu-bar-mode -1)
              (xterm-mouse-mode 1)
              (defvar qa-click-metadata nil)
              (add-hook 'pre-command-hook
                        (lambda ()
                          (when (memq (car-safe last-command-event) '(mouse-1 double-mouse-1))
                            (push (equal last-nonmenu-event last-command-event) qa-click-metadata))))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (write-region (prin1-to-string
                                 (list (point) (mark t) (not (null mark-active))
                                       (and (use-region-p)
                                            (buffer-substring-no-properties (region-beginning) (region-end)))
                                       (and qa-click-metadata (not (memq nil qa-click-metadata)))))
                                nil RESULT-FILE nil 'silent))))"""
            if case == "terminal-triple-click":
                state_form = """(progn
                  (menu-bar-mode -1)
                  (xterm-mouse-mode 1)
                  (defvar qa-click-counts nil)
                  (global-set-key [double-mouse-1]
                    (lambda (event) (interactive "e")
                      (push (event-click-count event) qa-click-counts)))
                  (global-set-key (kbd "C-c r")
                    (lambda () (interactive)
                      (write-region (prin1-to-string (nreverse qa-click-counts))
                                    nil RESULT-FILE nil 'silent))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case in ("elisp-truncated-fontification", "elisp-split-fontification", "elisp-combining-fontification"):
            result_file = Path(root) / "elisp-edit-result"
            target.write_text((";" + "a" * 3000 + "\n") * 10 + "(defun visible () t)\n")
            if case == "elisp-combining-fontification":
                target.write_text((";e" + "\u0301" * 420 + "\n") * 10 + "(defun visible () t)\n")
            state_form = """(progn
              (emacs-lisp-mode)
              TRUNCATION-FORM
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (let ((face (save-excursion
                                (goto-char (point-min))
                                (forward-line 10)
                                (get-text-property (1+ (point)) 'face))))
                    (write-region (prin1-to-string (list face (line-number-at-pos (window-start))))
                                  nil RESULT-FILE nil 'silent)))))"""
            truncation = "(setq-local truncate-lines t)"
            if case == "elisp-split-fontification":
                truncation = """(progn (setq-local truncate-lines nil)
                                     (setq-local truncate-partial-width-windows t)
                                     (split-window-right))"""
            if case == "elisp-combining-fontification":
                truncation = "(setq-local truncate-lines nil)"
            state_form = state_form.replace("TRUNCATION-FORM", truncation)
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case in HIDDEN_LINE_FOLLOW_UP:
            result_file = Path(root) / "hidden-motion-result"
            target.write_text("; first visible\n" + "; hidden comment\n" * 250 + "(defun destination () t)\n")
            if case != "elisp-hidden-motion":
                with target.open("a") as file:
                    file.write("; tail visible\n" * 80)
            state_form = """(progn
              (emacs-lisp-mode)
              (menu-bar-mode -1)
              (defvar qa-next-line nil)
              (defvar qa-page-start nil)
              (add-hook 'post-command-hook
                        (lambda ()
                          (when (memq this-command '(next-line scroll-up-command))
                            (setq qa-next-line (line-number-at-pos))
                            (when (eq this-command 'scroll-up-command)
                              (setq qa-page-start (line-number-at-pos (window-start))))
                            (message "QA-NEXT-LINE"))))
              (setq-local truncate-lines nil)
              (add-to-invisibility-spec 'qa-folded)
              (save-excursion
                (goto-char (point-min))
                (forward-line 1)
                (let ((begin (point)))
                  (forward-line 250)
                  (with-silent-modifications
                    (put-text-property begin (point) 'invisible 'qa-folded))))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (let ((face (save-excursion
                                (goto-char (point-min))
                                (forward-line 251)
                                (get-text-property (1+ (point)) 'face))))
                    (write-region (prin1-to-string (list qa-next-line (line-number-at-pos) face))
                                  nil RESULT-FILE nil 'silent)))))"""
            if case != "elisp-hidden-motion":
                state_form = state_form.replace(
                    "(list qa-next-line (line-number-at-pos) face)",
                    """(let* ((start (window-start))
                               (visible-start (if (invisible-p start)
                                                  (next-single-property-change start 'invisible)
                                                start)))
                          (list qa-next-line qa-page-start (line-number-at-pos)
                                (line-number-at-pos visible-start)
                                (line-number-at-pos start)))""",
                )
            if case in ("elisp-hidden-recenter", "elisp-hidden-auto-scroll"):
                state_form = state_form.replace(
                    '(global-set-key (kbd "C-c r")',
                    """(global-set-key (kbd "C-c c")
                        (lambda () (interactive)
                          (goto-char (point-min))
                          (forward-line 253)
                          POSITION-FORM))
                      (global-set-key (kbd "C-c r")""",
                )
                position_form = "(recenter 4)" if case == "elisp-hidden-recenter" else (
                    '(setq scroll-margin 3 scroll-conservatively 101) (message "QA-AUTO-READY")'
                )
                state_form = state_form.replace("POSITION-FORM", position_form)
            if case == "elisp-hidden-page-preserve":
                state_form = state_form.replace(
                    '(global-set-key (kbd "C-c r")',
                    """(setq scroll-preserve-screen-position 'always)
                      (goto-char (point-min))
                      (forward-line 253)
                      (global-set-key (kbd "C-c r")""",
                )
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "elisp-hidden-lines":
            result_file = Path(root) / "elisp-edit-result"
            target.write_text("; hidden comment\n" * 250 + "(defun visible () t)\n")
            state_form = """(progn
              (emacs-lisp-mode)
              (menu-bar-mode -1)
              (xterm-mouse-mode 1)
              (setq-local truncate-lines nil)
              (add-to-invisibility-spec 'qa-folded)
              (save-excursion
                (goto-char (point-min))
                (forward-line 250)
                (with-silent-modifications
                  (put-text-property (point-min) (point) 'invisible 'qa-folded)))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (let ((face (save-excursion
                                (goto-char (point-min))
                                (forward-line 250)
                                (get-text-property (1+ (point)) 'face))))
                    (write-region (prin1-to-string (list face (line-number-at-pos) (current-column)))
                                  nil RESULT-FILE nil 'silent)))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "elisp-edit":
            result_file = Path(root) / "elisp-edit-result"
            target.write_text("(defun sample (x)\n(if x\n(list \"日本語\" x)\nnil))\n")
            state_form = """(progn
              (emacs-lisp-mode)
              (global-set-key (kbd "C-c s")
                (lambda () (interactive)
                  (indent-region (point-min) (point-max))
                  (goto-char (point-min))
                  (message "QA-CODE-READY")))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (write-region (prin1-to-string (list (point) (get-text-property 2 'face)
                                                       (buffer-substring-no-properties (point-min) (point-max))))
                                nil RESULT-FILE nil 'silent)
                  (set-buffer-modified-p nil))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "timed-read-event":
            result_file = Path(root) / "timed-read-result"
            state_form = """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (let* ((event (read-event "QA-TIMED-KEY> " nil 1.5))
                       (after-key (current-message))
                       (timeout (read-event "QA-TIMED-EMPTY> " nil 0.5))
                       (after-timeout (current-message))
                       (logged (with-current-buffer "*Messages*"
                                 (save-excursion
                                   (goto-char (point-min))
                                   (and (search-forward "QA-TIMED-" nil t) t)))))
                  (write-region (prin1-to-string (list event after-key timeout after-timeout logged))
                                nil RESULT-FILE nil 'silent))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "untimed-quit-event":
            result_file = Path(root) / "untimed-quit-result"
            state_form = """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (let ((mode (current-input-mode)))
                  (unwind-protect
                      (progn
                        (set-input-mode (nth 0 mode) (nth 1 mode) (nth 2 mode) 28)
                        (let* ((ordinary (read-event "QA-ORDINARY> " nil 5))
                               (interrupt (condition-case nil
                                              (read-event "CUSTOM-QUIT> ")
                                            (quit :quit)))
                               (inhibited (let ((inhibit-quit t))
                                            (list (read-event "INHIBITED-KEY> ") quit-flag)))
                               (timed (condition-case nil
                                          (read-event "TIMED-CUSTOM-QUIT> " nil 5)
                                        (quit :quit)))
                               (timed-inhibited (let ((inhibit-quit t))
                                                  (read-event "TIMED-INHIBITED> " nil 5))))
                          (write-region (prin1-to-string
                                         (list (nth 3 (current-input-mode))
                                               ordinary interrupt inhibited timed timed-inhibited))
                                        nil RESULT-FILE nil 'silent)))
                    (apply #'set-input-mode mode)))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "term-child-resize":
            result_file = Path(root) / "term-child-size"
            shell_command = r"""
                stty -echo
                printf 'QA-INITIAL:'
                stty size
                trap 'printf "\nQA-WINCH:"; stty size; exit 0' WINCH
                printf 'QA-TERM-READY'
                n=0
                while [ "$n" -lt 50 ]; do
                    n=$((n + 1))
                    sleep 0.1
                done
                exit 73
            """
            state_form = r"""(progn
              (require 'term)
              (defun qa-term-finish (process event)
                (when (memq (process-status process) '(exit signal))
                  (with-current-buffer (process-buffer process)
                    (write-region (prin1-to-string
                                   (list (process-exit-status process)
                                         (substring-no-properties (buffer-string))))
                                  nil RESULT-FILE nil 'silent)
                    (term-line-mode))))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (switch-to-buffer
                   (make-term "qa-terminal-child" "/bin/sh" nil "-c"
                              CHILD-COMMAND))
                  (term-char-mode)
                  (set-process-sentinel (get-buffer-process (current-buffer)) #'qa-term-finish))))"""
            state_form = state_form.replace("CHILD-COMMAND", json.dumps(shell_command))
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "key-sequence-prompt":
            result_file = Path(root) / "key-sequence-result"
            state_form = """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (let* ((keys (read-key-sequence "QA-KEY-SEQUENCE> "))
                       (after-key (current-message))
                       (logged (with-current-buffer "*Messages*"
                                 (save-excursion
                                   (goto-char (point-min))
                                   (and (search-forward "QA-KEY-SEQUENCE>" nil t) t)))))
                  (write-region (prin1-to-string (list keys after-key logged))
                                nil RESULT-FILE nil 'silent))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case in ("resize-during-sit-for", "resize-during-sleep-for", "resize-during-redisplay"):
            result_file = Path(root) / "wait-resize"
            if case == "resize-during-redisplay":
                resize_gate = Path(root) / "resize-complete"
                wait = f"""(progn (redisplay t)
                  (let ((deadline (+ (float-time) 5)))
                    (while (and (< (float-time) deadline)
                                (not (file-exists-p {json.dumps(str(resize_gate))})))))
                  (redisplay t))"""
            elif case == "resize-during-sleep-for":
                wait = "(progn (redisplay t) (sleep-for 2))"
            else:
                wait = "(sit-for 2)"
            state_form = """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (let* ((before (list (frame-total-lines) (frame-total-cols)))
                       (_ (message "QA-WAIT-RESIZE"))
                       (waited WAIT-FORM)
                       (after (list (frame-total-lines) (frame-total-cols))))
                  (write-region (prin1-to-string (list before waited after))
                                nil RESULT-FILE nil 'silent))))"""
            editor_arguments += ["--eval", state_form.replace("WAIT-FORM", wait)
                                 .replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "momentary-display":
            editor_arguments += ["--eval", """(progn
              (insert "base")
              (global-set-key (kbd "C-c o")
                (lambda () (interactive)
                  (momentary-string-display "QA-MOMENTARY" (point-min) 32 "QA-PAUSED")
                  (message "QA-RESUMED"))))"""]
        elif case == "filename-env-expander":
            editor_arguments += ["--eval", """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (let ((process-environment
                       (cons "QA_ABSOLUTE=/right/$KEEP" process-environment)))
                  (insert
                   (prin1-to-string
                    (list (substitute-in-file-name "/left/$QA_ABSOLUTE")
                          (cl-letf (((symbol-function 'substitute-env-in-file-name)
                                     (lambda (name) (concat "/old//chosen/" name))))
                            (substitute-in-file-name "leaf"))
                          (cl-letf (((symbol-function 'substitute-env-in-file-name)
                                     (lambda (_) 42)))
                            (condition-case err (substitute-in-file-name "leaf")
                              (wrong-type-argument err)))))))))"""]
        elif case == "quoted-filename-substitution":
            editor_arguments += ["--eval", """(progn
              (defun qa-filename-handler (operation name)
                (format "%s:%s" operation name))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (let ((process-environment (cons "QA_PATH=expanded" process-environment)))
                    (insert
                     (prin1-to-string
                      (list (substitute-in-file-name "/:/tmp/$QA_PATH")
                            (substitute-in-file-name "/tmp//:/literal///$QA_PATH")
                            (let ((file-name-handler-alist
                                   '(("^virtual:" . qa-filename-handler))))
                              (substitute-in-file-name "virtual:$QA_PATH")))))))))"""]
        elif case == "read-minibuffer-properties":
            editor_arguments += ["--eval", """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (let* ((initial (propertize "seed" 'face 'bold))
                       (plain (let ((minibuffer-allow-text-properties nil))
                                (read-from-minibuffer "QA-PLAIN> " initial)))
                       (styled (let ((minibuffer-allow-text-properties t))
                                 (read-from-minibuffer "Rich input# " initial))))
                  (insert (format "%S" (list plain (get-text-property 0 'face plain)
                                             (substring-no-properties styled)
                                             (get-text-property 0 'face styled)))))))"""]
        elif case == "minibuffer-completion-help":
            editor_arguments += ["--eval", """(progn
              (define-key minibuffer-local-must-match-map (kbd "M-v")
                (lambda () (interactive)
                  (switch-to-completions)
                  (when (derived-mode-p 'completion-list-mode)
                    (message "QA-COMPLETIONS-SELECTED"))))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (insert (completing-read "QA-COMPLETE> " '("amber" "azure") nil t))
                  (message "QA-COMPLETION-CHOSEN"))))"""]
        elif case == "narrowed-minibuffer-contents":
            editor_arguments += ["--eval", """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (insert (prin1-to-string
                         (with-temp-buffer
                           (insert "prefix" (propertize "editable" 'face 'bold)
                                   (propertize "guard" 'read-only t))
                           (narrow-to-region 7 15)
                           (let ((contents (minibuffer-contents))
                                 (plain (minibuffer-contents-no-properties))
                                 (status (condition-case err
                                             (progn (delete-minibuffer-contents) 'ok)
                                           (error (car err)))))
                             (widen)
                             (list plain (get-text-property 0 'face contents)
                                   (get-text-property 0 'face plain)
                                   status (buffer-substring-no-properties
                                                    (point-min) (point-max)))))))))"""]
        elif case == "password-input":
            editor_arguments += ["--eval", """(progn
              (defvar qa-password-matched nil)
              (global-set-key (kbd "C-c p")
                (lambda () (interactive)
                  (let ((input (read-passwd "QA-PASSWORD> " t)))
                    (setq qa-password-matched (equal input "~P7!"))
                    (clear-string input))))
              (global-set-key (kbd "C-c r")
                (lambda () (interactive)
                  (insert (format "%S"
                                  (list qa-password-matched
                                        (not (memq ?~ (append (recent-keys) nil)))
                                        (not (memq ?~ (append last-kbd-macro nil)))))))))"""]
        elif case == "nonmacro-event-count":
            editor_arguments += ["--eval", """(progn
              (defvar qa-event-count nil)
              (global-set-key (kbd "C-c a")
                              (lambda () (interactive)
                                (setq qa-event-count num-nonmacro-input-events)))
              (global-set-key (kbd "C-c r")
                              (lambda () (interactive)
                                (let ((before num-nonmacro-input-events))
                                  (execute-kbd-macro [?a ?b])
                                  (insert (format ":%s:%s" (- before qa-event-count)
                                                  (- num-nonmacro-input-events before)))))))"""]
        elif case == "command-event-frame":
            editor_arguments += ["--eval", """(progn
              (defvar qa-macro-frame nil)
              (global-set-key [f8] (lambda () (interactive)
                                     (setq qa-macro-frame last-event-frame)))
              (global-set-key (kbd "C-c r")
                              (lambda () (interactive)
                                (let ((physical (eq last-event-frame (selected-frame))))
                                  (execute-kbd-macro [f8])
                                  (insert (format "%S" (list physical qa-macro-frame
                                                           last-event-frame)))))))"""]
        elif case == "keyboard-macro-read-past-end":
            editor_arguments += ["--eval", """(progn
              (global-set-key [f8]
                (lambda () (interactive)
                  (princ "QA-READ-PHYSICAL-KEY" 'external-debugging-output)
                  (let* ((event (read-event "QA-PHYSICAL-KEY> "))
                         (keys (recent-keys))
                         (last (aref keys (1- (length keys)))))
                    (insert (format "%S"
                                    (list event last
                                          (eq last-event-frame (selected-frame))
                                          (and executing-kbd-macro t)))))))
              (global-set-key (kbd "C-c r")
                              (lambda () (interactive) (execute-kbd-macro [f8]))))"""]
        elif case == "keyboard-macro-termination":
            editor_arguments += ["--eval", """(progn
              (defvar qa-ending-macros nil)
              (add-hook 'kbd-macro-termination-hook
                        (lambda ()
                          (push (list executing-kbd-macro executing-kbd-macro-index)
                                qa-ending-macros)))
              (global-set-key (kbd "C-c r")
                              (lambda () (interactive)
                                (let ((calls 0))
                                  (execute-kbd-macro "x" -1
                                    (lambda () (< (setq calls (1+ calls)) 3))))
                                (princ "QA-MACRO-LOOP" 'external-debugging-output)
                                (condition-case nil
                                    (execute-kbd-macro [] 0)
                                  (quit (insert (format ":%S" (reverse qa-ending-macros))))))))"""]
        elif case == "keyboard-macro-aset":
            editor_arguments += ["--eval", """(progn
              (defvar qa-outer-macro nil)
              (global-set-key [f8] (lambda () (interactive)
                                     (execute-kbd-macro [f9])))
              (global-set-key [f9] (lambda () (interactive)
                                     (aset qa-outer-macro 1 ?v)))
              (global-set-key [29] (lambda () (interactive)
                                     (aset executing-kbd-macro 1 ?s)))
              (global-set-key (kbd "C-c r")
                              (lambda () (interactive)
                                (let ((qa-outer-macro (vector 'f8 ?x)))
                                  (execute-kbd-macro qa-outer-macro))
                                (execute-kbd-macro (string 29 ?x)))))"""]
        elif case == "keyboard-macro-replacement":
            editor_arguments += ["--eval", """(progn
              (global-set-key [f8] (lambda () (interactive)
                                     (setq executing-kbd-macro [f8 ?a ?b])))
              (global-set-key [f9] (lambda () (interactive)
                                     (setq executing-kbd-macro t)))
              (global-set-key [f10] (lambda () (interactive)
                                      (execute-kbd-macro [f8 ?x])))
              (global-set-key (kbd "C-c r")
                              (lambda () (interactive)
                                (execute-kbd-macro [f10 ?z])
                                (execute-kbd-macro [f9 ?w]))))"""]
        elif case == "keyboard-macro-seek":
            editor_arguments += ["--eval", """(progn
              (defvar qa-macro-indices nil)
              (global-set-key [f8] (lambda () (interactive)
                                     (push executing-kbd-macro-index qa-macro-indices)
                                     (setq executing-kbd-macro-index 2)))
              (global-set-key [f9] (lambda () (interactive)
                                     (push executing-kbd-macro-index qa-macro-indices)
                                     (when (= (length qa-macro-indices) 2)
                                       (setq executing-kbd-macro-index 0))))
              (global-set-key (kbd "C-c r")
                              (lambda () (interactive)
                                (execute-kbd-macro [f8 ?x ?y])
                                (execute-kbd-macro [f9 ?z])
                                (insert (format ":%S" (reverse qa-macro-indices))))))"""]
        elif case == "record-keyboard-macro":
            editor_arguments += ["--eval", """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (insert (format ":%S/%S" last-kbd-macro defining-kbd-macro))))"""]
        elif case == "named-keyboard-macro":
            editor_arguments += ["--eval", """(progn
              (fset 'qa-kbd-vector [?z])
              (defalias 'qa-kbd-alias 'qa-kbd-vector)
              (fset 'qa-kbd-string "x")
              (global-set-key (kbd "C-c r") 'qa-kbd-alias)
              (global-set-key (kbd "C-c x")
                              (lambda () (interactive)
                                (execute-extended-command nil "qa-kbd-string")))
              (global-set-key (kbd "C-c t")
                              (lambda () (interactive)
                                (if (equal (buffer-string) "zzz")
                                    (message "QA-MACRO-READY")
                                  (message "QA-MACRO-FAILED"))))
              (global-set-key (kbd "C-c h")
                              (lambda () (interactive)
                                (insert (format ":%S" (equal (car command-history)
                                                        '(execute-kbd-macro "x" nil)))))))"""]
        elif case == "command-query":
            editor_arguments += ["--eval", """(progn
              (defun qa-short-query () (interactive) (insert "short"))
              (defun qa-long-query () (interactive) (insert "long"))
              (command-query 'qa-short-query "QA-SHORT-QUERY? ")
              (command-query 'qa-long-query "QA-LONG-QUERY? " t)
              (global-set-key (kbd "C-c r") 'qa-short-query)
              (global-set-key (kbd "C-c l") 'qa-long-query))"""]
        elif case == "line-motion-fields":
            editor_arguments += ["--eval", """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (insert
                 (prin1-to-string
                  (with-temp-buffer
                    (insert (propertize "PROMPT" 'field 'prompt 'rear-nonsticky '(field))
                            "edit"
                            (propertize "TAIL" 'field 'tail))
                    (let ((beginning (progn (goto-char 8) (beginning-of-line) (point)))
                          (end (progn (goto-char 8) (end-of-line) (point)))
                          (move-end (progn (goto-char 8) (move-end-of-line 1) (point)))
                          (unrestricted (progn (goto-char 8)
                                               (let ((inhibit-field-text-motion t))
                                                 (end-of-line))
                                               (point))))
                      (list beginning end move-end unrestricted))))))))"""]
        elif case == "minibuffer-replace-input":
            editor_arguments += ["--eval", """(global-set-key (kbd "C-c r")
              (lambda () (interactive)
                (insert (completing-read "QA-CHOICE> " '("alpha") nil t))
                (message "QA-CHOICE-ACCEPTED")))"""]
        elif case == "key-echo-display-function":
            editor_arguments += ["--eval", """(progn
              (setq echo-keystrokes 0.2 echo-keystrokes-help nil
                    set-message-function
                    (lambda (text)
                      (cond ((string-prefix-p "C-u 12" text) "QA-KEY-ECHO")
                            ((member text '("C-u" "C-u-")) t))))
              (global-set-key (kbd "C-c r")
                              (lambda () (interactive)
                                (insert
                                 (format ":%S"
                                         (with-current-buffer "*Messages*"
                                           (save-excursion
                                             (goto-char (point-min))
                                             (and (re-search-forward "QA-KEY-ECHO\\\\|C-u 12" nil t)
                                                  t))))))))"""]
        elif case == "set-message-function":
            editor_arguments += ["--eval", """(progn
              (defun qa-message-test ()
                (interactive)
                (let* ((set-message-function
                        (lambda (message)
                          (cond ((equal message "QA-ORIGINAL")
                                 (propertize "QA-DISPLAYED" 'face 'bold))
                                ((equal message "QA-SUPPRESS") t)
                                (t (error "QA-handler error")))))
                       (returned (message "QA-ORIGINAL"))
                       (shown (current-message))
                       (face (get-text-property 0 'face shown))
                       (fresh-face (progn
                                     (put-text-property 0 1 'face 'italic shown)
                                     (get-text-property 0 'face (current-message))))
                       (logged (with-current-buffer "*Messages*"
                                 (save-excursion
                                   (goto-char (point-min))
                                   (and (search-forward "QA-ORIGINAL" nil t) t))))
                       (rewritten-logged (with-current-buffer "*Messages*"
                                           (save-excursion
                                             (goto-char (point-min))
                                             (and (search-forward "QA-DISPLAYED" nil t) t)))))
                  (message "QA-FALLBACK")
                  (let ((fallback (current-message)))
                    (message "QA-SUPPRESS")
                    (insert (format "%S" (list returned (substring-no-properties shown)
                                               logged rewritten-logged fallback
                                               (current-message) face fresh-face))))))
              (global-set-key (kbd "C-c r") 'qa-message-test))"""]
        elif case in ("clear-echo-message", "preserve-echo-message"):
            state_form = """(progn
              (defvar qa-echo-clears 0)
              (add-hook 'echo-area-clear-hook (lambda () (cl-incf qa-echo-clears)))
              (global-set-key (kbd "C-c m")
                              (lambda () (interactive)
                                (setq qa-echo-clears 0)
                                (message "QA-STALE-MESSAGE")))
              (global-set-key (kbd "C-c r")
                              (lambda () (interactive)
                                (insert (format "%S" (list (current-message) qa-echo-clears))))))"""
            editor_arguments += ["--eval", state_form]
            if case == "preserve-echo-message":
                editor_arguments += ["--eval", """(setq clear-message-function
                  (lambda ()
                    (when (equal (current-message) "QA-STALE-MESSAGE")
                      'dont-clear-message)))"""]
        elif case == "prefix-help":
            result_file = Path(root) / "prefix-help-result"
            state_form = """(add-hook 'post-command-hook
              (lambda ()
                (when (eq this-command 'describe-prefix-bindings)
                  (write-region
                   (prin1-to-string
                    (list (key-description (this-command-keys))
                          (with-current-buffer (help-buffer)
                            (save-excursion
                              (goto-char (point-min))
                              (and (search-forward "save-buffer" nil t) t)))))
                   nil RESULT-FILE nil 'silent))))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case in ("prefix-echo", "prefix-echo-no-help"):
            show_help = "t" if case == "prefix-echo" else "nil"
            editor_arguments += ["--eval", f"(setq echo-keystrokes 0.7 echo-keystrokes-help {show_help})"]
        elif case == "prefix-echo-disabled":
            editor_arguments += ["--eval", "(setq echo-keystrokes 0)"]
        elif case == "numeric-prefix-sequences":
            editor_arguments += ["--eval", """(progn
              (defun qa-show-prefix (prefix)
                (interactive "P")
                (insert (format "<%S>" prefix)))
              (global-set-key (kbd "C-c r") 'qa-show-prefix))"""]
        elif case == "pre-command-replacement":
            editor_arguments += ["--eval", """(progn
              (defvar qa-prefix-update-state nil)
              (advice-add 'prefix-command-update :before
                          (lambda ()
                            (when (eq this-command 'qa-hook-replacement)
                              (setq qa-prefix-update-state
                                    (list current-prefix-arg prefix-arg)))))
              (defun qa-hook-original () (interactive) (insert "wrong"))
              (defun qa-hook-replacement (prefix)
                (interactive "P")
                (insert (format "%S/%S/%S/%S/%S" this-original-command
                                this-command real-this-command prefix qa-prefix-update-state)))
              (global-set-key (kbd "C-c r") 'qa-hook-original)
              (add-hook 'pre-command-hook
                        (lambda ()
                          (when (eq this-command 'qa-hook-original)
                            (setq this-command 'qa-hook-replacement)
                            (setq prefix-arg (if (equal prefix-arg '(4)) 7 9))))))"""]
        elif case == "command-remapping":
            editor_arguments += ["--eval", """(progn
              (defun qa-original () (interactive) (error "Original command ran"))
              (defun qa-remapped ()
                (interactive)
                (insert (format "%S/%S/%S" this-original-command
                                this-command real-this-command)))
              (global-set-key (kbd "C-c r") 'qa-original)
              (global-set-key [remap qa-original] 'qa-remapped))"""]
        elif case == "input-key-count":
            editor_arguments += ["--eval", """(progn
              (defvar qa-initial-key-count nil)
              (global-set-key (kbd "C-c a")
                              (lambda () (interactive)
                                (setq qa-initial-key-count num-input-keys)))
              (global-set-key (kbd "C-c b")
                              (lambda (prefix) (interactive "P")
                                (insert (format ":%S:%s" prefix
                                                (- num-input-keys qa-initial-key-count))))))"""]
        elif case == "repeat-with-prefix":
            editor_arguments += ["--eval", """(progn
              (defun qa-repeat-insert (count)
                (interactive "p")
                (insert (make-string count ?x)))
              (global-set-key (kbd "C-c r") 'qa-repeat-insert))"""]
        elif case == "recursive-minibuffer-resize":
            result_file = Path(root) / "recursive-result"
            measure_file = Path(root) / "recursive-measure"
            state_form = r"""(progn
              (add-hook 'minibuffer-setup-hook
                        (lambda ()
                          (when (= (minibuffer-depth) 1)
                            (setq-local truncate-lines t hscroll-margin 0))))
              (defvar qa-levels nil)
              (defun qa-read-outer ()
                (interactive)
                (let ((text (read-from-minibuffer "Outer prompt: " (make-string 150 ?x))))
                  (write-region (prin1-to-string
                                  (list (equal text (concat (make-string 150 ?x) "z"))
                                        (reverse qa-levels)))
                                nil RESULT-FILE nil 'silent)))
              (defun qa-read-inner ()
                (interactive)
                (let ((enable-recursive-minibuffers t))
                  (condition-case nil (read-from-minibuffer "Nested input> ")
                    (quit (princ "QA-INNER-EXIT" 'external-debugging-output)))))
              (defun qa-measure ()
                (interactive)
                (push (list (minibuffer-depth) (frame-width)
                            (window-total-height) (point) (window-start) (window-hscroll))
                      qa-levels)
                (write-region (number-to-string (length qa-levels)) nil MEASURE-FILE nil 'silent))
              (global-set-key (kbd "C-c o") 'qa-read-outer)
              (define-key minibuffer-local-map (kbd "C-c i") 'qa-read-inner)
              (define-key minibuffer-local-map (kbd "C-c m") 'qa-measure))"""
            state_form = state_form.replace("RESULT-FILE", json.dumps(str(result_file)))
            editor_arguments += ["--eval", state_form.replace("MEASURE-FILE", json.dumps(str(measure_file)))]
        elif case in ("recursive-minibuffer", "recursive-minibuffer-quit"):
            result_file = Path(root) / "recursive-result"
            state_form = """(progn
              (defvar qa-inner-text nil)
              (add-hook 'minibuffer-exit-hook
                        (lambda ()
                          (when (= (minibuffer-depth) 2)
                            (princ "QA-INNER-EXIT" 'external-debugging-output))))
              (defun qa-read-outer (text)
                (interactive "sOuter prompt: ")
                (write-region (concat (or qa-inner-text "missing") ":" text)
                              nil RESULT-FILE nil 'silent))
              (defun qa-read-inner (text)
                (interactive "sNested input> ")
                (when enable-recursive-minibuffers
                  (error "Recursive minibuffer permission leaked into command body"))
                (setq qa-inner-text text))
              (put 'qa-read-inner 'enable-recursive-minibuffers t)
              (global-set-key (kbd "C-c o") 'qa-read-outer)
              (define-key minibuffer-local-map (kbd "C-c i") 'qa-read-inner))"""
            editor_arguments += ["--eval", state_form.replace("RESULT-FILE", json.dumps(str(result_file)))]
        elif case == "repeat-complex-command":
            editor_arguments += ["--eval", r"""(progn
              (defvar qa-prompt-command nil)
              (add-hook 'minibuffer-setup-hook
                        (lambda ()
                          (when (equal (minibuffer-prompt) "Text to insert: ")
                            (setq qa-prompt-command current-minibuffer-command))))
              (defun qa-insert-text (text prefix)
                (interactive "sText to insert: \nP")
                (unless (eq qa-prompt-command 'qa-insert-text)
                  (error "Wrong command in minibuffer setup hook: %S" qa-prompt-command))
                (unless (equal prefix '(4)) (error "Wrong prefix: %S" prefix))
                (when current-minibuffer-command (error "Minibuffer command binding leaked"))
                (insert text))
              (global-set-key (kbd "C-c r") 'qa-insert-text))"""]
        elif case == "startup-narrow-tty":
            state_form = ('(progn (write-region (prin1-to-string (list (frame-width) (frame-height))) nil '
                          + json.dumps(str(target)) + " nil 'silent) (kill-emacs))")
            editor_arguments += ["--eval", state_form]
        elif case == "startup-mx-prefix":
            state_form = r"""(progn
              (defvar qa-prefix-results nil)
              (defun qa-prefix-probe (arg)
                (interactive "P")
                (push (list arg current-prefix-arg prefix-arg
                            (eq this-command 'qa-prefix-probe)
                            (eq real-this-command 'qa-prefix-probe)
                            (equal (key-description (this-command-keys-vector))
                                   "M-x q a - p r e f i x - p r o b e RET"))
                      qa-prefix-results))
              (let ((prefix-arg 99) (command-history nil))
                (execute-extended-command '(4) "qa-prefix-probe")
                (execute-extended-command 7 "qa-prefix-probe")
                (execute-extended-command nil "qa-prefix-probe")
                (write-region (prin1-to-string
                               (list (reverse qa-prefix-results) prefix-arg
                                     (equal command-history
                                            '((qa-prefix-probe nil)
                                              (qa-prefix-probe 7)
                                              (qa-prefix-probe '(4))))))
                              nil PATH nil 'silent))
              (kill-emacs))"""
            editor_arguments += ["--eval", state_form.replace("PATH", json.dumps(str(target)))]
        elif case == "startup-ding-macro":
            state_form = r"""(progn
              (global-set-key [f9] (lambda () (interactive) (ding)))
              (global-set-key [f10] (lambda () (interactive) (ding t)))
              (global-unset-key (kbd "C-c u"))
              (let* ((stop (condition-case err (execute-kbd-macro [f9 ?A])
                             (error (car err))))
                     (undefined (condition-case err (execute-kbd-macro [3 ?u ?Z])
                                  (error (car err))))
                     (ring-bell-function (lambda () (insert "R"))))
                (execute-kbd-macro [f10 ?B])
                (write-region (prin1-to-string
                               (list stop undefined
                                     (buffer-substring-no-properties (point-min) (point-max))))
                              nil PATH nil 'silent))
              (kill-emacs))"""
            editor_arguments += ["--eval", state_form.replace("PATH", json.dumps(str(target)))]
        elif case == "startup-init-separator":
            state_form = ("(progn (write-region (prin1-to-string global-font-lock-mode) nil "
                          + json.dumps(str(target)) + " nil 'silent) (kill-emacs))")
            editor_arguments += ["--eval", state_form, "--", "--batch", "--script"]
        child = subprocess.Popen(
            editor_arguments,
            stdin=slave, stdout=slave, stderr=slave,
            preexec_fn=setup, close_fds=True, env=environment,
        )
        os.close(slave)
        transcript = bytearray()
        deadline = time.monotonic() + (
            25 if case in ("recover-session", "terminal-mouse-confirmation-click",
                           "terminal-popup-macro", "terminal-popup-resize", "untimed-quit-event", "quoted-terminal-input") else 120
        )

        def pump():
            if select.select([master], [], [], 0.02)[0]:
                try:
                    chunk = os.read(master, 65536)
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
                    chunk = b""
                transcript.extend(chunk)
                if len(transcript) > 4 * 1024 * 1024:
                    del transcript[:len(transcript) - 4 * 1024 * 1024]

        def wait_for(predicate, description):
            while not predicate():
                pump()
                status = child.poll()
                if status is not None:
                    raise AssertionError(f"editor exited ({status}) before {description}: {plain(transcript)[-3000:]}")
                if time.monotonic() >= deadline:
                    raise AssertionError(f"timeout waiting for {description}: {plain(transcript)[-3000:]}")

        def send(data):
            while data:
                sent = os.write(master, data)
                data = data[sent:]

        try:
            if case in ("startup-init-separator", "startup-narrow-tty", "startup-ding-macro", "startup-mx-prefix"):
                while child.poll() is None:
                    pump()
                    if time.monotonic() >= deadline:
                        raise AssertionError(f"startup probe did not quit: {plain(transcript)[-3000:]}")
                assert child.returncode == 0, (child.returncode, plain(transcript)[-3000:])
                return {"status": child.returncode, "state": target.read_text()}
            wait_for(lambda: b"\x1b[" in transcript and "sample.dat" in plain(transcript), "first frame")
            marker = "TTY-READY"
            ready_form = "(message (string " + " ".join(str(ord(c)) for c in marker) + "))"
            configuration = "(progn (when noninteractive (error \"Editor started as batch\")) (setq-local require-final-newline nil) "
            if case == "controls":
                configuration += "(dolist (code '(20 21 22 23 28 29 30 31)) (global-set-key (vector code) (eval (list 'lambda nil '(interactive) (list 'insert (format \"<%d>\" code)))))) "
            configuration += ready_form + ")"
            send(b"\x1b:" + configuration.encode() + b"\r")
            wait_for(lambda: marker in plain(transcript), "configuration result")
            if case == "controls":
                send(bytes([28, 29, 30, 31]))
            elif case == "bracketed-paste-macro":
                send(b"\x18(")
                wait_for(lambda: "Defining kbd macro" in plain(transcript), "macro recording")
                send(bracketed_paste)
                wait_for(lambda: "second" in plain(transcript), "pasted text")
                send(b"\x18)\x18e\x03r")
            elif case in ("isearch-paste-macro", "isearch-paste-binding"):
                send(b"\x18(")
                wait_for(lambda: "Defining kbd macro" in plain(transcript), "macro recording")
                transcript.clear()
                send(b"\x13")
                wait_for(lambda: "I-search:" in plain(transcript), "search prompt")
                send(b"\x1b[200~" + "日本語".encode() + b"\x1b[201~")
                if case == "isearch-paste-binding":
                    wait_for(lambda: paste_marker.exists() and paste_marker.stat().st_size > 0,
                             "custom pasted query")
                else:
                    wait_for(lambda: "I-search: 日本語" in plain(transcript), "pasted query")
                send(b"\r\x18)\x1b<\x18e\x03r")
            elif case in ("truncated-split-coordinates", "hscroll-split-coordinates",
                          "hscroll-end-coordinates", "hscroll-right-margin", "numbered-split-hit",
                          "numbered-offset-wrap", "numbered-offset-crossing", "numbered-offset-motion"):
                send(b"\x03s")
                wait_for(lambda: "QA-SPLIT" in plain(transcript), "split windows")
                if case == "numbered-split-hit":
                    numbered_row = "$ 2 " + "x" * 34 + "$|   $ 2 " + "x" * 30 + "$"
                    wait_for(lambda: numbered_row in plain(transcript), "numbered and scrolled row")
                if case == "numbered-offset-wrap":
                    positive = "108 07 " + "x" * 31 + "\\"
                    wait_for(lambda: positive in plain(transcript), "positive line offset")
                    transcript.clear()
                    send(b"\x03n")
                    negative = " 92 07 " + "x" * 31 + "\\"
                    wait_for(lambda: negative in plain(transcript), "negative line offset")
                if case == "numbered-offset-crossing":
                    before = "998 07 " + "x" * 31 + "\\"
                    after = "1000 09 " + "x" * 30 + "\\"
                    wait_for(lambda: before in plain(transcript) and after in plain(transcript),
                             "line numbers on both sides of the width change")
                if case == "numbered-offset-motion":
                    send(b"\x03g")
                    wait_for(lambda: "QA-POINT" in plain(transcript), "point placed")
                    send(b"\x0e" * 7 + b"\x10" * 6)
                if case == "hscroll-right-margin":
                    send(b"\x1b[<0;79;2M\x1b[<0;79;2m")
                    wait_for(lambda: "QA-MARGIN-HIT" in plain(transcript), "margin click")
                send(b"\x03r")
            elif case == "split-terminal-utf8":
                for lead, tail in ((b"\xe6\x97", b"\xa5"), (b"\x1b\xc3", b"\xa9")):
                    send(lead)
                    split_until = time.monotonic() + 0.15
                    while time.monotonic() < split_until:
                        pump()
                    send(tail)
                send(b"\x03r")
            elif case in ("raw-paste-after-sit-for", "inherited-paste-after-sit-for"):
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: "QA-WAIT-PASTE" in plain(transcript), "waiting for paste")
                send(b"\x1b[200~" + paste.encode() + b"\x1b[201~" + after_paste)
            elif case == "terminal-input-method-minibuffer-exit":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: "QA-METHOD-EXIT>" in plain(transcript), "minibuffer input method")
                send(b"a")
            elif case == "terminal-input-method-following":
                transcript.clear()
                send(b"a")
                wait_for(method_ready_file.exists, "nested input method read")
                send(b"\x03r")
            elif case == "terminal-command-input-method":
                transcript.clear()
                send(b"\x03b")
                wait_for(lambda: "QA-BEFORE-INPUT-METHOD" in plain(transcript), "echo before input method")
                send(b"a" + "語".encode() + b"\x03r")
            elif case == "quoted-terminal-input":
                transcript.clear()
                send(b"\x11141\r\x11" + "é".encode())
                wait_for(lambda: "aé" in plain(transcript), "quoted octal and Unicode characters")
                send(b"\x11")
                for _ in range(5):
                    pump()
                send(b"\x07\x03r")
                wait_for(lambda: "QA-INHERITED>" in plain(transcript), "inherited input prompt")
                send("日".encode())
                wait_for(lambda: "METHOD>" in plain(transcript), "input method prompt")
                send(b"xa")
                wait_for(lambda: "SEQUENCE>" in plain(transcript), "input method key sequence")
                send(b"d")
                wait_for(lambda: "PREFIX>" in plain(transcript), "input method prefix sequence")
                send(b"\x03a")
            elif case == "raw-terminal-input":
                send(b"\x03a")
                wait_for(lambda: "RAW>" in plain(transcript), "raw input prompt")
                send(b"\xe6")
                wait_for(lambda: raw_marker.exists() and raw_marker.read_text() == "230",
                         "first raw byte received before the rest")
                send(b"\x97\xa5")
                wait_for(lambda: raw_marker.read_text() == "done", "raw input completed")
                send(b"\x03b")
                wait_for(lambda: "KEY>" in plain(transcript), "key sequence prompt")
                send("日日".encode() + b"\x03r")
            elif case == "invalid-terminal-utf8":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: "QSTR>" in plain(transcript), "reading keyboard bytes")
                send(b"\xff\xc3(\xc0A\xe2\x82!")
            elif case == "unicode-file-completion":
                transcript.clear()
                send(b"\x18\x06")
                wait_for(lambda: "Find file:" in plain(transcript), "find file prompt")
                send(b"caf\t\r")
                wait_for(lambda: "元の内容" in plain(transcript), "file opened")
                send(b"\x03r")
            elif case == "recover-session":
                send(b"\x03o")
                wait_for(lambda: "QA-SESSION-SELECTED" in plain(transcript), "session listed")
                transcript.clear()
                send(b"\x03\x03")
                wait_for(lambda: "Recover " in plain(transcript), "session recovery confirmation")
                transcript.clear()
                send(b"y")
                wait_for(lambda: "Recover auto save file" in plain(transcript),
                         "file recovery confirmation")
                send(b"yes\r\x03r")
            elif case in ("terminal-hangup", "terminal-termination"):
                send(b"\x03r")
                wait_for(lambda: ready_file.exists() and ready_file.read_text() == "ready",
                         "unsaved edit ready")
                if case == "terminal-hangup":
                    os.close(master)
                    master = None
                    child.wait(timeout=8)
                else:
                    child.send_signal(signal.SIGTERM)
                    while child.poll() is None:
                        pump()
                        if time.monotonic() >= deadline:
                            raise AssertionError("editor did not exit after SIGTERM")
                autosave = Path(root) / "#sample.dat#"
                paths = (result_file, autosave, target)
                missing = [path.name for path in paths if not path.is_file()]
                assert not missing, (child.returncode, missing)
                saved = b"|".join(path.read_bytes() for path in paths)
                return {"status": child.returncode, "frame": True, "saved": saved.hex()}
            elif case == "undo":
                send(b"abc\x01\x05X\x1f")
            elif case in (
                "command-remapping", "set-message-function", "line-motion-fields", "command-event-frame",
                "keyboard-macro-seek", "keyboard-macro-replacement", "keyboard-macro-aset",
                "narrowed-minibuffer-contents", "quoted-filename-substitution", "filename-env-expander"
            ):
                send(b"\x03r")
            elif case in ("clear-echo-message", "preserve-echo-message"):
                transcript.clear()
                send(b"\x03m")
                wait_for(lambda: "QA-STALE-MESSAGE" in plain(transcript), "echo message")
                send(b"\x03r")
            elif case == "pre-command-replacement":
                send(b"\x15\x03r")
            elif case == "input-key-count":
                send(b"\x03ax\x153\x03b")
            elif case == "nonmacro-event-count":
                send(b"\x03ax\x03r")
            elif case == "numeric-prefix-sequences":
                send(b"\x15\x15\x03r\x1512\x03r\x15-3\x03r\x1512\x153\x03r")
            elif case in ("resize-during-sit-for", "resize-during-sleep-for", "resize-during-redisplay"):
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: "QA-WAIT-RESIZE" in plain(transcript), "Lisp wait started")
                transcript.clear()
                fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 28, 90, 0, 0))
                if case == "resize-during-redisplay":
                    resize_gate.touch()
                if case != "resize-during-sleep-for":
                    wait_for(lambda: b"\x1b[27;1H" in transcript, "redisplay while waiting for input")
            elif case == "momentary-display":
                for reply in (b" ", b"X"):
                    transcript.clear()
                    send(b"\x03o")
                    wait_for(lambda: "QA-MOMENTARY" in plain(transcript), "temporary display")
                    send(reply)
                    wait_for(lambda: "QA-RESUMED" in plain(transcript), "temporary display exit")
            elif case in ("startup-init-order", "startup-hook-quit"):
                send(b"\x03r")
            elif case in ("startup-ansi8", "startup-ansi256"):
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: b"QA-INDEXED-COLOR" in transcript, "indexed color redisplay")
                color_code = rb"\x1b\[3[0-7]m" if case == "startup-ansi8" else rb"\x1b\[(?:38|48);5;67m"
                assert re.search(color_code, transcript), bytes(transcript[-500:])
                forbidden_color = rb"\x1b\[(?:38|48);[25];" if case == "startup-ansi8" else rb"\x1b\[(?:38|48);2;"
                assert not re.search(forbidden_color, transcript)
            elif case == "terminal-popup-resize":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: "Choices" in plain(transcript), "popup menu before resize")
                transcript.clear()
                fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 28, 90, 0, 0))
                wait_for(lambda: b"\x1b[27;1H" in transcript and "Choices" in plain(transcript),
                         "popup menu redrawn at the new terminal size")
                send(b"\r")
            elif case == "terminal-popup-history":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: "Choices" in plain(transcript), "popup menu for input history")
                send(b"\x1b[B\r")
            elif case == "terminal-popup-macro":
                transcript.clear()
                send(b"\x18(\x03m")
                wait_for(lambda: "Choices" in plain(transcript), "popup menu during macro recording")
                send(b"\r\x18)\x03r")
            elif case == "terminal-popup-function":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: result_file.exists() or "QA-CUSTOM-MENU" in plain(transcript),
                         "popup function result")
                assert result_file.exists(), "built-in menu opened despite x-popup-menu-function"
            elif case in ("terminal-mouse-confirmation", "terminal-mouse-confirmation-click", "terminal-mouse-confirmation-wheel"):
                transcript.clear()
                send(b"\x1b[<0;3;1M\x1b[<0;3;1m")
                wait_for(lambda: "QA-MOUSE-QUESTION" in plain(transcript) or result_file.exists(),
                         "mouse confirmation menu")
                assert not result_file.exists(), result_file.read_text()
                if case == "terminal-mouse-confirmation-click":
                    send(b"\x1b[<0;73;20M\x1b[<0;73;20m")
                elif case == "terminal-mouse-confirmation-wheel":
                    send(b"\x1b[<65;73;20M\r")
                else:
                    send(b"\r")
            elif case in ("terminal-double-click", "terminal-triple-click"):
                transcript.clear()
                count = 2 if case == "terminal-double-click" else 3
                send(b"\x1b[<0;3;1M\x1b[<0;3;1m" * count)
                send(b"\x03r")
            elif case in ("elisp-truncated-fontification", "elisp-split-fontification", "elisp-combining-fontification"):
                wait_for(lambda: "visible" in plain(transcript), "Lisp line below truncated long lines")
                send(b"\x03r")
            elif case in HIDDEN_LINE_FOLLOW_UP:
                wait_for(lambda: "destination" in plain(transcript), "destination line displayed")
                send(b"\x0e" if case == "elisp-hidden-motion" else b"\x16")
                wait_for(lambda: "QA-NEXT-LINE" in plain(transcript), "next visible line")
                follow_up = HIDDEN_LINE_FOLLOW_UP[case]
                if follow_up:
                    send(follow_up)
                if case == "elisp-hidden-auto-scroll":
                    wait_for(lambda: "QA-AUTO-READY" in plain(transcript), "automatic scroll")
                send(b"\x03r")
            elif case == "elisp-hidden-lines":
                wait_for(lambda: "visible" in plain(transcript), "Lisp line below truncated long lines")
                send(b"\x1b[<0;4;1M\x1b[<0;4;1m\x03r")
            elif case == "elisp-edit":
                transcript.clear()
                send(b"\x03s")
                wait_for(lambda: "QA-CODE-READY" in plain(transcript), "indentation complete")
                send(b"\x1b\x06\x03r")
            elif case == "timed-read-event":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: "QA-TIMED-KEY>" in plain(transcript), "timed key prompt")
                send(b"g")
                wait_for(lambda: "EMPTY>" in plain(transcript), "timed empty prompt")
            elif case == "untimed-quit-event":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: "QA-ORDINARY>" in plain(transcript), "ordinary C-g prompt")
                send(b"\x07")
                wait_for(lambda: "CUSTOM-QUIT" in plain(transcript), "custom quit prompt")
                send(b"\x1c")
                wait_for(lambda: "INHIBITED-KEY" in plain(transcript), "inhibited quit prompt")
                send(b"\x1c")
                wait_for(lambda: "TIMED-CUSTOM-QUIT" in plain(transcript), "timed quit prompt")
                send(b"\x1c")
                wait_for(lambda: "TIMED-INHIBITED" in plain(transcript), "timed inhibited quit prompt")
                send(b"\x1c")
            elif case in ("resize-split-windows", "resize-fixed-window", "resize-too-small",
                          "resize-tiny-minibuffer", "resize-live-minibuffer", "resize-live-wrapped-minibuffer",
                      "resize-live-growing-minibuffer", "resize-live-minibuffer-viewport",
                      "resize-live-minibuffer-cancel"):
                send(b"\x03s")
                wait_for(lambda: "QA-SPLIT" in plain(transcript), "split windows")
                sizes = ((None, (19, 55), (3, 6), (35, 97))
                         if case in ("resize-too-small", "resize-tiny-minibuffer", "resize-live-minibuffer")
                         else (None, (19, 63), (35, 97)))
                live = case in ("resize-live-minibuffer", "resize-live-wrapped-minibuffer",
                                "resize-live-growing-minibuffer", "resize-live-minibuffer-viewport")
                viewport = case == "resize-live-minibuffer-viewport"
                cancels = case == "resize-live-minibuffer-cancel"
                live |= cancels
                grows = viewport or cancels or case == "resize-live-growing-minibuffer"
                wraps = grows or case == "resize-live-wrapped-minibuffer"
                minibuffer_input = (b"begin-0123456789-ABCDEFGHIJKLMNOPQRSTUVWXYZ-tail"
                                    if wraps else b"abcdefghijkl")
                if grows:
                    sizes = (None, (24, 55), (24, 45), (35, 97))
                    minibuffer_input = b"begin-0123456789-ABCDEFGHIJKLMNOPQRSTUVWXYZ-0123456789-abcdefghijklmnopqrstuvwxyz-1234567890-tail"
                elif wraps:
                    sizes = (None, (19, 55), (12, 20), (35, 97))
                if viewport:
                    minibuffer_input = (b"begin-0123456789-ABCDEFGHIJKLMNOPQRSTUVWXYZ-0123456789-"
                                        b"abcdefghijklmnopqrstuvwxyz-1234567890-ABCDEFGHIJKLMNOPQRSTUVWXYZ-"
                                        b"0123456789-abcdefghijklmnopqrstuvwxyz-tail")
                if cancels:
                    minibuffer_input = b"0123456789" * 29 + b"tail"
                for step, size in enumerate(sizes, 1):
                    transcript.clear()
                    if live and step == 3:
                        send(b"\x03p")
                        wait_for(lambda: "Q>" in plain(transcript), "minibuffer prompt before resizing")
                        send(minibuffer_input)
                        initial = "tail" if grows else "Q>" + minibuffer_input.decode()
                        if viewport:
                            send(b"\x03h")
                            wait_for(lambda: mini_measurement.exists() and mini_measurement.read_text() == "1",
                                     "initial minibuffer measured")
                        else:
                            wait_for(lambda: initial in plain(transcript), "input before resizing")
                        transcript.clear()
                    if size is not None:
                        rows, columns = size
                        fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
                        if cancels and step == 4:
                            marker = f"{columns} {rows}"
                            wait_for(lambda: resize_marker.exists() and resize_marker.read_text() == marker,
                                     "frame resized after cancellation")
                            continue
                        if cancels and step == 3:
                            marker = f"{columns} {rows}"
                            wait_for(lambda: resize_marker.exists() and resize_marker.read_text() == marker,
                                     "minibuffer resized before cancellation")
                            send(b"\x03h")
                            wait_for(lambda: mini_measurement.exists() and mini_measurement.read_text() == "1",
                                     "expanded minibuffer measured")
                            send(b"\x07")
                            wait_for(lambda: mini_measurement.read_text() == "aborted", "minibuffer cancelled")
                            transcript.clear()
                            send(b"\x03q")
                            wait_for(lambda: "R>" in plain(transcript), "next minibuffer prompt")
                            send(b"fresh\x03h\r")
                            wait_for(lambda: mini_measurement.read_text() == "2", "new minibuffer measured")
                            continue
                        if viewport and step >= 3:
                            marker = f"{columns} {rows}"
                            wait_for(lambda: resize_marker.exists() and resize_marker.read_text() == marker,
                                     "minibuffer resized")
                            send(b"\x03h")
                            expected_measurements = "2" if step == 3 else "4"
                            wait_for(lambda: mini_measurement.read_text() == expected_measurements,
                                     "minibuffer measured")
                            if step == 3:
                                send(b"\x03b\x03h")
                                wait_for(lambda: mini_measurement.read_text() == "3", "cursor moved")
                            else:
                                send(b"z\r")
                            continue
                        if live and step >= 3:
                            expected = (minibuffer_input[-2:].decode() if step == 3 or grows
                                        else "Q>" + minibuffer_input.decode())
                            wait_for(lambda: expected in plain(transcript), "minibuffer redrawn without a key")
                            send(b"\x03h")
                            wait_for(lambda: mini_measurement.exists() and
                                     mini_measurement.read_text() == str(step - 2), "minibuffer measured")
                            if step == 4:
                                send(b"z\r")
                            continue
                        if size == (3, 6):
                            # An impossible layout leaves the windows unchanged.
                            # Process the resize before asking for geometry.
                            resize_deadline = time.monotonic() + 0.5
                            while time.monotonic() < resize_deadline:
                                pump()
                        else:
                            marker = f"{columns} {rows}"
                            wait_for(lambda: resize_marker.exists() and resize_marker.read_text() == marker,
                                     "resize hook")
                    if case == "resize-tiny-minibuffer" and size == (3, 6):
                        transcript.clear()
                        send(b"\x03p")
                        wait_for(lambda: "Q>" in plain(transcript), "tiny minibuffer prompt")
                        send(b"abcdefghijkl")
                        wait_for(lambda: "$ijkl" in plain(transcript), "end of minibuffer input visible")
                        send(b"\x03h\r")
                    send(b"\x03m")
                    wait_for(lambda: measure_marker.exists() and measure_marker.read_text() == str(step),
                             "layout measured")
                send(b"\x03r")
            elif case == "term-child-resize":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: "QA-TERM-READY" in plain(transcript), "terminal child ready")
                fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 96, 0, 0))
            elif case == "key-sequence-prompt":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: "QA-KEY-SEQUENCE>" in plain(transcript), "key sequence prompt")
                send(b"g")
            elif case == "password-input":
                transcript.clear()
                send(b"\x18(\x03p")
                for prompt in ("QA-PASSWORD>", "Confirm password:"):
                    wait_for(lambda: prompt in plain(transcript), "password prompt")
                    transcript.clear()
                    send(b"~P7!")
                    wait_for(lambda: "****" in plain(transcript) or "~P7!" in plain(transcript),
                             "password masking")
                    assert "~P7!" not in plain(transcript), "dummy password was displayed in plaintext"
                    send(b"\r")
                send(b"\x18)\x03r")
            elif case == "keyboard-macro-read-past-end":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: b"READ-PHYSICAL-KEY" in transcript, "physical key poll")
                send(b"g")
            elif case == "keyboard-macro-termination":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: b"MACRO-LOOP" in transcript, "empty macro replay")
                send(b"\x07")
            elif case == "record-keyboard-macro":
                send(b"\x18(abc\x18)\x18e")
                send(b"\x18(Z")
                wait_for(lambda: "Z" in plain(transcript), "second recording")
                send(b"\x07")
                wait_for(lambda: "Quit" in plain(transcript), "recording abort")
                send(b"\x03r")
            elif case == "named-keyboard-macro":
                transcript.clear()
                send(b"\x153\x03r\x03t")
                wait_for(lambda: any(marker in plain(transcript) for marker in
                                     ("QA-MACRO-READY", "QA-MACRO-FAILED", "Wrong type argument")),
                         "named macro replay")
                assert "QA-MACRO-READY" in plain(transcript), plain(transcript)[-1200:]
                send(b"\x03x\x03h")
            elif case == "command-query":
                for keys, prompt, reply in (
                    (b"\x03r", "QA-SHORT-QUERY?", b"n"),
                    (b"\x03r", "QA-SHORT-QUERY?", b"y"),
                    (b"\x03l", "QA-LONG-QUERY?", b"yes\r"),
                ):
                    transcript.clear()
                    send(keys)
                    wait_for(lambda: prompt in plain(transcript), "command confirmation")
                    send(reply)
            elif case == "minibuffer-replace-input":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: "QA-CHOICE>" in plain(transcript), "completion prompt")
                for length, character in enumerate(b"invalid", 1):
                    send(bytes([character]))
                    wait_for(lambda: "invalid"[:length] in plain(transcript), "invalid completion input")
                send(b"\r")
                wait_for(lambda: "No match" in plain(transcript), "invalid completion feedback")
                send(b"\x01\x0balpha\r")
                wait_for(lambda: "QA-CHOICE-ACCEPTED" in plain(transcript), "completion accepted")
            elif case == "read-minibuffer-properties":
                transcript.clear()
                send(b"\x03r")
                for prompt in ("QA-PLAIN>", "Rich input#"):
                    wait_for(lambda: prompt in plain(transcript), "property test prompt")
                    send(b"\r")
            elif case == "minibuffer-completion-help":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: "QA-COMPLETE>" in plain(transcript), "completion prompt")
                send(b"?")
                wait_for(lambda: "amber" in plain(transcript) and "azure" in plain(transcript),
                         "completion candidates")
                send(b"\x1bv")
                wait_for(lambda: "QA-COMPLETIONS-SELECTED" in plain(transcript), "completion window selected")
                send(b"\r")
                wait_for(lambda: "QA-COMPLETION-CHOSEN" in plain(transcript), "completion selection")
            elif case == "key-echo-display-function":
                transcript.clear()
                send(b"\x15")
                no_echo_until = time.monotonic() + 0.7
                while time.monotonic() < no_echo_until:
                    pump()
                assert "C-u" not in plain(transcript), "display handler did not suppress key echo"
                send(b"12")
                wait_for(lambda: "QA-KEY-ECHO" in plain(transcript), "rewritten numeric prefix echo")
                send(b"X\x03r")
            elif case == "prefix-help":
                transcript.clear()
                send(b"\x18\x08")
                wait_for(lambda: result_file.exists() or "undefined" in plain(transcript),
                         "prefix help")
                assert result_file.exists(), plain(transcript)[-1200:]
            elif case in ("prefix-echo", "prefix-echo-no-help", "prefix-echo-disabled"):
                transcript.clear()
                send(b"\x15")
                no_echo_until = time.monotonic() + 0.3
                while time.monotonic() < no_echo_until:
                    pump()
                assert "C-u" not in plain(transcript), "prefix echoed before echo-keystrokes delay"
                if case != "prefix-echo-disabled":
                    wait_for(lambda: "C-u" in plain(transcript), "universal argument echo")
                send(b"12")
                if case != "prefix-echo-disabled":
                    no_echo_until = time.monotonic() + 0.3
                    while time.monotonic() < no_echo_until:
                        pump()
                    assert "C-u 12" not in plain(transcript), "numeric prefix echoed too early"
                    wait_for(lambda: "C-u 12" in plain(transcript), "numeric prefix echo")
                else:
                    no_echo_until = time.monotonic() + 1.0
                    while time.monotonic() < no_echo_until:
                        pump()
                    assert "C-u" not in plain(transcript), "disabled prefix echo was displayed"
                send(b"X")
                if case != "prefix-echo-disabled":
                    transcript.clear()
                    send(b"\x18")
                    wait_for(lambda: "C-x" in plain(transcript), "incomplete key sequence echo")
                if case == "prefix-echo":
                    wait_for(lambda: "for help)" in plain(transcript), "incomplete key sequence help")
                elif case == "prefix-echo-no-help":
                    pump()
                    assert "for help)" not in plain(transcript), "disabled key sequence help was displayed"
            elif case == "repeat-with-prefix":
                send(b"\x15\x03r\x18z")
            elif case == "recursive-minibuffer-resize":
                transcript.clear()
                send(b"\x03o")
                wait_for(lambda: "xxxxxxxx" in plain(transcript), "scrolled outer prompt")
                send(b"\x03m")
                wait_for(lambda: measure_file.exists() and measure_file.read_text() == "1", "outer measured")
                send(b"\x03i")
                wait_for(lambda: "Nested input>" in plain(transcript), "inner prompt")
                send(b"\x03m")
                wait_for(lambda: measure_file.read_text() == "2", "inner measured")
                fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 180, 0, 0))
                pause = time.monotonic() + 0.6
                while time.monotonic() < pause:
                    pump()
                send(b"\x07")
                wait_for(lambda: "QA-INNER-EXIT" in plain(transcript), "inner cancellation")
                send(b"\x03m")
                wait_for(lambda: measure_file.read_text() == "3", "outer resumed")
                send(b"z\r")
            elif case in ("recursive-minibuffer", "recursive-minibuffer-quit"):
                transcript.clear()
                send(b"\x03o")
                wait_for(lambda: "Outer prompt: " in plain(transcript), "outer prompt")
                send(b"\x03i")
                denied = "Command attempted to use minibuffer while in minibuffer"
                wait_for(lambda: any(text in plain(transcript) for text in ("Nested input>", denied)),
                         "inner prompt")
                assert denied not in plain(transcript), denied
                if case == "recursive-minibuffer-quit":
                    send(b"discarded\x07")
                    wait_for(lambda: "QA-INNER-EXIT" in plain(transcript), "inner cancellation")
                else:
                    send(b"inner\r")
                send(b"outer\r")
            elif case == "repeat-complex-command":
                transcript.clear()
                send(b"\x15\x03r")
                wait_for(lambda: "Text to insert: " in plain(transcript), "command argument prompt")
                send(b"repeated\r")
                send(b"\x18\x1b\x1b")
                wait_for(lambda: "Redo: " in plain(transcript), "repeat command prompt")
                send(b"\r")
            if case in ("split-terminal-utf8", "raw-terminal-input", "raw-paste-after-sit-for", "inherited-paste-after-sit-for", "quoted-terminal-input", "terminal-command-input-method", "terminal-input-method-following", "terminal-input-method-minibuffer-exit", "invalid-terminal-utf8",
                        "unicode-file-completion", "recover-session", "recursive-minibuffer",
                        "recursive-minibuffer-quit", "recursive-minibuffer-resize", "prefix-help",
                        "startup-init-order", "startup-hook-quit", "startup-ansi8", "startup-ansi256", "terminal-double-click", "terminal-triple-click", "terminal-mouse-confirmation", "terminal-mouse-confirmation-click", "terminal-mouse-confirmation-wheel", "terminal-popup-function", "terminal-popup-macro", "terminal-popup-history", "terminal-popup-resize", "resize-during-sit-for", "resize-during-sleep-for", "resize-during-redisplay", "elisp-edit", "elisp-truncated-fontification", "elisp-split-fontification", "elisp-combining-fontification", "elisp-hidden-lines", *HIDDEN_LINE_FOLLOW_UP, "timed-read-event",
                        "untimed-quit-event", "term-child-resize", "key-sequence-prompt"):
                wait_for(lambda: result_file.exists() and result_file.stat().st_size > 0,
                         "command result")
                saved = result_file.read_bytes()
                if case == "unicode-file-completion":
                    assert unicode_file.read_text() == "元の内容\n✓\n"
                elif case == "recover-session":
                    assert target.read_text() == "original\n"
            else:
                send(b"\x13" if case in ("prefix-echo", "prefix-echo-no-help") else b"\x18\x13")
                wait_for(lambda: target.stat().st_size > 0, "saved file")
                saved = target.read_bytes()
                if case == "isearch-paste-binding":
                    saved += b"\n" + paste_marker.read_bytes()
            send(b"\x18\x03")
            while child.poll() is None:
                pump()
                if time.monotonic() >= deadline:
                    raise AssertionError(f"editor did not quit: {plain(transcript)[-3000:]}")
            assert child.returncode == 0, (child.returncode, plain(transcript)[-3000:])
            return {"status": child.returncode, "frame": True, "saved": saved.hex()}
        finally:
            if child.poll() is None:
                # The unreaped session leader still owns this PID/group.
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                child.wait(timeout=5)
            if master is not None:
                os.close(master)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True)
    parser.add_argument("--case", choices=[
        "controls", "undo", "split-terminal-utf8", "raw-terminal-input", "raw-paste-after-sit-for", "inherited-paste-after-sit-for", "quoted-terminal-input", "terminal-command-input-method", "terminal-input-method-following", "terminal-input-method-minibuffer-exit", "invalid-terminal-utf8", "unicode-file-completion", "terminal-hangup", "terminal-termination", "recover-session", "bracketed-paste-macro", "isearch-paste-macro", "isearch-paste-binding", "truncated-split-coordinates", "hscroll-split-coordinates", "hscroll-end-coordinates", "hscroll-right-margin", "numbered-split-hit", "numbered-offset-wrap", "numbered-offset-crossing", "numbered-offset-motion", "clear-echo-message", "preserve-echo-message", "set-message-function", "key-echo-display-function", "momentary-display", "startup-init-order", "startup-hook-quit", "startup-ansi8", "startup-ansi256", "terminal-double-click", "terminal-triple-click", "terminal-mouse-confirmation", "terminal-mouse-confirmation-click", "terminal-mouse-confirmation-wheel", "terminal-popup-function", "terminal-popup-macro", "terminal-popup-history", "terminal-popup-resize", "resize-during-sit-for", "resize-during-sleep-for", "resize-during-redisplay", "elisp-edit", "elisp-truncated-fontification", "elisp-split-fontification", "elisp-combining-fontification", "elisp-hidden-lines", *HIDDEN_LINE_FOLLOW_UP, "timed-read-event", "untimed-quit-event", "term-child-resize", "resize-split-windows", "resize-fixed-window", "resize-too-small", "resize-tiny-minibuffer", "resize-live-minibuffer", "resize-live-wrapped-minibuffer", "resize-live-growing-minibuffer", "resize-live-minibuffer-viewport", "resize-live-minibuffer-cancel", "key-sequence-prompt", "command-remapping", "command-query", "command-event-frame", "named-keyboard-macro", "record-keyboard-macro", "keyboard-macro-seek", "keyboard-macro-replacement", "keyboard-macro-aset", "keyboard-macro-termination", "keyboard-macro-read-past-end", "pre-command-replacement", "input-key-count", "nonmacro-event-count", "numeric-prefix-sequences", "prefix-help", "prefix-echo", "prefix-echo-no-help", "prefix-echo-disabled", "minibuffer-replace-input", "minibuffer-completion-help", "read-minibuffer-properties", "quoted-filename-substitution", "filename-env-expander", "line-motion-fields", "password-input", "narrowed-minibuffer-contents", "recursive-minibuffer", "recursive-minibuffer-quit", "recursive-minibuffer-resize", "repeat-complex-command", "repeat-with-prefix", "startup-eval", "startup-load", "startup-funcall", "startup-init-separator", "startup-narrow-tty", "startup-ding-macro", "startup-mx-prefix",
    ], required=True)
    arguments = parser.parse_args()
    print(json.dumps(run(arguments.binary, arguments.case)))
