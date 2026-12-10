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
                           (and (equal (tty-frame-at 0 0) (list frame 0 0))
                                (equal (tty-frame-at 80 24) (list frame 80 24))
                                (not (tty-frame-at -1 0))
                                (not (tty-frame-at 0 25))
                                (not (tty-frame-at 1.0 0)))
                           (terminal-parameter frame 'tty-focus-state)
                           (frame-focus-state frame)))
                    nil (getenv "QA_LOCAL_FRAME_FOCUS") nil 'silent))))
(defvar qa-local-mouse-previous-map nil)
(defvar qa-local-mouse-previous-help nil)
(global-set-key (kbd "C-c G")
  (lambda ()
    (interactive)
    (require 'icomplete)
    (let ((icomplete-compute-delay 0)
          (max-mini-window-height 5)
          (completion-styles '(basic)))
      (icomplete-vertical-mode 1)
      (unwind-protect
          (write-region (completing-read "Pick: " '("alpha" "alpine" "amber") nil t "a")
                        nil (getenv "QA_LOCAL_MOUSE") nil 'silent)
        (icomplete-vertical-mode -1)
        (icomplete-mode -1)))))
(global-set-key (kbd "C-c S")
  (lambda ()
    (interactive)
    (save-window-excursion
      (let ((buffer (generate-new-buffer " *Terminal Scroll Bounds*"))
            (scroll-error-top-bottom t)
            (next-screen-context-lines 2))
        (unwind-protect
            (progn
              (switch-to-buffer buffer)
              (dotimes (line 28) (insert (format "line %d\n" (1+ line))))
              (goto-char (point-min))
              (redisplay t)
              (write-region
               (prin1-to-string
                (mapcar (lambda (command)
                          (condition-case err
                              (progn (apply (car command) (cdr command))
                                     (list (point) (window-start)))
                            (error (list (car err) (point) (window-start)))))
                        '((scroll-up-command) (scroll-up) (scroll-up-command 0)
                          (scroll-up-command) (scroll-up-command)
                          (scroll-up-command -40) (scroll-down-command)
                          (scroll-down-command))))
               nil (getenv "QA_LOCAL_MOUSE") nil 'silent))
          (kill-buffer buffer))))))
(global-set-key (kbd "C-c T")
  (lambda (with-margin)
    (interactive "P")
    (save-window-excursion
      (let ((buffer (generate-new-buffer " *Terminal Scroll Point*"))
            (scroll-margin 0))
        (unwind-protect
            (progn
              (switch-to-buffer buffer)
              (dotimes (_ 79) (insert "line\n"))
              (insert (if with-margin "line" "line\n"))
              (write-region
               (prin1-to-string
                (mapcar (lambda (test)
                          (goto-char (nth 0 test))
                          (set-window-start nil (point))
                          (redisplay t)
                          (goto-char (nth 1 test))
                          (let ((scroll-margin (if with-margin 3 0)))
                            (condition-case err
                                (progn (apply (nth 2 test) (nthcdr 3 test))
                                       (when with-margin (redisplay t))
                                       (list (point) (window-start)))
                              (error (list (car err) (point) (window-start))))))
                        (if with-margin
                            '((1 1 scroll-up) (1 106 scroll-up 19)
                              (101 191 scroll-down 8) (101 141 scroll-down 8)
                              (1 1 scroll-up 79))
                          '((1 251 scroll-up 1) (1 251 scroll-down 1)
                            (201 51 scroll-up 1) (201 51 scroll-down 1)
                            (1 251 scroll-up) (1 251 scroll-down)
                            (1 251 scroll-up 0) (1 251 scroll-down 0)
                            (301 51 scroll-up)))))
               nil (getenv "QA_LOCAL_MOUSE") nil 'silent))
          (kill-buffer buffer))))))
(global-set-key (kbd "C-c Q")
  (lambda ()
    (interactive)
    (save-window-excursion
      (let ((buffer (generate-new-buffer " *Terminal Scroll Goal Column*")))
        (unwind-protect
            (progn
              (switch-to-buffer buffer)
              (dotimes (_ 40) (insert (make-string 120 ?x) "\n"))
              (write-region
               (prin1-to-string
                (mapcar (lambda (truncate)
                          (let ((line-move-visual t)
                                (truncate-lines truncate)
                                (truncate-partial-width-windows nil)
                                (goal-column 7)
                                (scroll-error-top-bottom nil))
                            (goto-char 1)
                            (set-window-start nil 1)
                            (redisplay t)
                            (scroll-up-command 1)
                            (let ((after-up (list (point) (window-start))))
                              (scroll-up-command 2)
                              (scroll-down-command 1)
                              (list after-up (point) (window-start)))))
                        '(nil t)))
               nil (getenv "QA_LOCAL_MOUSE") nil 'silent))
          (kill-buffer buffer))))))
(global-set-key (kbd "C-c O")
  (lambda (horizontal)
    (interactive "P")
    (save-window-excursion
      (let ((buffer (generate-new-buffer " *Terminal Scroll Preserve Position*"))
            (scroll-preserve-screen-position t)
            (scroll-error-top-bottom nil)
            (goal-column nil)
            (truncate-lines (and horizontal t)))
        (unwind-protect
            (progn
              (switch-to-buffer buffer)
              (let ((long-line (if horizontal (make-string 120 ?x) "abcdefghij")))
                (dotimes (row 100)
                  (insert (if (= row 21) "xx" long-line) "\n")))
              (write-region
               (prin1-to-string
                (mapcar
                 (lambda (previous)
                   (goto-char (if horizontal 273 31))
                   (set-window-start nil 1)
                   (when horizontal (set-window-hscroll nil 15))
                   (redisplay t)
                   (let ((last-command nil)) (scroll-up-command))
                   (let ((short-column (current-column))
                         (last-command (if horizontal 'scroll-up-command previous)))
                     (when horizontal (set-window-hscroll nil previous))
                     (scroll-up-command)
                     (list short-column (line-number-at-pos) (current-column)
                           (window-hscroll))))
                 (if horizontal '(0 5) '(scroll-up-command forward-char))))
               nil (getenv "QA_LOCAL_MOUSE") nil 'silent))
          (kill-buffer buffer))))))
(global-set-key (kbd "C-c I")
  (lambda ()
    (interactive)
    (save-window-excursion
      (let ((buffer (generate-new-buffer " *Terminal Scroll Wrapped Line*"))
            (truncate-lines nil)
            (truncate-partial-width-windows nil))
        (unwind-protect
            (progn
              (switch-to-buffer buffer)
              (insert (make-string 800 ?x))
              (goto-char (point-min))
              (redisplay t)
              (write-region
               (prin1-to-string
                (mapcar (lambda (step)
                          (condition-case err
                              (progn (apply (car step) (cdr step))
                                     (list (point) (window-start)))
                            (error (list (car err) (point) (window-start)))))
                        '((scroll-up-line) (scroll-up-line 2) (scroll-down-line)
                          (scroll-up-line (2)) (scroll-up-line 0) (scroll-down-line 10)
                          (scroll-down-line) (scroll-down-line -1))))
               nil (getenv "QA_LOCAL_MOUSE") nil 'silent))
          (kill-buffer buffer))))))
(defvar qa-local-priority-mode nil)
(global-set-key (kbd "C-c N")
  (lambda ()
    (interactive)
    (save-window-excursion
      (let* ((buffer (generate-new-buffer " *Terminal Key Priority*"))
             (high (make-sparse-keymap))
             (low (make-sparse-keymap))
             (qa-local-priority-mode t)
             (minor-mode-map-alist (list (cons 'qa-local-priority-mode high)))
             events)
        (unwind-protect
            (progn
              (switch-to-buffer buffer)
              (use-local-map low)
              (define-key low "zb" (lambda () (interactive) (push 'low events)))
              (define-key high "z" (lambda () (interactive) (push 'single events)))
              (execute-kbd-macro "zb")
              (let ((inserted (buffer-string)))
                (erase-buffer)
                (define-key high "z" nil)
                (define-key high "za" (lambda () (interactive) (push 'high events)))
                (execute-kbd-macro "zbza")
                (write-region (prin1-to-string (list inserted (nreverse events)))
                              nil (getenv "QA_LOCAL_MOUSE") nil 'silent)))
          (kill-buffer buffer))))))
(global-set-key (kbd "C-c M")
  (lambda ()
    (interactive)
    (with-temp-buffer
      (save-window-excursion
        (set-window-buffer nil (current-buffer))
        (let ((meta-prefix-char 0)
              (map (make-sparse-keymap))
              (count 0))
          (use-local-map map)
          (define-key map ["M-é"] (lambda () (interactive) (setq count (1+ count))))
          (execute-kbd-macro (vector 0 ?é))
          (execute-kbd-macro (kbd "M-é"))
          (write-region (prin1-to-string (list count (key-description (vector 0 ?é))))
                        nil (getenv "QA_LOCAL_MOUSE") nil 'silent))))))
(global-set-key (kbd "C-c P")
  (lambda (multiline)
    (interactive "P")
    (minibuffer-with-setup-hook
        (lambda ()
          (insert (if multiline "first\nsecond" "a界b"))
          (use-local-map (copy-keymap (current-local-map)))
          (local-set-key (kbd "C-c x")
                         (lambda ()
                           (interactive)
                           (write-region
                            (prin1-to-string
                             (list
                              (window-total-height (minibuffer-window))
                              (mapcar (lambda (coordinates)
                                        (let ((pos (apply #'posn-at-x-y
                                                          (append coordinates
                                                                  (list (minibuffer-window) t)))))
                                          (list (posn-point pos) (posn-object-x-y pos))))
                                      (if multiline '((17 0) (3 1) (8 1))
                                        '((5 0) (9 0) (10 0) (11 0) (17 0))))))
                            nil (getenv "QA_LOCAL_MOUSE") nil 'silent)
                           (exit-minibuffer))))
      (read-from-minibuffer "Prompt position: "))))
(defalias 'qa-local-capped-minibuffer
  (lambda (long-input)
    (interactive "P")
    (let ((max-mini-window-height (if (eq long-input 'overlay) 3 2))
          (wrap-input (memq long-input '(wrap tab-wrap))))
      (minibuffer-with-setup-hook
          (lambda ()
            (cond
             ((eq long-input 'overlay)
              (insert "input")
              (let ((overlay (make-overlay (point) (point))))
                (overlay-put overlay 'after-string
                             (concat (propertize " " 'cursor t) "<one>\n<two>\n<three>"))))
             (long-input
                (progn
                  (setq-local truncate-lines (not wrap-input))
                  (if (eq long-input 'tab-wrap)
                      (insert (make-string 61 ?a) "\tXYZ")
                    (insert (make-string 100 ?a) "tail"))))
             (t (insert "first\nsecond\nthird")))
            (use-local-map (copy-keymap (current-local-map)))
            (local-set-key (kbd "C-c x")
                           (lambda ()
                             (interactive)
                             (let ((window (minibuffer-window)))
                               (write-region
                                (prin1-to-string
                                 (cond
                                  ((eq long-input 'overlay)
                                   (list (window-total-height window)
                                         (mapcar (lambda (xy)
                                                   (let ((pos (posn-at-x-y
                                                               (car xy) (cadr xy) window t)))
                                                     (list (posn-point pos)
                                                           (cdr (posn-string pos)))))
                                                 '((23 0) (3 1) (3 2)))
                                         (pos-visible-in-window-p (point) window t)
                                         (cdr (posn-string (posn-at-point (point) window)))))
                                  (wrap-input
                                   (list (window-total-height window)
                                         (posn-point (posn-at-x-y 79 0 window))
                                         (posn-point (posn-at-x-y 0 1 window))
                                         (pos-visible-in-window-p (point-max) window t)))
                                  (long-input
                                   (list (window-hscroll window)
                                           (pos-visible-in-window-p 1 window t)
                                           (posn-point (posn-at-x-y 0 0 window))
                                           (pos-visible-in-window-p (point-max) window t)))
                                  (t
                                   (list (window-start window) (window-end window t)
                                         (pos-visible-in-window-p 1 window t)
                                         (posn-at-point 1 window)
                                         (pos-visible-in-window-p 24 window t)))))
                                nil (getenv "QA_LOCAL_MOUSE") nil 'silent))
                             (exit-minibuffer))))
        (read-from-minibuffer "Prompt position: ")))))
(global-set-key (kbd "C-c V") #'qa-local-capped-minibuffer)
(global-set-key (kbd "C-c X") (lambda () (interactive) (qa-local-capped-minibuffer 'wrap)))
(global-set-key (kbd "C-c Z") (lambda () (interactive) (qa-local-capped-minibuffer 'tab-wrap)))
(global-set-key (kbd "C-c Y") (lambda () (interactive) (qa-local-capped-minibuffer 'overlay)))
(global-set-key (kbd "C-c W")
  (lambda ()
    (interactive)
    (save-window-excursion
      (with-temp-buffer
        (set-window-buffer (selected-window) (current-buffer))
        (insert "a界\tX\nline\n")
        (write-region
         (prin1-to-string
          (list (window-text-pixel-size)
                (window-text-pixel-size nil 2 5)
                (window-text-pixel-size nil nil nil 5)
                (window-text-pixel-size nil nil nil nil 1)
                (window-text-pixel-size nil '(1 . 1))
                (save-restriction (narrow-to-region 1 3) (window-text-pixel-size))
                (window-total-height (minibuffer-window))
                (window-hscroll (minibuffer-window))))
         nil (getenv "QA_LOCAL_MOUSE") nil 'silent)))))
(global-set-key (kbd "C-c H")
  (lambda ()
    (interactive)
    (with-current-buffer (window-buffer (next-window))
      (setq-local truncate-partial-width-windows 50))))
(global-set-key (kbd "C-c J")
  (lambda ()
    (interactive)
    (set-window-hscroll (next-window) 18)))
(global-set-key (kbd "C-c K")
  (lambda ()
    (interactive)
    (let* ((right (next-window))
           (edge (posn-at-x-y 0 1 right t)))
      (write-region (prin1-to-string
                     (list (pos-visible-in-window-p 1 right t)
                           (posn-point edge) (cdr (posn-string edge))))
                    nil (getenv "QA_LOCAL_MOUSE") nil 'silent))))
(global-set-key (kbd "C-c B")
  (lambda ()
    (interactive)
    (let ((right (next-window)))
      (set-window-hscroll right 0)
      (with-current-buffer (window-buffer right)
        (setq-local bidi-paragraph-direction 'right-to-left)))))
(global-set-key (kbd "C-c U")
  (lambda ()
    (interactive)
    (let ((right (next-window)))
      (write-region (prin1-to-string
                     (list (pos-visible-in-window-p 125 right t)
                           (pos-visible-in-window-p 180 right t)
                           (mapcar (lambda (column)
                                     (posn-point (posn-at-x-y column 5 right t)))
                                   '(0 1 38 39))
                           (when (zerop (window-hscroll right))
                             (list (pos-visible-in-window-p 227 right t)
                                   (mapcar (lambda (column)
                                             (posn-point (posn-at-x-y column 6 right t)))
                                           '(37 38))))))
                    nil (getenv "QA_LOCAL_MOUSE") nil 'silent))))
(global-set-key (kbd "C-c h")
  (lambda ()
    (interactive)
    (let* ((right (split-window-right))
           (buffer (get-buffer-create " *Terminal Mouse Target*")))
      (setq qa-local-mouse-previous-map (current-local-map))
      (use-local-map (if qa-local-mouse-previous-map
                         (copy-keymap qa-local-mouse-previous-map)
                       (make-sparse-keymap)))
      (local-set-key [remap qa-local-mouse-report] #'ignore)
      (setq qa-local-mouse-previous-help (and (boundp 'show-help-function) show-help-function)
            show-help-function
            (lambda (help)
              (write-region (format "%S\n" help) nil
                            (getenv "QA_LOCAL_HOVER") t 'silent)))
      (set-window-buffer right buffer)
      (with-current-buffer buffer
        (setq-local truncate-partial-width-windows nil)
        (insert "mouse target")
        (insert " " (propertize "x" 'display
                                 (propertize "replacement" 'help-echo
                                             (lambda (window object index)
                                               (and (eq window right)
                                                    (stringp object)
                                                    (equal (substring-no-properties object) "replacement")
                                                    (format "replacement %d" index))))))
        (insert "\n" (propertize "x" 'display (make-string 50 ?w)) " tail")
        (insert "\n" (make-string 100 ?a))
        (insert "\n\nאבגדה" (make-string 95 ?א))
        (insert "\nא界א界")
        (let ((map (make-sparse-keymap)))
          (define-key map [mode-line down-mouse-1]
            (lambda (event)
              (interactive "e")
              (let* ((position (event-start event))
                     (source (posn-string position))
                     (truncated (posn-at-point 17 right)))
                (write-region (prin1-to-string
                               (list (posn-area position)
                                     (substring-no-properties (car source))
                                     (cdr source)
                                     (get-text-property (cdr source) 'qa-mouse-marker
                                                        (car source))
                                     (eq (posn-window position) right)
                                     (list (posn-point truncated)
                                           (cdr (posn-string truncated))
                                           (posn-x-y truncated))
                                     (pos-visible-in-window-p 70 right t)))
                              nil (getenv "QA_LOCAL_MOUSE") nil 'silent))))
          (setq-local header-line-format
                      (list (propertize "toolbar" 'help-echo "header help"))
                      mode-line-format
                      (list :propertize
                            (list (list :propertize
                                        '(:eval (propertize "status" 'qa-mouse-marker 'kept))
                                        'help-echo
                                        (lambda (window object index)
                                          (and (eq window right)
                                               (eq (current-buffer) (window-buffer (selected-window)))
                                               (not (eq (current-buffer) (window-buffer window)))
                                               (stringp object)
                                               (equal (substring-no-properties object) "status")
                                               (format "mode help %d" index)))
                                        'local-map map)
                                  " plain")
                            'help-echo "outer help" 'qa-mouse-marker 'outer)))
        (put-text-property 1 4 'help-echo "mouse help")
        (let ((overlay (make-overlay 4 6)))
          (overlay-put overlay 'help-echo
                       (lambda (window object point)
                         (and (eq window right) (eq object overlay)
                              (eq (current-buffer) (window-buffer (selected-window)))
                              (not (eq (current-buffer) (window-buffer window)))
                              (format "overlay %d" point)))))
        (use-local-map (make-sparse-keymap))
        (local-set-key [down-mouse-1] #'ignore)
        (local-set-key [remap ignore] #'qa-local-mouse-report)
        (fset 'qa-local-mouse-report
          (lambda (event)
            (interactive "e")
            (let ((position (event-start event)))
              (write-region (prin1-to-string
                             (list (eq (posn-window position) right)
                                   (eq (selected-window) right)
                                   (posn-point position)
                                   (posn-x-y position)
                                   (eq (key-binding (vector event)) 'qa-local-mouse-report)
                                   (let ((after-wrap (posn-at-point 17 right)))
                                     (list (posn-point after-wrap)
                                           (posn-string after-wrap)
                                           (posn-x-y after-wrap)))))
                            nil (getenv "QA_LOCAL_MOUSE") nil 'silent))))))
    (xterm-mouse-mode 1)))
(global-set-key [vertical-line down-mouse-1]
  (lambda (event)
    (interactive "e")
    (let ((position (event-start event)))
      (write-region (prin1-to-string
                     (list (posn-area position) (posn-x-y position)
                           (eq (posn-window position) (selected-window))))
                    nil (getenv "QA_LOCAL_MOUSE") nil 'silent))
    (xterm-mouse-mode -1)
    (setq show-help-function qa-local-mouse-previous-help)
    (use-local-map qa-local-mouse-previous-map)
    (delete-other-windows)))
(defvar qa-local-redisplay-ran nil)
(defun qa-local-pre-redisplay (_window) (setq qa-local-redisplay-ran t))
(global-set-key (kbd "C-c r")
  (lambda () (interactive)
    (let ((pre-redisplay-functions '(qa-local-pre-redisplay))
          (contrast (mapcar #'display-supports-face-attributes-p
                            '((:foreground "#53ffff") (:background "#c3604d")
                              (:foreground "#53ffff" :background "#c3604d")))))
      (switch-to-buffer (get-buffer-create " Redisplay TTY Fixture"))
      (open-termscript (getenv "QA_LOCAL_TERMSCRIPT"))
      (tty-color-clear)
      (tty-color-define "fixture-palette" 2 '(4626 13364 22102))
      (tty-color-define "fixture-paper" 7 '(65535 65535 65535))
      (insert (propertize "redisplay tty fixture text" 'face
                          '(:foreground "#123456" :background "#ffffff"))
              "\n")
      (let ((state (list (redisplay) qa-local-redisplay-ran
                         (let ((executing-kbd-macro "x")) (redisplay))
                         (frame-width) (frame-total-lines)
                         (display-pixel-width) (display-pixel-height)
                         (mapcar #'display-supports-face-attributes-p
                                 '((:weight bold) (:weight medium) (:weight light)
                                   (:slant italic) (:underline t)
                                   (:underline (:style wave)) (:height 140)))
                         contrast)))
        (write-region (prin1-to-string state) nil (getenv "QA_LOCAL_REDISPLAY") nil 'silent)))
    (tty-color-clear)
    (tty-suppress-bold-inverse-default-colors t)
    (tty-no-underline)
    (when (display-supports-face-attributes-p '(:underline t))
      (error "Plain underline still reported after tty-no-underline"))
    (erase-buffer)
    (insert (propertize "inverse default fixture text" 'face
                        '(:weight bold :inverse-video t :underline t))
            "\n")
    (redisplay)
    (send-string-to-terminal "audible-start")
    (let ((visible-bell nil)) (ding))
    (send-string-to-terminal "visible-start")
    (let ((visible-bell t)
          (started (float-time)))
      (ding)
      (when (< (- (float-time) started) 0.08)
        (error "Screen bell did not hold the flash open")))
    (send-string-to-terminal "recorded marker")
    (open-termscript nil)
    (send-string-to-terminal "excluded marker")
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
(global-set-key (kbd "C-c s")
  (lambda ()
    (interactive)
    (unless (input-pending-p)
      (error "Expected a queued popup navigation key"))
    (qa-local-popup-direct)))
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
(global-set-key (kbd "C-c E") (lambda () (interactive) (user-error "fixture command error")))
(global-unset-key (kbd "C-c z"))
(global-set-key (kbd "C-c j") (lambda () (interactive) (qa-local-keyboard-coding 'japanese-shift-jis)))
(global-set-key (kbd "C-c n") (lambda () (interactive) (qa-local-keyboard-coding 'japanese-iso-8bit)))
(global-set-key (kbd "C-c i") (lambda () (interactive) (qa-local-keyboard-coding 'iso-2022-jp)))
(global-set-key (kbd "C-c k") (lambda () (interactive) (qa-local-keyboard-coding 'utf-8)))
'''

STARTED = r'''
(write-region
 (prin1-to-string
  (list (reverse qa-tty-startup) (terminal-parameter nil 'terminal-initted)
        (lookup-key input-decode-map "\e[A") site-run-file (controlling-tty-p)
        (terminal-name) (terminal-name (selected-frame)) (terminal-name (frame-terminal))
        (string-suffix-p (concat " on " (terminal-name) ">")
                         (prin1-to-string (frame-terminal)))
        (nth 2 (current-input-mode))
        (terminal-parameter nil 'keyboard-coding-saved-meta-mode)))
 nil (getenv "QA_LOCAL_STARTED") nil 'silent)
'''


def run(binary, late_reply, controlling):
    with tempfile.TemporaryDirectory(prefix="remacs-local-setup-", dir="/tmp") as scratch:
        root = Path(scratch)
        started, arrow, paste, file = (root / name for name in ("start", "arrow", "paste", "local.txt"))
        translations, prefix = root / "translations", root / "prefix"
        reply = root / "reply"
        coding, menu, popup = root / "coding", root / "menu", root / "popup"
        redisplay = root / "redisplay"
        termscript = root / "termscript"
        navigation = root / "navigation"
        focus = root / "focus"
        mouse = root / "mouse"
        hover = root / "hover"
        (root / "init.el").write_text(INIT)
        file.write_text("file\n")
        env = {
            **os.environ, "HOME": scratch, "TERM": "xterm-256color", "COLORTERM": "",
            "LC_ALL": "en_US.UTF-8",
            "QA_LOCAL_STARTED": str(started), "QA_LOCAL_ARROW": str(arrow), "QA_LOCAL_PASTE": str(paste),
            "QA_LOCAL_TRANSLATIONS": str(translations), "QA_LOCAL_PREFIX": str(prefix),
            "QA_LOCAL_CODING": str(coding), "QA_LOCAL_MENU": str(menu), "QA_LOCAL_POPUP": str(popup),
            "QA_LOCAL_REDISPLAY": str(redisplay),
            "QA_LOCAL_TERMSCRIPT": str(termscript),
            "QA_LOCAL_FRAME_NAVIGATION": str(navigation),
            "QA_LOCAL_FRAME_FOCUS": str(focus),
            "QA_LOCAL_MOUSE": str(mouse),
            "QA_LOCAL_HOVER": str(hover),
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
            if controlling:
                fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
            cooked = termios.ICANON | termios.ECHO
            original = termios.tcgetattr(slave)[3] & cooked
            editor = subprocess.Popen(
                [binary, "-nw", "--no-site-file", "--init-directory", root, file, "--eval", STARTED],
                cwd=root, env=env, stdin=slave, stdout=slave, stderr=slave,
            )
            await_event(lambda: started.is_file() and started.stat().st_size, "terminal setup", 60)
            controlling_lisp = "t" if controlling else "nil"
            device = "/dev/tty" if controlling else os.ttyname(slave)
            names = " ".join([f'"{device}"'] * 3)
            expected = f"((init after tty) terminal-init-xterm [f9] nil {controlling_lisp} {names} t 0 (t))"
            assert started.read_text() == expected, started.read_text()
            await_event(lambda: b"\x1b[?2004h" in output, "bracketed paste enable")
            if not late_reply:
                output.clear()
                os.write(master, b"\x07XYZ")
                await_event(lambda: b"\x07" in output and b"Quit" in output, "quit bell")
                output.clear()
                os.write(master, b"\x03EXYZ")
                await_event(lambda: b"\x07" in output and b"fixture command error" in output, "command error bell")
                output.clear()
                os.write(master, b"\x03z")
                await_event(lambda: b"\x07" in output and b"C-c z is undefined" in CSI_SEQUENCE.sub(b"", output),
                            "undefined key bell")
            if late_reply:
                os.write(master, b"\x1b[?1;2c")
                await_event(lambda: reply.is_file() and reply.read_text() == "handled", "late xterm reply")
            else:
                for notification, expected in (
                    (b"", "(t t t nil unknown)"),
                    (b"\x1b[I", "(t t t focused t)"),
                    (b"\x1b[O", "(t t t defocused nil)"),
                ):
                    focus.unlink(missing_ok=True)
                    os.write(master, notification + b"\x03a")
                    await_event(lambda: focus.is_file() and focus.stat().st_size, "terminal focus")
                    assert focus.read_text() == expected
                os.write(master, b"\x03w")
                await_event(lambda: navigation.is_file() and navigation.stat().st_size, "terminal frame navigation")
                assert navigation.read_text() == "(t t t t t t)"

                os.write(master, b"\x03S")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "terminal scroll bounds")
                scroll_result = mouse.read_text()
                assert scroll_result == (
                    "((144 144) (end-of-buffer 144 144) (144 144) "
                    "(216 144) (end-of-buffer 216 144) (152 1) "
                    "(1 1) (beginning-of-buffer 1 1))"
                ), scroll_result
                mouse.unlink()

                os.write(master, b"\x03T")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "terminal scroll with offscreen point")
                scroll_result = mouse.read_text()
                assert scroll_result == (
                    "((251 206) (251 196) (51 6) (beginning-of-buffer 51 201) "
                    "(296 296) (206 106) (251 201) (251 201) (96 96))"
                ), scroll_result
                mouse.unlink()

                os.write(master, b"\x15\x03T")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "terminal scroll margins")
                scroll_result = mouse.read_text()
                assert scroll_result == "((111 96) (166 151) (146 61) (141 61) (400 346))", scroll_result
                mouse.unlink()

                os.write(master, b"\x03Q")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "terminal scroll goal column")
                scroll_result = mouse.read_text()
                assert scroll_result == "(((87 80) 208 122) ((129 122) 371 243))", scroll_result
                mouse.unlink()

                os.write(master, b"\x03O")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "terminal scroll preserves column")
                scroll_result = mouse.read_text()
                assert scroll_result == "((2 41 8 0) (2 41 2 0))", scroll_result
                mouse.unlink()

                os.write(master, b"\x15\x03O")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "terminal scroll preserves column with hscroll")
                scroll_result = mouse.read_text()
                assert scroll_result == "((2 41 31 0) (2 41 36 5))", scroll_result
                mouse.unlink()

                os.write(master, b"\x03I")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "terminal wrapped line scroll")
                scroll_result = mouse.read_text()
                assert scroll_result == (
                    "((80 80) (238 238) (238 159) (317 317) (317 317) "
                    "(317 1) (beginning-of-buffer 317 1) (317 80))"
                ), scroll_result
                mouse.unlink()

                os.write(master, b"\x03N")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "terminal keymap priority")
                keymap_result = mouse.read_text()
                assert keymap_result == '("b" (single low high))', keymap_result
                mouse.unlink()

                os.write(master, b"\x03M")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "terminal custom Meta prefix")
                meta_result = mouse.read_text()
                assert meta_result == '(2 "M-é")', meta_result
                mouse.unlink()

                os.write(master, b"\x03P")
                await_event(lambda: b"Prompt position:" in output, "minibuffer prompt")
                os.write(master, b"\x03x")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "minibuffer mouse coordinates")
                mouse_result = mouse.read_text()
                assert mouse_result == "(1 ((6 (0 . 0)) (10 (0 . 0)) (11 (0 . 0)) (12 (0 . 0)) (18 (0 . 0))))", mouse_result
                mouse.unlink()
                output.clear()
                os.write(master, b"\x15\x03P")
                await_event(
                    lambda: b"Prompt position: first" in CSI_SEQUENCE.sub(b"", output)
                    and b"second" in output
                    and b"\x1b[24;7H" in output,
                    "multiline minibuffer prompt",
                )
                os.write(master, b"\x03x")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "multiline minibuffer coordinates")
                mouse_result = mouse.read_text()
                assert mouse_result == "(2 ((18 (0 . 0)) (27 (0 . 0)) (30 (2 . 0))))", mouse_result
                mouse.unlink()
                output.clear()
                os.write(master, b"\x03V")
                await_event(lambda: b"third" in output, "capped minibuffer input")
                os.write(master, b"\x03x")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "capped minibuffer bounds")
                mouse_result = mouse.read_text()
                assert mouse_result == "(24 36 nil nil (0 0))", mouse_result
                mouse.unlink()
                output.clear()
                os.write(master, b"\x15\x03V")
                await_event(lambda: b"tail" in output and b"\x1b[24;41H" in output,
                            "horizontally scrolled minibuffer input")
                os.write(master, b"\x03x")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "minibuffer horizontal coordinates")
                mouse_result = mouse.read_text()
                assert mouse_result == "(81 (-81 0) 82 (40 0))", mouse_result
                mouse.unlink()
                output.clear()
                os.write(master, b"\x03X")
                await_event(lambda: b"tail" in output and b"\x1b[24;43H" in output,
                            "wrapped minibuffer input")
                os.write(master, b"\x03x")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "minibuffer wrap marker")
                mouse_result = mouse.read_text()
                assert mouse_result == "(2 80 80 (42 1))", mouse_result
                mouse.unlink()
                output.clear()
                os.write(master, b"\x03Z")
                await_event(lambda: b" XYZ" in output and b"\x1b[24;5H" in output,
                            "tab spanning minibuffer rows")
                os.write(master, b"\x03x")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "wrapped tab coordinates")
                mouse_result = mouse.read_text()
                assert mouse_result == "(2 79 79 (4 1))", mouse_result
                mouse.unlink()
                output.clear()
                os.write(master, b"\x03Y")
                await_event(lambda: b"<three>" in output, "multiline minibuffer overlay")
                os.write(master, b"\x03x")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "minibuffer overlay positions")
                mouse_result = mouse.read_text()
                assert mouse_result == "(3 ((23 1) (23 10) (23 16)) (0 2) 13)", mouse_result
                mouse.unlink()
                output.clear()
                os.write(master, b"\x03G")
                await_event(lambda: b"Pick: " in output, "Icomplete prompt")
                os.write(master, b"l")
                await_event(
                    lambda: b"alpha" in CSI_SEQUENCE.sub(b"", output)
                    and b"alpine" in CSI_SEQUENCE.sub(b"", output)
                    and b"\x1b[21;9H" in output,
                    "Icomplete candidates and input cursor",
                )
                os.write(master, b"\x0e\x0a")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "Icomplete selection")
                assert mouse.read_text() == "alpine", mouse.read_text()
                mouse.unlink()

                os.write(master, b"\x03W")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "terminal text measurement")
                measurement = mouse.read_text()
                assert measurement == "((9 . 2) (8 . 1) (5 . 3) (9 . 1) (4 1 6) (3 . 1) 1 0)", measurement
                mouse.unlink()

                os.write(master, b"\x03h")
                await_event(lambda: b"\x1b[?1006h" in output, "SGR mouse tracking")
                help_log = ""
                for column, row, help_value in (
                    (43, 2, '"header help"'),
                    (43, 3, '"mouse help"'),
                    (44, 3, '"overlay 4"'),
                    (43, 23, '"mode help 2"'),
                    (44, 23, '"mode help 3"'),
                    (49, 23, '"outer help"'),
                    (55, 3, '"replacement 1"'),
                    (49, 3, "nil"),
                ):
                    help_log += help_value + "\n"
                    os.write(master, f"\x1b[<35;{column};{row}M".encode())
                    await_event(
                        lambda: hover.is_file() and hover.read_text() == help_log,
                        "terminal hover help",
                    )
                os.write(master, b"\x1b[<0;43;3M")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "other window mouse command")
                mouse_result = mouse.read_text()
                assert mouse_result == "(t nil 3 (2 . 0) t (17 nil (11 . 2)))", mouse_result
                mouse.unlink()
                output.clear()
                os.write(master, b"\x03H")
                await_event(lambda: b"$" in output, "terminal truncation indicator")
                os.write(master, b"\x1b[<0;43;23M")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "mode line mouse command")
                mouse_result = mouse.read_text()
                assert mouse_result == '(mode-line "status" 2 kept t (16 39 (39 . 1)) (39 3))', mouse_result
                mouse.unlink()
                os.write(master, b"\x03J\x03K")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "horizontal mouse coordinates")
                mouse_result = mouse.read_text()
                assert mouse_result == "((-18 1) 14 5)", mouse_result
                mouse.unlink()
                os.write(master, b"\x03B\x03U")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "right-to-left mouse coordinates")
                mouse_result = mouse.read_text()
                assert mouse_result == "((39 5) (0 5) (164 163 126 125) ((38 6) (227 227)))", mouse_result
                mouse.unlink()
                os.write(master, b"\x03J\x03U")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "scrolled right-to-left coordinates")
                mouse_result = mouse.read_text()
                assert mouse_result == "((57 5) (2 5) (182 181 144 143) nil)", mouse_result
                mouse.unlink()
                os.write(master, b"\x1b[<0;40;3M")
                await_event(lambda: mouse.is_file() and mouse.stat().st_size, "terminal mouse command")
                assert mouse.read_text() == "(vertical-line (39 . 1) t)"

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
                open_popup(b"\x03sj")
                choose_popup(b"\r", "(second)")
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
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 25, 0, 0, 0))
            await_event(lambda: b"\x1b[25;1H" in output, "redraw after height-only terminal resize")
            output.clear()
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 26, 80, 0, 0))
            await_event(lambda: b"\x1b[26;1H" in output, "redraw after terminal resize")
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 2, 8, 0, 0))
            output.clear()
            os.write(master, b"\x03r")
            await_event(lambda: editor.poll() is not None, "normal exit")
            assert editor.returncode == 0
            while drain(0):
                pass
            assert redisplay.read_text() == "(t t nil 80 26 80 26 (t t nil t t nil nil) (t t nil))"
            assert b"\x1b[32m\x1b[47mredisplay tty fixture text" in output, bytes(output[-3000:])
            assert b"\x1b[0m\x1b[7minverse default fixture text" in output, bytes(output[-3000:])
            recorded = termscript.read_bytes()
            assert b"redisplay tty fixture text" in recorded
            assert b"recorded marker" in recorded
            assert b"audible-start\x07visible-start" in recorded
            assert b"visible-start\x1b[?5h\x1b[?5lrecorded marker" in recorded
            assert b"excluded marker" in output and b"excluded marker" not in recorded
            assert b"\x1b[?2004l" in output
            assert termios.tcgetattr(slave)[3] & cooked == original
        finally:
            if editor is not None and editor.poll() is None:
                editor.terminate()
                editor.wait(timeout=3)
            os.close(slave)
            os.close(master)


if __name__ == "__main__":
    options = sys.argv[2:]
    run(str(Path(sys.argv[1]).resolve()), "--late-reply" in options, "--stdin-tty" not in options)
