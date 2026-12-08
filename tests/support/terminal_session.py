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


def plain(data):
    data = re.sub(rb"\x1b\].*?(?:\x07|\x1b\\)", b"", data, flags=re.S)
    data = re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", data)
    data = re.sub(rb"\x1b[ -/]+[0-~]", b"", data)
    return data.decode("utf-8", "replace")


def run(binary, case):
    with tempfile.TemporaryDirectory(prefix="remacs-terminal-") as root:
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
        editor_arguments = [binary, "-Q", "-nw", str(target)]
        startup_form = '(insert (if noninteractive "wrong-batch" "startup"))'
        if case == "startup-eval":
            editor_arguments += ["--eval", startup_form]
        elif case == "startup-load":
            startup_file = Path(root) / "startup.el"
            startup_file.write_text(startup_form + "\n")
            editor_arguments += ["-l", str(startup_file)]
        elif case == "startup-funcall":
            editor_arguments += ["-f", "newline"]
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
              (define-key completion-list-mode-map (kbd "C-c t")
                (lambda () (interactive)
                  (choose-completion nil t t)
                  (with-current-buffer (window-buffer (active-minibuffer-window))
                    (exit-minibuffer))))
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
                (insert (completing-read "QA-CHOICE> " '("alpha") nil t))))"""]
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
                (write-region (prin1-to-string (list stop undefined (buffer-string)))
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
        deadline = time.monotonic() + 120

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
            elif case == "momentary-display":
                for reply in (b" ", b"X"):
                    transcript.clear()
                    send(b"\x03o")
                    wait_for(lambda: "QA-MOMENTARY" in plain(transcript), "temporary display")
                    send(reply)
                    wait_for(lambda: "QA-RESUMED" in plain(transcript), "temporary display exit")
            elif case == "timed-read-event":
                transcript.clear()
                send(b"\x03r")
                wait_for(lambda: "QA-TIMED-KEY>" in plain(transcript), "timed key prompt")
                send(b"g")
                wait_for(lambda: "EMPTY>" in plain(transcript), "timed empty prompt")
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
                send(b"invalid\r\x01\x0balpha\r")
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
                send(b"\x1bv\x03t")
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
            if case in ("recursive-minibuffer", "recursive-minibuffer-quit", "prefix-help",
                        "timed-read-event"):
                wait_for(lambda: result_file.exists() and result_file.stat().st_size > 0,
                         "command result")
                saved = result_file.read_bytes()
            else:
                send(b"\x13" if case in ("prefix-echo", "prefix-echo-no-help") else b"\x18\x13")
                wait_for(lambda: target.stat().st_size > 0, "saved file")
                saved = target.read_bytes()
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
            os.close(master)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True)
    parser.add_argument("--case", choices=[
        "controls", "undo", "clear-echo-message", "preserve-echo-message", "set-message-function", "key-echo-display-function", "momentary-display", "timed-read-event", "command-remapping", "command-query", "command-event-frame", "named-keyboard-macro", "record-keyboard-macro", "keyboard-macro-seek", "keyboard-macro-replacement", "keyboard-macro-aset", "keyboard-macro-termination", "keyboard-macro-read-past-end", "pre-command-replacement", "input-key-count", "nonmacro-event-count", "numeric-prefix-sequences", "prefix-help", "prefix-echo", "prefix-echo-no-help", "prefix-echo-disabled", "minibuffer-replace-input", "minibuffer-completion-help", "read-minibuffer-properties", "quoted-filename-substitution", "filename-env-expander", "line-motion-fields", "password-input", "narrowed-minibuffer-contents", "recursive-minibuffer", "recursive-minibuffer-quit", "repeat-complex-command", "repeat-with-prefix", "startup-eval", "startup-load", "startup-funcall", "startup-init-separator", "startup-narrow-tty", "startup-ding-macro", "startup-mx-prefix",
    ], required=True)
    arguments = parser.parse_args()
    print(json.dumps(run(arguments.binary, arguments.case)))
