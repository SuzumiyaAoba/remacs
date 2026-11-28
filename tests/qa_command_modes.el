;;; -*- lexical-binding: t; -*-
(defun qa-command-modes-value (value)
  (interactive "p" text-mode prog-mode)
  value)

(defun qa-command-modes-empty ()
  (interactive)
  42)

(defun qa-command-modes-info (function)
  (list (command-modes function) (interactive-form function)))

(qa (list (qa-command-modes-info #'qa-command-modes-value)
          (aref (symbol-function 'qa-command-modes-value) 5))
    '(((text-mode prog-mode) (interactive "p")) ["p" (text-mode prog-mode)]))
(qa (qa-command-modes-info #'qa-command-modes-empty) '(nil (interactive nil)))
(qa (qa-command-modes-info '(lambda () (ignore) (interactive "p" text-mode) 42))
    '((text-mode) (interactive "p")))
(qa (qa-command-modes-info '(lambda () (interactive) 42)) '(nil (interactive)))
(qa (with-temp-buffer
      (mapcar (lambda (mode)
                (funcall mode)
                (and (command-completion-default-include-p 'qa-command-modes-value
                                                           (current-buffer)) t))
              '(fundamental-mode text-mode emacs-lisp-mode)))
    '(nil t t))

(defalias 'qa-command-modes-alias 'qa-command-modes-value)
(defalias 'qa-command-modes-alias-two 'qa-command-modes-alias)
(put 'qa-command-modes-alias 'command-modes '(view-mode))
(qa (qa-command-modes-info 'qa-command-modes-alias-two) '((view-mode) (interactive "p")))

(put 'qa-command-modes-unbound 'command-modes '(text-mode))
(qa (command-modes 'qa-command-modes-unbound) nil)
(autoload 'qa-command-modes-auto "qa-command-modes-unavailable" nil '(text-mode prog-mode))
(qa (list (command-modes 'qa-command-modes-auto)
          (autoloadp (symbol-function 'qa-command-modes-auto)))
    '((text-mode prog-mode) t))

(qa (qa-command-modes-info (make-byte-code 0 "\300\207" [42] 1 nil [nil (text-mode)]))
    '((text-mode) (interactive nil)))

(let* ((directory (make-temp-file "qa-command-modes-" t))
       (source (expand-file-name "modes.el" directory))
       (bytecode (concat source "c")))
  (unwind-protect
      (progn
        (with-temp-file source
          (insert ";;; -*- lexical-binding: t; -*-\n"
                  "(defun qa-command-modes-file () (interactive nil text-mode prog-mode) 42)\n"))
        (byte-compile-file source)
        (load bytecode nil t t)
        (qa (qa-command-modes-info #'qa-command-modes-file)
            '((text-mode prog-mode) (interactive nil)))
        (when (native-comp-available-p)
          (require 'comp)
          (let ((comp-running-batch-compilation t))
            (native-elisp-load (native-compile source (expand-file-name "ordinary.eln" directory)))
            (qa (qa-command-modes-info #'qa-command-modes-file)
                '((text-mode prog-mode) (interactive nil)))
            (let ((comp-post-pass-hooks '((comp--final ignore))))
              (native-elisp-load (native-compile source (expand-file-name "passes.eln" directory)))
              (qa (qa-command-modes-info #'qa-command-modes-file)
                  '((text-mode prog-mode) (interactive nil))))
            (qa (qa-command-modes-info (native-compile #'qa-command-modes-value))
                '(nil (interactive "p"))))))
    (delete-directory directory t)))

(princ (qa--done))
