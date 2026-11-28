;;; delsel.el --- delete selection and pending delete  -*- lexical-binding: t -*-

;; remacs: GNU Emacs 31.1 lisp/delsel.el, verbatim except that
;; `delete-selection-local-mode' is written out by hand (remacs's
;; simplified `define-minor-mode' cannot expand the `:variable'
;; place form).  Autoloaded entry points are stubbed from subr-x.el
;; like GNU's loaddefs.

;;; Code:

(eval-when-compile
  (require 'cl-lib))

(defcustom delete-selection-save-to-register nil
  "If non-nil, deleted region text is stored in this register.
Value must be the register (key) to use."
  :type '(choice
          (const :tag "None" nil)
          (character :tag "Register (Key)"))
  :group 'editing-basics)

(defface delete-selection-replacement
  '((t :inherit highlight))
  "Show the active region replacement text in this face.
The highlighted text is the text that will be inserted by
the `delete-selection-repeat-replace-region' command."
  :group 'editing-basics)

(defcustom delete-selection-temporary-region nil
  "Whether to delete only temporary regions.
When non-nil, typed text replaces only the regions set by
mouse-dragging, shift-selection, and \"\\[universal-argument] \\[exchange-point-and-mark]\" when
`transient-mark-mode' is turned off.  If the value is the symbol
`selection', then replace only the regions set by mouse-dragging
and shift-selection."
  :version "29.1"
  :group 'editing-basics
  :type '(choice (const :tag "Replace all regions" nil)
                 (const :tag "Replace region from mouse, shift-selection, and \"C-u C-x C-x\"" t)
                 (const :tag "Replace region from mouse and shift-selection" selection)))

;;;###autoload
(defalias 'pending-delete-mode 'delete-selection-mode)

;;;###autoload
(define-minor-mode delete-selection-mode
  "Toggle Delete Selection mode.

When Delete Selection mode is enabled, typed text replaces the selection
if the selection is active.  Otherwise, typed text is just inserted at
point regardless of any selection.

See `delete-selection-helper' and `delete-selection-pre-hook' for
information on adapting behavior of commands in Delete Selection mode."
  :global t :group 'editing-basics
  (if (not delete-selection-mode)
      (remove-hook 'pre-command-hook 'delete-selection-pre-hook)
    (add-hook 'pre-command-hook 'delete-selection-pre-hook)))

;;;###autoload
(defun delete-selection-local-mode (&optional arg)
  "Toggle `delete-selection-mode' only in this buffer.

For compatibility with features and packages that are aware of
`delete-selection-mode', this local mode sets the variable
`delete-selection-mode' in the current buffer as needed."
  (interactive (list (or current-prefix-arg 'toggle)))
  (setq-local delete-selection-mode
              (cond ((eq arg 'toggle) (not delete-selection-mode))
                    ((null arg) t)
                    ((and (consp arg) (eq (car arg) 'toggle))
                     (not delete-selection-mode))
                    (t (> (prefix-numeric-value arg) 0))))
  (cond
   ((eq delete-selection-mode (default-value 'delete-selection-mode))
    (kill-local-variable 'delete-selection-mode))
   ((not (default-value 'delete-selection-mode))
    ;; Locally enabled, but globally disabled.
    (delete-selection-mode 1)                ; Setup the hooks.
    (setq-default delete-selection-mode nil) ; But keep it globally disabled.
    ))
  ;; Remacs: match `define-minor-mode' by running the local mode hook after each transition.
  (run-hooks 'delete-selection-local-mode-hook)
  delete-selection-mode)

(defvar delete-selection-local-mode-hook nil)

(defvar delete-selection--replacement-text nil
  "Can be a string or an overlay.")

;;;###autoload
(defun delete-active-region (&optional killp)
  "Delete the active region.
If KILLP is non-nil, or if called interactively with a prefix argument,
the active region is killed instead of deleted."
  (interactive "P")
  (cond
   (killp
    ;; Don't allow `kill-region' to change the value of `this-command'.
    (let (this-command)
      (kill-region (point) (mark) t)))
   (delete-selection-save-to-register
    (set-register delete-selection-save-to-register
                  (funcall region-extract-function t))
    (if (overlayp delete-selection--replacement-text)
        (move-overlay delete-selection--replacement-text
                      (point) (point) (current-buffer))
      (setq delete-selection--replacement-text
            (make-overlay (point) (point) nil nil t))
      (overlay-put delete-selection--replacement-text 'face
                   'delete-selection-replacement))
      ;; Make sure the overlay doesn't linger indefinitely.
      (overlay-put delete-selection--replacement-text
                   'cursor-sensor-functions
                   (list #'delete-selection--replacement-cursor))
      (unless (bound-and-true-p cursor-sensor-mode) (cursor-sensor-mode 1)))
   (t
    (funcall region-extract-function 'delete-only))))

(defun delete-selection--replacement-cursor (_window _oldpos dir)
  (when (and (overlayp delete-selection--replacement-text)
             (eq dir 'left))
    ;; The replacement is considered done: Delete the overlay and store
    ;; its contents.
    ;; FIXME: Maybe we should briefly flash the highlighting?
    (delete-selection--replacement-text)))

(defun delete-selection--replacement-text ()
  ;; If this is the first use after overwriting regions,
  ;; find the replacement text by looking at the overlay.
  (when (overlayp delete-selection--replacement-text)
    (if (null (overlay-buffer delete-selection--replacement-text))
        (setq delete-selection--replacement-text nil)
      (with-current-buffer (overlay-buffer delete-selection--replacement-text)
        (let ((s (overlay-start delete-selection--replacement-text))
              (e (overlay-end delete-selection--replacement-text)))
          (delete-overlay delete-selection--replacement-text)
          (if (= s e)
              (setq delete-selection--replacement-text nil)
            (setq delete-selection--replacement-text
                  (filter-buffer-substring s e))
            (set-text-properties
             0 (length delete-selection--replacement-text)
             nil delete-selection--replacement-text))))))
  (cl-assert (or (null delete-selection--replacement-text)
                 (stringp delete-selection--replacement-text)))
  delete-selection--replacement-text)

(defun delete-selection-repeat-replace-region (arg)
  "Repeat replacing text of highlighted region with typed text.
Search for the next stretch of text identical to the region last replaced
by typing text over it and replaces it with the same stretch of text.
With ARG (interactively, prefix numeric argument), repeat that many times.
Just `\\[universal-argument]' means repeat until the end of the buffer's accessible portion.
This function requires the last replacement to be available in a register,
so it does not work when `delete-selection-save-to-register' is nil."
  (interactive "P")
  (unless delete-selection-save-to-register
    (user-error "Can't work without delete-selection-save-to-register"))
  (let ((old-text (get-register delete-selection-save-to-register))
        (count (if (consp arg) (point-max)
                 (prefix-numeric-value arg))))
    (if (not (and old-text (> (length old-text) 0)))
        (message "No known previous replacement")
      (let ((string (delete-selection--replacement-text)))
        (if string
            (while (and (> count 0)
                        string
                        (search-forward old-text nil t))
              (replace-match string nil t)
              (setq count (1- count)))
          (message "Cannot locate replacement text"))))))

(defun delete-selection--read-only-value-inhibited-p (value)
  (or (eq inhibit-read-only t)
      (and (consp inhibit-read-only)
           (memq value inhibit-read-only))))

(defun delete-selection--read-only-insertion-p (position)
  "Return non-nil if insertion at POSITION would inherit read-only text."
  (let ((read-only (get-char-property position 'read-only)))
    (or (and read-only
             (not (delete-selection--read-only-value-inhibited-p read-only)))
        (and (> position (point-min))
             (let* ((previous (1- position))
                    (read-only (get-text-property previous 'read-only))
                    (rear-nonsticky (get-text-property previous 'rear-nonsticky)))
               (and read-only
                    (not (delete-selection--read-only-value-inhibited-p read-only))
                    (not (eq rear-nonsticky t))
                    (not (and (consp rear-nonsticky)
                              (memq 'read-only rear-nonsticky)))))))))

(defun delete-selection-helper (type)
  "Delete selection according to TYPE:
 `yank'
     For commands which do a yank; ensures the region about to be
     deleted isn't immediately yanked back, which would make the
     command a no-op.
 `supersede'
     Delete the active region and ignore the current command,
     i.e. the command will just delete the region.  This is for
     commands that normally delete small amounts of text, like
     a single character -- they will instead delete the whole
     active region.
 `kill'
     `kill-region' is used on the selection, rather than
     `delete-region'.  (Text selected with the mouse will
     typically be yankable anyhow.)
 FUNCTION
     For commands which need to dynamically determine this
     behavior.  FUNCTION should take no argument and return a
     value acceptable as TYPE, or nil.  In the latter case,
     FUNCTION should itself do with the active region whatever is
     appropriate.
 Other non-nil values
     The normal case: delete the active region prior to executing
     the command which will insert replacement text."
  (condition-case data
      (cond ((eq type 'kill)            ;Deprecated, backward compatibility.
	     (when (and overwrite-mode
			(eq this-command 'self-insert-command)
			(delete-selection--read-only-insertion-p
			 (region-beginning)))
	       (signal 'text-read-only nil))
	     (delete-active-region t)
	     (if (and overwrite-mode
		      (eq this-command 'self-insert-command))
		 (let ((overwrite-mode nil))
		   (self-insert-command
		    (prefix-numeric-value current-prefix-arg))
		   (setq this-command 'ignore))))
	    ((eq type 'yank)
	     (when (delete-selection--read-only-insertion-p (region-beginning))
	       (signal 'text-read-only nil))
	     ;; Before a yank command, make sure we don't yank the
	     ;; head of the kill-ring that really comes from the
	     ;; currently active region we are going to delete.
	     ;; That would make yank a no-op.
	     (when (and (string= (buffer-substring-no-properties
				  (point) (mark))
				 (car kill-ring))
			(fboundp 'mouse-region-match)
			(mouse-region-match))
	       (current-kill 1))
             (let ((pos (copy-marker (region-beginning))))
               (delete-active-region)
               ;; If the region was, say, rectangular, make sure we yank
               ;; from the top, to "replace".
               (goto-char pos)))
	    ((eq type 'supersede)
	     (let ((empty-region (= (point) (mark))))
	       (delete-active-region)
	       (unless empty-region
		 (setq this-command 'ignore))))
	    ((functionp type) (delete-selection-helper (funcall type)))
	    (type
	     (when (delete-selection--read-only-insertion-p (region-beginning))
	       (signal 'text-read-only nil))
	     (delete-active-region)
	     (if (and overwrite-mode
		      (eq this-command 'self-insert-command))
		 (let ((overwrite-mode nil))
		   (self-insert-command
		    (prefix-numeric-value current-prefix-arg))
		   (setq this-command 'ignore)))))
    ;; If the user has quit here (for instance, if the user is
    ;; presented with a "changed on disk; really edit the buffer?"
    ;; prompt, but hit `C-g'), just ding.
    (quit (ding))
    ;; If ask-user-about-supersession-threat signals an error,
    ;; stop safe_run_hooks from clearing out pre-command-hook.
    (file-supersession (message "%s" (cadr data)) (ding))
    (text-read-only
     ;; This signal may come from the boundary check below,
     ;; `delete-active-region', or `self-insert-command' (when
     ;; `overwrite-mode' is non-nil).
     ;; To avoid clearing out `pre-command-hook' we handle this case
     ;; by issuing a simple message.  Note, however, that we do not
     ;; handle all related problems: When read-only text ends before
     ;; the end of the region, the latter is not deleted but any
     ;; subsequent insertion would succeed.  Stop the command to prevent
     ;; that insertion.  The boundary immediately before the region is
     ;; checked by `delete-selection--read-only-insertion-p' before deletion.
     (setq this-command 'ignore)
     (message "Text is read-only") (ding))))

(defun delete-selection-pre-hook ()
  "Function run before commands that delete selections are executed.
Commands which will delete the selection need a `delete-selection'
property on their symbol; commands which insert text but don't
have this property won't delete the selection.
See `delete-selection-helper'."
  (when (and delete-selection-mode (use-region-p)
	     (not buffer-read-only)
             (or (null delete-selection-temporary-region)
                 (and delete-selection-temporary-region
                      (consp transient-mark-mode)
                      (eq (car transient-mark-mode) 'only))
                 (and (not (eq delete-selection-temporary-region 'selection))
                      (eq transient-mark-mode 'lambda))))
    (delete-selection-helper (and (symbolp this-command)
                                  (get this-command 'delete-selection)))))

(defun delete-selection-uses-region-p ()
  "Return t when `delete-selection-mode' should not delete the region.

The `self-insert-command' could be the current command or may be
called by the current command.  If this function returns nil,
then `delete-selection' is allowed to delete the region.

This function is intended for use as the value of the
`delete-selection' property of a command, and shouldn't be used
for anything else.  In particular, `self-insert-command' has this
function as its `delete-selection' property, so that \"electric\"
self-insert commands that act on the region could adapt themselves
to `delete-selection-mode'."
  (not (run-hook-with-args-until-success
        'self-insert-uses-region-functions)))

(put 'self-insert-command 'delete-selection 'delete-selection-uses-region-p)

(put 'insert-char 'delete-selection t)
(put 'quoted-insert 'delete-selection t)

(put 'yank 'delete-selection 'yank)
(put 'yank-pop 'delete-selection 'yank)
(put 'yank-from-kill-ring 'delete-selection 'yank)
(put 'clipboard-yank 'delete-selection 'yank)
(put 'insert-register 'delete-selection t)
;; delete-backward-char and delete-forward-char already delete the selection by
;; default, but not delete-char.
(put 'delete-char 'delete-selection 'supersede)

(put 'reindent-then-newline-and-indent 'delete-selection t)
(put 'newline-and-indent 'delete-selection t)
(put 'newline 'delete-selection t)
(put 'electric-newline-and-maybe-indent 'delete-selection t)
(put 'open-line 'delete-selection t)

;; This is very useful for canceling a selection in the minibuffer without
;; aborting the minibuffer.
(defun minibuffer-keyboard-quit ()
  "Abort recursive edit.
In Delete Selection mode, if the mark is active, just deactivate it;
then it takes a second \\[keyboard-quit] to abort the minibuffer."
  (interactive)
  (if (and delete-selection-mode (region-active-p))
      (setq deactivate-mark t)
    (abort-minibuffers)))

(define-key minibuffer-local-map "\C-g" 'minibuffer-keyboard-quit)

(defun delsel-unload-function ()
  "Unload the Delete Selection library."
  (define-key minibuffer-local-map "\C-g" 'abort-recursive-edit)
  (dolist (sym '(self-insert-command insert-char quoted-insert yank
                 clipboard-yank insert-register newline-and-indent
                 reindent-then-newline-and-indent newline open-line))
    (put sym 'delete-selection nil))
  ;; continue standard unloading
  nil)

(provide 'delsel)

;;; delsel.el ends here
