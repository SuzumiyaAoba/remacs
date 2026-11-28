;;; -*- lexical-binding: nil; -*-
;; Issue #31: GNU's interpreted-closure constructor and shared environments.

(qa-prin1 (eval '(let ((unused 9)) (lambda () "k")) t) "#[nil (\"k\") (t)]")
(qa (eval '(let ((needed 7) (unused 9))
             (aref (lambda () needed) 2)) t) '((needed . 7)))
(qa (eval '(let ((unused 9)) (aref (lambda () 'unused) 2)) t) '(t))
(qa (eval '(let ((needed 7) (unused 9))
             (funcall (lambda () needed))) t) 7)
(qa (eval '(let ((x 1))
             (let ((setter (lambda (value) (setq x value)))
                   (getter (lambda () x)))
               (list (funcall setter 4) (funcall getter) x))) t) '(4 4 4))
(qa (eval '(let ((x 1))
             (let ((first (lambda () (setq x (1+ x))))
                   (second (lambda () (setq x (1+ x)))))
               (list (funcall first) (funcall second) x))) t) '(2 3 3))
(qa (eval '(let ((x 1))
             (let ((function (lambda () x))) (setq x 7) (funcall function))) t) 7)
(qa (eval '(let ((x 1))
             (let ((function (lambda () x)))
               (setcdr (assq 'x (aref function 2)) 12) x)) t) 12)
(qa (eval '(let ((x 1))
             (let ((first (lambda () x)) (second (lambda () x)))
               (eq (assq 'x (aref first 2)) (assq 'x (aref second 2))))) t) t)

;; Issue #70: argument-bearing closures with no free variables keep
;; the (t) lexical marker. Quoted names do not capture. GNU retains
;; body references conservatively even when an inner binding shadows.
(qa-prin1 (eval '(let ((x 5)) (lambda (y) y)) t) "#[(y) (y) (t)]")
(qa (eval '(let ((x 5))
             (let ((f (lambda (y) y))) (aref f 2))) t) '(t))
(qa (eval '(let ((x 5)) (aref (lambda (x) x) 2)) t) '((x . 5)))
(qa (eval '(let ((x 5))
             (aref (lambda (y) (let ((x y)) x)) 2)) t) '((x . 5)))
(qa (eval '(let ((x 5)) (aref (lambda (y) 'x) 2)) t) '(t))
(qa (eval '(let ((x 5) (unused 7))
             (aref (lambda (y) (+ x y)) 2)) t) '((x . 5)))
(qa-prin1 (eval '(let ((x 5)) (lambda (y) (+ x y))) t)
          "#[(y) ((+ x y)) ((x . 5))]")
(qa (funcall (eval '(let ((x 5)) (lambda (x) x)) t) 3) 3)
(qa (funcall (eval '(let ((x 5) (unused 7)) (lambda (y) (+ x y))) t) 3) 8)

;; Raw construction keeps the original environment and its persistent
;; spine. Later let* bindings cannot appear in an earlier capture.
(dolist (qa31-constructor '(nil make-interpreted-closure cconv-make-interpreted-closure))
  (qa (let ((internal-make-interpreted-closure-function qa31-constructor))
        (eval '(let* ((qa31-early (lambda () qa31-later)) (qa31-later 5))
                 (condition-case nil (funcall qa31-early) (void-variable 'absent))) t)) 'absent)
  (qa (let ((internal-make-interpreted-closure-function qa31-constructor))
        (eval '(let ((x 1))
                 (let ((function (lambda () (setq x 8))))
                   (funcall function) x)) t)) 8))
(qa (let ((internal-make-interpreted-closure-function nil))
      (eval '(let ((x 1) (y 2)) (aref (lambda () x) 2)) t)) '((y . 2) (x . 1) t))
(qa (eval '(let ((x 1) (y 2))
             (aref (lambda () :closure-dont-trim-context x) 2)) t)
    '((y . 2) (x . 1) t))
(qa (eval '(let ((x 1) (y 2))
             (aref (lambda () :closure-dont-trim-context) 2)) t) '(t))

;; Constructors receive five raw parts and can return arbitrary values.
(qa (let ((internal-make-interpreted-closure-function
           (lambda (args body env doc iform) (list args body env doc iform))))
      (eval '(let ((unused 9))
               #'(lambda (arg) "doc" (interactive "p") (+ arg 1))) t))
    '((arg) ((+ arg 1)) ((unused . 9) t) "doc" (interactive "p")))
(qa (let ((internal-make-interpreted-closure-function (lambda (&rest _) 'custom)))
      (eval '(function (lambda () 1)) t)) 'custom)
(qa (let ((internal-make-interpreted-closure-function
           (lambda (args body env doc iform) (list args body env doc iform))))
      (eval '(function (lambda 5 . 9)) t)) '(5 9 (t) nil nil))
(qa (let ((internal-make-interpreted-closure-function
           (lambda (args body env doc iform) (list args body env doc iform))))
      (eval '(function (lambda ())) t)) '(nil (nil) (t) nil nil))
(qa (let ((internal-make-interpreted-closure-function
           (lambda (args body env doc iform) (list args body env doc iform))))
      (eval '(function (lambda () (:documentation nil) 7)) t)) '(nil (7) (t) nil nil))
(qa (let ((internal-make-interpreted-closure-function (lambda (&rest _) (error "Must not run"))))
      (funcall (eval '(function (lambda () 7)) nil))) 7)
;; GNU's constructor checks that BODY is a cons, but Fprogn ignores a
;; non-list tail after evaluating the cons prefix.
(qa (let* ((body (cons '(+ 20 22) 'ignored))
           (function (make-interpreted-closure nil body nil)))
      (list (eq (aref function 1) body) (funcall function)))
    '(t 42))
(qa (let* ((body (list 42))
           (function (make-interpreted-closure nil body nil)))
      (setcar body 7)
      (funcall function))
    7)
(qa (let* ((body-a (list 42))
           (function-a (make-interpreted-closure nil body-a nil))
           (function-b (make-interpreted-closure nil (list 7) nil)))
      (setcar body-a 7)
      (list (equal function-a function-b)
            (= (sxhash-equal function-a) (sxhash-equal function-b))))
    '(t t))
(qa (fboundp 'internal-make-interpreted-closure-function) nil)
(qa (let ((internal-make-interpreted-closure-function (lambda (&rest _) 'custom)))
      (eval '(defun qa31-custom-defun () 7) t)
      (symbol-function 'qa31-custom-defun)) 'custom)
(qa (let ((internal-make-interpreted-closure-function (lambda (&rest _) 'custom)))
      (eval '(defmacro qa31-custom-macro () 7) t)
      (symbol-function 'qa31-custom-macro)) '(macro . custom))

;; `defalias' checks NAME only after evaluating its function argument.
(qa (let ((constructor-ran nil)
          (internal-make-interpreted-closure-function
           (lambda (&rest _) (setq constructor-ran t) 'custom)))
      (condition-case nil (eval '(defun 5 () 7) t) (error nil))
      constructor-ran)
    t)
(qa (let ((constructor-ran nil)
          (internal-make-interpreted-closure-function
           (lambda (&rest _) (setq constructor-ran t) 'custom)))
      (condition-case nil (eval '(defmacro 5 () 7) t) (error nil))
      constructor-ran)
    t)

;; The real optimizer handles expansion/free variables and explicit envs.
(qa (eval '(let ((value 7) (unused 9))
             (funcall (lambda () (when t value)))) t) 7)
(qa (let* ((binding (cons 'x 1)) (env (list binding))
           (function (eval '(lambda () x) env)))
      (setcdr binding 8) (funcall function)) 8)
(qa (let* ((binding (cons 'x 1)) (env (list binding))
           (function (eval '(lambda () (setq x 8)) env)))
      (funcall function) (cdr binding)) 8)
(qa-err (let ((internal-make-interpreted-closure-function 'qa31-absent-constructor))
          (eval '(lambda () 1) t)) 'void-function)

;; The lambda constructor compares its literal marker by identity after
;; the keyword's public name has been removed from the obarray.
(qa (let* ((tag :documentation)
           (form (list 'function (list 'lambda nil (list tag "doc") 42))))
      (unintern tag obarray)
      (let ((function (eval form t)))
        (list (funcall function) (documentation function))))
    '(42 "doc"))

;; Function properties belong to symbol objects, even after uninterning.
(qa (let* ((closure-symbol 'closure)
           (function (list closure-symbol '(t) nil nil)))
      (unintern closure-symbol obarray)
      (let ((failure
             (condition-case err
                 (function-put function 'qa-closure-property 'recorded)
               (wrong-type-argument
                (list (car err) (cadr err) (eq (nth 2 err) function))))))
        (list failure
              (function-put closure-symbol 'qa-closure-property 'recorded)
              (function-get closure-symbol 'qa-closure-property)
              (function-get (intern "closure") 'qa-closure-property))))
    '((wrong-type-argument (symbolp symbol-with-pos-p) t) recorded recorded nil))

(princ (qa--done)) (terpri)
