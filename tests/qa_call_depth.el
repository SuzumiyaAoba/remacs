;;; eval, funcall and Bcall share GNU's nesting counter. -*- lexical-binding: t; -*-
(require 'bytecomp)
(defvar qa-cd-count 0)
(defvar qa-cd-callee 'qa-cd-count-rec)
(defun qa-cd-run (form compiled)
  (let ((definition (list 'lambda nil form)) (byte-optimize t))
    (fset 'qa-cd-rec (if compiled (byte-compile definition) (eval definition t))))
  (let ((max-lisp-eval-depth 110) (text-quoting-style 'curve))
    (condition-case err (qa-cd-rec) (error err))))

(qa (qa-cd-run '(qa-cd-rec) nil) '(excessive-lisp-nesting 111))
(qa (qa-cd-run '(funcall #'qa-cd-rec) nil) '(excessive-lisp-nesting 111))
(qa (qa-cd-run '(apply #'qa-cd-rec nil) nil) '(excessive-lisp-nesting 111))
(qa (qa-cd-run '(qa-cd-rec) t) '(error "Lisp nesting exceeds ‘max-lisp-eval-depth’"))
(qa (qa-cd-run '(funcall #'qa-cd-rec) t) '(error "Lisp nesting exceeds ‘max-lisp-eval-depth’"))
(qa (qa-cd-run '(apply #'qa-cd-rec nil) t) '(error "Lisp nesting exceeds ‘max-lisp-eval-depth’"))

;; The live limit honors a small dynamic binding and reports the integer
;; depth after GNU raises undersized limits to 100 on first overflow.
(defun qa-cd-small-limit-rec (n)
  (if (> n 0) (qa-cd-small-limit-rec (1- n)) 'done))
(qa (let ((max-lisp-eval-depth 5))
      (condition-case err
          (qa-cd-small-limit-rec 100)
        (excessive-lisp-nesting (list (car err) (cadr err)))))
    '(excessive-lisp-nesting 101))
(qa (let ((max-lisp-eval-depth 800))
      (condition-case err
          (qa-cd-small-limit-rec 500)
        (excessive-lisp-nesting (list (car err) (cadr err)))))
    '(excessive-lisp-nesting 801))

;; A dedicated opcode neither consumes another call depth nor consults
;; a redefined primitive's function cell.
(qa (let* ((byte-optimize t)
           (function (byte-compile '(lambda (value) (length value))))
           (saved (symbol-function 'length)))
      (unwind-protect
          (progn
            (fset 'length (lambda (_) 'overridden))
            (funcall function '(a b)))
        (fset 'length saved))) 2)

(qa (let* ((byte-optimize t)
           (function (byte-compile '(lambda (value) (string= value "same"))))
           (saved (symbol-function 'string-equal)))
      (unwind-protect
          (progn (fset 'string-equal (lambda (&rest _) nil)) (funcall function "same"))
        (fset 'string-equal saved))) t)
(qa (let* ((byte-optimize t)
           (function (byte-compile '(lambda (value) (string< value "z"))))
           (saved (symbol-function 'string-lessp)))
      (unwind-protect
          (progn (fset 'string-lessp (lambda (&rest _) nil)) (funcall function "a"))
        (fset 'string-lessp saved))) t)
(qa (let* ((byte-optimize t)
           (function (byte-compile '(lambda (value) (length value))))
           (saved (symbol-function 'length)))
      (unwind-protect
          (progn (fmakunbound 'length) (funcall function '(a b)))
        (fset 'length saved))) 2)

;; A fresh Lisp thread gives both startup modes the same initial eval depth.
;; Body-entry counts pin the additional funcall level as well as the limit.
(defun qa-cd-count-rec (indirect)
  (setq qa-cd-count (1+ qa-cd-count))
  (if indirect (funcall qa-cd-callee indirect) (qa-cd-count-rec indirect)))
(defun qa-cd-count-run ()
  (let ((max-lisp-eval-depth 110) (qa-cd-count 0))
      (condition-case nil (qa-cd-count-rec nil) (error nil))
      (let ((direct qa-cd-count))
        (setq qa-cd-count 0)
        (condition-case nil (qa-cd-count-rec t) (error nil))
        (list direct qa-cd-count))))
(qa (thread-join (make-thread #'qa-cd-count-run)) '(53 35))

(qa (let ((file (make-temp-file "qa-call-depth-autoload-" nil ".el")))
      (unwind-protect
          (progn
            (with-temp-file file
              (insert ";;; -*- lexical-binding: t; -*-\n"
                      "(defun qa-cd-auto ()\n"
                      "  (not (null (memq 'qa-cd-auto (mapcar #'cadr (backtrace-frames))))))\n"))
            (autoload 'qa-cd-auto file)
            (funcall 'qa-cd-auto))
        (fmakunbound 'qa-cd-auto)
        (delete-file file))) t)
(princ (qa--done)) (terpri)
