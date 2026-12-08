;; Events / mouse / command vars — GNU 31.1 pins (verified).
;;
;; GNU truths pinned:
;;   - event-* / posn-* are fns; mouse fns exist in batch.
;;   - event-basic-type on C-a → 97 (the base char).
;;   - event-modifiers on C-a → '(control).
;;   - event-convert-list returns an event integer.
;;   - command vars are bound; single-command-keys/raw-keys are NOT bound.
;;   - Hooks (pre-command-hook etc.) are bound vars.
;;   - recent-keys exists as a var.
;;   - unread-command-events exists.

;; == event fns ==
(qa (fboundp 'event-start) t)
(qa (fboundp 'event-end) t)
(qa (fboundp 'event-basic-type) t)
(qa (fboundp 'event-modifiers) t)
(qa (fboundp 'event-convert-list) t)

;; == posn-* (mouse position accessors) ==
(qa (fboundp 'posn-window) t)
(qa (fboundp 'posn-point) t)
(qa (fboundp 'posn-col-row) t)
(qa (fboundp 'posn-actual-col-row) t)
(qa (fboundp 'posn-image) t)
(qa (fboundp 'posn-object) t)
(qa (fboundp 'posn-string) t)
(qa (fboundp 'posn-area) t)
(qa (fboundp 'posn-x-y) t)
(qa (fboundp 'posn-object-x-y) t)
(qa (fboundp 'posn-object-width-height) t)
(qa (fboundp 'posn-timestamp) t)

;; == mouse fns ==
(qa (fboundp 'mouse-pixel-position) t)
(qa (fboundp 'mouse-position) t)
(qa (fboundp 'set-mouse-position) t)
(qa (fboundp 'set-mouse-pixel-position) t)
(qa (fboundp 'track-mouse) t)

;; == command vars ==
(qa (boundp 'this-command) t)
(qa (boundp 'last-command) t)
(qa (boundp 'last-command-event) t)
(qa (boundp 'last-nonmenu-event) t)
(qa (boundp 'last-input-event) t)
(qa (boundp 'last-event-frame) t)
(qa (boundp 'real-last-command) t)
(qa (boundp 'this-single-command-keys) nil)
(qa (boundp 'this-single-command-raw-keys) nil)
(qa (boundp 'this-command-keys) nil)
(qa (boundp 'this-command-keys-vector) nil)
(qa (boundp 'recent-keys) nil)
(qa (boundp 'unread-command-events) t)
(qa (boundp 'unread-input-method-events) t)
(qa (boundp 'unread-post-input-method-events) t)
(qa (boundp 'keyboard-coding-system) t)
(qa (boundp 'keyboard-translate-table) t)
(qa (boundp 'num-input-keys) t)
(qa (boundp 'num-nonmacro-input-events) t)

;; The internal C setter changes terminal state; the Lisp wrapper sets the
;; defcustom afterward.  A direct internal call must not mutate that variable
;; or notify its watchers.
(defvar qa-input-keyboard-coding-events nil)
(defun qa-input-keyboard-coding-watcher (_symbol value operation _where)
  (push (list operation value) qa-input-keyboard-coding-events))
(qa
 (let ((old-coding (keyboard-coding-system))
       (keyboard-coding-system 'no-conversion)
       (qa-input-keyboard-coding-events nil))
   (add-variable-watcher 'keyboard-coding-system
                         #'qa-input-keyboard-coding-watcher)
   (unwind-protect
       (progn
         (setq qa-input-keyboard-coding-events nil)
         (set-keyboard-coding-system-internal 'utf-8 nil)
         (list qa-input-keyboard-coding-events
               keyboard-coding-system
               (keyboard-coding-system)))
     (remove-variable-watcher 'keyboard-coding-system
                              #'qa-input-keyboard-coding-watcher)
     (set-keyboard-coding-system-internal old-coding nil)))
 '(nil no-conversion utf-8))

;; The Lisp wrapper sets the defcustom after the internal terminal update,
;; so its watcher must run exactly once.
(qa
 (let ((old-coding (keyboard-coding-system))
       (old-variable keyboard-coding-system)
       (qa-input-keyboard-coding-events nil))
   (add-variable-watcher 'keyboard-coding-system
                         #'qa-input-keyboard-coding-watcher)
   (unwind-protect
       (progn
         (set-keyboard-coding-system 'utf-8)
         (list qa-input-keyboard-coding-events
               keyboard-coding-system
               (keyboard-coding-system)))
     (remove-variable-watcher 'keyboard-coding-system
                              #'qa-input-keyboard-coding-watcher)
     (setq keyboard-coding-system old-variable)
     (set-keyboard-coding-system-internal old-coding nil)))
 '(((set utf-8-unix)) utf-8-unix utf-8-unix))

;; == hooks (bound vars) ==
(qa (boundp 'pre-command-hook) t)
(qa (boundp 'post-command-hook) t)
(qa (boundp 'post-gc-hook) t)
(qa (boundp 'before-init-hook) t)
(qa (boundp 'after-init-hook) t)
(qa (boundp 'emacs-startup-hook) t)
(qa (boundp 'term-setup-hook) t)
(qa (boundp 'window-setup-hook) t)
(qa (boundp 'auto-save-hook) t)
(qa (boundp 'suspend-hook) t)
(qa (boundp 'suspend-resume-hook) t)
(qa (boundp 'kill-emacs-hook) t)
(qa (boundp 'kill-buffer-hook) t)
(qa (boundp 'change-major-mode-hook) t)
(qa (boundp 'first-change-hook) t)
(qa (boundp 'buffer-list-update-hook) t)

;; == event-modifiers / event-basic-type ==
;; on a real key event
(qa (event-modifiers (aref [?\C-a] 0)) '(control))
(qa (event-basic-type (aref [?\C-a] 0)) 97)
;; on a symbol event
(qa (event-modifiers 'control) nil)
(qa (event-basic-type 'control) 'control)
;; M-x has meta modifier
(qa (event-modifiers (aref [?\M-x] 0)) '(meta))

;; == event-convert-list ==
;; (control ?a) → C-a char (1)
(qa (event-convert-list '(control ?a)) 1)
;; (meta ?x) → M-x char
(qa (event-convert-list '(meta ?x)) ?\M-x)

;; == this-command-keys in batch ==
(qa (this-command-keys) "")
(qa (this-command-keys-vector) [])

;; `internal-auto-fill' errors abort self-insert before post-self-insert-hook.
(qa
 (let ((qa-input-post-self-insert-ran nil))
   (with-temp-buffer
     (let ((auto-fill-function
            (lambda () (signal 'file-error '("auto-fill failed"))))
           (post-self-insert-hook
            (list (lambda () (setq qa-input-post-self-insert-ran t)))))
       (list (condition-case error
                 (self-insert-command 1 ?\s)
               (error (car error)))
             (buffer-string)
             qa-input-post-self-insert-ran))))
 '(file-error " " nil))

;; `yank-pop' is a Lisp sequence: watched `setq's and the final window update
;; must propagate failures instead of continuing with the replacement.
(defun qa-input-yank-pop-set-watcher (symbol _value operation _where)
  (when (and (eq operation 'set)
             (memq symbol '(this-command yank-undo-function)))
    (signal 'file-error '("yank-pop watcher"))))

(qa
 (with-temp-buffer
   (let ((last-command 'yank)
         (this-command 'qa-input-original-command))
     (add-variable-watcher 'this-command #'qa-input-yank-pop-set-watcher)
     (unwind-protect
         (list (condition-case error (yank-pop) (error (car error)))
               (buffer-string)
               this-command)
       (remove-variable-watcher 'this-command #'qa-input-yank-pop-set-watcher))))
 '(file-error "" qa-input-original-command))

(qa
 (with-temp-buffer
   (insert "abc")
   (set-mark 1)
   (goto-char (point-max))
   (let ((last-command 'yank)
         (kill-ring '("x"))
         (yank-window-start 1)
         (qa-input-yank-undo-ran nil)
         (yank-undo-function
          (lambda (_start _end) (setq qa-input-yank-undo-ran t))))
     (add-variable-watcher 'yank-undo-function #'qa-input-yank-pop-set-watcher)
     (unwind-protect
         (list (condition-case error (yank-pop) (error (car error)))
               (buffer-string)
               qa-input-yank-undo-ran
               (functionp yank-undo-function))
       (remove-variable-watcher 'yank-undo-function #'qa-input-yank-pop-set-watcher))))
 '(file-error "abc" t t))

(qa
 (with-temp-buffer
   (insert "abc")
   (set-mark 1)
   (goto-char (point-max))
   (let ((last-command 'yank)
         (kill-ring '("x"))
         (yank-window-start "bad")
         (yank-undo-function (lambda (_start _end) nil)))
     (list (condition-case error
               (yank-pop)
             (error (list (car error) (cadr error))))
           (buffer-string))))
 '((wrong-type-argument integer-or-marker-p) "abcx"))

(qa
 (mapcar
  (lambda (reverse)
    (with-temp-buffer
      (insert "headOLDtail")
      (goto-char (if reverse 5 8))
      (set-mark (if reverse 8 5))
      (let* ((last-command 'yank)
             (kill-ring '("NEW" "OLD"))
             (kill-ring-yank-pointer (cdr kill-ring))
             (yank-window-start (window-start))
             (undo-bounds nil)
             (yank-undo-function
              (lambda (start end)
                (setq undo-bounds (list start end))
                (delete-region start end))))
        (if reverse (yank-pop nil) (yank-pop))
        (list (buffer-string) (point) (mark t) undo-bounds))))
  '(nil t))
 '(("headNEWtail" 8 5 (5 8)) ("headNEWtail" 5 8 (5 8))))

(qa
 (let ((input-decode-map (make-sparse-keymap))
       (unread-command-events '(27 91 54 49 126 115))
       calls)
   (define-key input-decode-map "\e[61~"
     (lambda (prompt)
       (push (list prompt current-key-remap-sequence) calls)
       [24]))
   (list (read-key-sequence-vector "Prompt 1: ")
         (this-single-command-raw-keys) calls current-key-remap-sequence))
 '([24 115] [27 91 54 49 126 115] (("Prompt 1: " [27 91 54 49 126])) nil))

(qa
 (let ((input-decode-map (make-sparse-keymap))
       (unread-command-events '(27 91 54 50 126 97))
       calls)
   (define-key input-decode-map "\e[62~"
     (lambda (prompt)
       (push (list prompt current-key-remap-sequence) calls)
       []))
   (list (read-key-sequence-vector "Prompt 2: ")
         (this-single-command-raw-keys) calls current-key-remap-sequence))
 '([97] [27 91 54 50 126 97] (("Prompt 2: " [27 91 54 50 126])) nil))

(qa
 (let* ((input-decode-map (make-sparse-keymap))
        (overriding-local-map (make-sparse-keymap))
        (unread-command-events '(27 91 54 52 126))
        (event (list 'down-mouse-1
                     (list (selected-window) 'vertical-line '(39 . 1) 0))))
   (define-key overriding-local-map [vertical-line down-mouse-1] #'ignore)
   (define-key input-decode-map "\e[64~" (lambda (_prompt) (vector event)))
   (let ((keys (read-key-sequence-vector nil)))
     (list (eq (aref keys 0) 'vertical-line)
           (equal (aref keys 1) event)
           (this-single-command-raw-keys))))
 '(t t [27 91 54 52 126]))

(qa
 (let ((input-decode-map (make-sparse-keymap))
       (unread-command-events '(27 91 54 51 126)))
   (define-key input-decode-map "\e[63~" (lambda (_prompt) 1))
   (condition-case problem
       (read-key-sequence-vector nil)
     (error (list (car problem) (cadr problem) current-key-remap-sequence))))
 '(error "Function returns invalid key sequence" nil))

(qa (with-temp-buffer
      (switch-to-buffer (current-buffer))
      (let ((overriding-local-map (make-sparse-keymap)))
        (define-key overriding-local-map "a" (lambda () (interactive) (insert "override")))
        (execute-kbd-macro "a")
        (buffer-string)))
    "override")

;; Return on a graphical keyboard translates to CR inside a prefix.
(qa (let ((unread-command-events '(24 56 return)))
      (list (read-key-sequence-vector "") (this-single-command-raw-keys)))
    '([24 56 13] [24 56 return]))

;; A numeric shifted control character and the named S-tab are distinct.
(qa (let* ((shifted (event-convert-list '(shift 9)))
           (unread-command-events (list shifted))
           (this-command-keys-shift-translated nil))
      (list (read-key-sequence-vector "") this-command-keys-shift-translated))
    '([9] t))
(qa (let* ((shifted (event-convert-list '(shift 9)))
           (unread-command-events (list shifted))
           (this-command-keys-shift-translated nil))
      (list (read-key-sequence-vector "" nil t) this-command-keys-shift-translated))
    (list (kbd "S-TAB") nil))
(qa (let ((unread-command-events '(S-tab)))
      (read-key-sequence-vector ""))
    [backtab])

;; Shrinking the keyboard history retains its newest commands.
(qa (let ((size (lossage-size)))
      (unwind-protect
          (save-window-excursion
            (with-temp-buffer
              (switch-to-buffer (current-buffer))
              (clear-this-command-keys)
              (let ((configured (lossage-size 105)))
                (execute-kbd-macro (make-string 110 ?x))
                (execute-kbd-macro [1])
                (let ((before (length (recent-keys t))))
                  (lossage-size 100)
                  (let ((after (recent-keys t)))
                    (lossage-size 120)
                    (list configured before (length after)
                          (aref after 99) (recent-keys)
                          (equal after (recent-keys t)) (lossage-size)))))))
        (clear-this-command-keys)
        (lossage-size size)))
    '(105 105 100 (nil . move-beginning-of-line) [] t 120))

(qa-lex (let ((prefix-command--needs-update t)
              (prefix-command--last-echo "local echo")
              (prefix-command-echo-keystrokes-functions
               (list (lambda () "unexpected hook"))))
          (list (special-variable-p 'prefix-command--needs-update)
                (special-variable-p 'prefix-command--last-echo)
                (internal-echo-keystrokes-prefix)))
    '(nil nil nil))

(qa (list (mouse-position-in-root-frame)
          (let ((mouse-position-function
                 (lambda (_) (cons (selected-frame) '(17 . 23)))))
            (mouse-position-in-root-frame)))
    '((0 . 0) (17 . 23)))

(qa (let ((terminal (frame-terminal)))
      (list (set-output-flow-control t nil)
            (set-output-flow-control t terminal)
            (set-output-flow-control nil (selected-frame))
            (nth 1 (current-input-mode))))
    '(nil nil nil nil))
(qa-err-data (set-output-flow-control t 'qa-invalid-terminal)
             'wrong-type-argument '(terminal-live-p qa-invalid-terminal))

(qa (let ((saved (current-input-mode)))
      (unwind-protect
          (progn
            (set-input-mode nil t (nth 2 saved))
            (let ((disabled (current-input-mode)))
              (set-input-interrupt-mode t)
              (list (car disabled) (nth 1 disabled) (car (current-input-mode)))))
        (apply #'set-input-mode saved)))
    '(nil nil t))

;; The batch pseudo-terminal has no controlling TTY.
(qa (list (set-quit-char 24) (set-quit-char 300)
          (nth 3 (current-input-mode)))
    '(nil nil 7))

(princ (qa--done))
