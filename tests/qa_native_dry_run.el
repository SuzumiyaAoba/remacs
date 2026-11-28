;;; Native compiler dry runs. -*- lexical-binding: t; -*-
(require 'comp)

(qa (list (hash-table-test comp-subr-arities-h)
          (gethash 'car comp-subr-arities-h))
    '(equal (1 . 1)))

(qa-lex
    (let* ((directory (make-temp-file "qa-native-dry-run-" t))
           (source (expand-file-name "input.el" directory))
           (file-output (expand-file-name "file.eln" directory))
           (function-output (expand-file-name "function.eln" directory))
           (comp-dry-run t)
           (seen nil)
           (comp-post-pass-hooks
            (mapcar (lambda (pass)
                      (list pass (lambda (_) (push pass seen))))
                    '(comp--spill-lap comp--limplify comp--final))))
      (unwind-protect
          (progn
            (with-temp-file source
              (insert ";;; -*- lexical-binding: t; -*-\n"
                      "(defun qa-native-dry-function (x) (if (fixnump x) (+ x 1) x))\n"))
            (let ((file-result
                   (list (native-compile source file-output)
                         (file-exists-p file-output)
                         (nreverse seen))))
              (setq seen nil)
              (list file-result
                    (list (condition-case err
                              (native-compile (lambda (x) (+ x 1)) function-output)
                            (error (car err)))
                          (file-exists-p function-output)
                          (nreverse seen)))))
        (delete-directory directory t)))
  '((nil nil (comp--spill-lap comp--limplify comp--final))
    (wrong-type-argument nil (comp--spill-lap comp--limplify comp--final))))

(princ (qa--done))
