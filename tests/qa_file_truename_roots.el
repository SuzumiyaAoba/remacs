;;; -*- lexical-binding: t; -*-
;; Issue #104: preserve a double root through symlink resolution, and
;; resolve components in their physical order before interpreting `..'.
(defvar qa104-case)
(defvar qa104-prefix)
(defvar qa104-base)
(qa-err-data (file-truename nil) 'wrong-type-argument '(arrayp nil))
(qa-err-data (file-truename t) 'wrong-type-argument '(arrayp t))
(qa-err-data (file-truename 'qa104-name) 'wrong-type-argument '(arrayp qa104-name))
(qa-err-data (file-truename 1) 'wrong-type-argument '(stringp 1))
(qa-err-data (file-truename 1.0) 'wrong-type-argument '(stringp 1.0))
(qa-err-data (file-truename [1]) 'wrong-type-argument '(stringp [1]))
(qa-err-data (file-truename '(a)) 'wrong-type-argument '(stringp (a)))
(qa (file-truename "/") "/")
(qa (file-truename "//") "//")
(qa (file-truename "///") "/")
(qa (file-truename "////") "/")

(let* ((directory (make-temp-file "qa104-roots-" t))
       (qa104-base (directory-file-name (file-truename directory))))
  (unwind-protect
      (progn
        (make-directory (concat qa104-base "/real/deep") t)
        (make-directory (concat qa104-base "/real/other"))
        (with-temp-file (concat qa104-base "/real/deep/leaf") (insert "data"))
        (make-symbolic-link "real/deep" (concat qa104-base "/link"))
        (make-symbolic-link (concat qa104-base "/real/deep") (concat qa104-base "/absolute"))
        (make-symbolic-link (concat "/" qa104-base "/real/deep") (concat qa104-base "/absolute-double"))
        (make-symbolic-link "real/deep/" (concat qa104-base "/link-slash"))
        (make-symbolic-link "../other" (concat qa104-base "/real/deep/next"))
        ;; Exactly two leading slashes survive; three or more collapse.
        (dolist (qa104-prefix '("" "/" "//" "///"))
          (dolist (qa104-case '(("" "") ("/" "/")
                               ("/link" "/real/deep") ("/link/" "/real/deep/")
                               ("/absolute" "/real/deep")
                               ("/absolute-double" "/real/deep")
                               ("/link-slash" "/real/deep/")
                               ("/link/.." "/real")
                               ("/link/missing" "/real/deep/missing")
                               ("/link/missing/.." "/real/deep")
                               ("/link/missing/../leaf" "/real/deep/leaf")
                               ("/link/missing/../next/new" "/real/other/new")
                               ("/missing/../leaf" "/leaf")
                               ("/missing/./tail/" "/missing/tail/")))
            (qa (file-truename (concat qa104-prefix qa104-base (car qa104-case)))
                (concat (if (or (equal (car qa104-case) "/absolute-double")
                                (and (equal qa104-prefix "/")
                                     (not (equal (car qa104-case) "/absolute"))))
                            "/" "")
                        qa104-base (cadr qa104-case)))))
        (qa (let ((default-directory (concat qa104-base "/"))) (file-truename "link/.."))
            (concat qa104-base "/real"))
        (qa (let ((default-directory (concat "/" qa104-base "/"))) (file-truename "link/.."))
            (concat "/" qa104-base "/real"))
        (qa (let ((process-environment (cons (concat "HOME=" qa104-base) process-environment)))
              (file-truename "~/link/..")) (concat qa104-base "/real")))
    (delete-directory directory t)))

(qa
 (let* ((root (make-temp-file "qa-coded-truename-" t))
        (default-directory (file-name-as-directory root)))
   (unwind-protect
       (progn
         (let ((file-name-coding-system 'utf-8-unix))
           (make-directory "parentÿ/deep" t)
           (make-symbolic-link "parentÿ/deep" "aliasÿ")
           (make-symbolic-link (unibyte-string ?x #xff) "raw"))
         (list
          (let ((file-name-coding-system 'iso-latin-1))
            (mapcar (lambda (name) (file-name-nondirectory (file-truename name)))
                    '("aliasÃ¿" "aliasÃ¿/.." "aliasÃ¿/../missing")))
          (let ((file-name-coding-system 'utf-8-unix))
            (string-to-list (file-name-nondirectory (file-truename "raw"))))))
     (delete-directory root t)))
 '(("deep" "parentÃ¿" "missing") (120 #x3fffff)))

(qa
 (let* ((root (make-temp-file "qa-truename-cycle-" t))
        (default-directory (file-name-as-directory root)))
   (unwind-protect
       (progn
         (make-directory "real")
         (make-symbolic-link "real" "good")
         (make-symbolic-link "loop" "loop")
         (make-symbolic-link "second" "first")
         (make-symbolic-link "first" "second")
         (let ((cycle-error
                (lambda (function arguments)
                  (condition-case err
                      (apply function arguments)
                    (error (string-prefix-p "Apparent cycle of symbolic links for "
                                            (error-message-string err)))))))
           (list (funcall cycle-error 'file-truename '("loop"))
                 (funcall cycle-error 'file-truename '("first"))
                 (funcall cycle-error 'file-truename '("loop/child"))
                 (funcall cycle-error 'file-in-directory-p (list "loop/child" root))
                 (file-name-nondirectory (file-truename "good/../good")))))
     (delete-directory root t)))
 '(t t t t "real"))

(qa
 (let* ((root (make-temp-file "qa-truename-state-" t))
        (default-directory (file-name-as-directory root))
        (exhausted (list 0))
        (counter (list 1000))
        (cache (list nil))
        (root-counter (list 1)))
   (unwind-protect
       (progn
         (make-directory "real")
         (make-symbolic-link "real" "link")
         (let* ((failure (condition-case err
                             (file-truename "link" exhausted)
                           (error (car err))))
                (first (file-truename "link" counter cache))
                (after-first (car counter))
                (second (file-truename "link" counter cache)))
           (list failure (car exhausted)
                 (file-name-nondirectory first) (equal first second)
                 (> (- 1000 after-first) (- after-first (car counter)))
                 (consp (car cache))
                 (file-truename "/" root-counter) (car root-counter))))
     (delete-directory root t)))
 '(error -1 "real" t t t "/" 0))

(qa
 (let ((default-directory temporary-file-directory)
       (file-name-handler-alist
        (list (cons "^qa-relative:" (lambda (operation name) (list operation name))))))
   (list (file-truename "qa-relative:target")
         (file-truename "qa-relative:target" (list 1))))
 '((file-truename "qa-relative:target")
   (file-truename "qa-relative:target")))

(qa
 (let* ((root (make-temp-file "qa-truename-handler-" t))
        (physical (file-name-as-directory (file-truename root)))
        (virtual (concat physical "virtual"))
        (default-directory (file-name-as-directory virtual))
        (calls nil)
        (handler (make-symbol "qa-truename-handler"))
        (file-name-handler-alist
         (list (cons (concat "^" (regexp-quote virtual) "$") handler))))
   (fset handler (lambda (operation name)
                   (push (list operation name) calls)
                   (directory-file-name physical)))
   (put handler 'operations '(file-truename))
   (unwind-protect
       (let ((link (concat physical "link")))
         (make-symbolic-link virtual link)
         (list (equal (file-truename "child") (concat physical "child"))
               (equal (file-truename link) (directory-file-name physical))
               (equal calls (make-list 2 (list 'file-truename virtual)))))
     (delete-directory root t)))
 '(t t t))

(qa
 (let* ((root (make-temp-file "qa-file-in-directory-case-" t))
        (default-directory (file-name-as-directory root)))
   (unwind-protect
       (progn
         (make-directory "real")
         (make-directory "real-other")
         (write-region "data" nil "real/file" nil 'quiet)
         (make-symbolic-link "real" "alias")
         (make-symbolic-link "real/missing" "dangling")
         (mapcar (lambda (pair) (apply #'file-in-directory-p pair))
                 '(("REAL/file" "real") ("REAL/missing" "real")
                   ("real/missing" "REAL") ("real" "REAL")
                   ("alias/missing" "real") ("dangling" "real")
                   ("real-other/missing" "real") ("real/missing" "alias")
                   ("real/file" "real") ("real" "real"))))
     (delete-directory root t)))
 '(nil nil nil nil t t nil t t t))

(defvar qa104-resolved-directory)
(defvar qa104-directory-operations)
(defun qa104-directory-handler (operation name)
  (push (list operation (file-name-nondirectory name)) qa104-directory-operations)
  (if (eq operation 'file-directory-p) t qa104-resolved-directory))
(put 'qa104-directory-handler 'operations '(file-directory-p file-truename))

(qa
 (let* ((root (make-temp-file "qa-directory-handler-" t))
        (default-directory (file-name-as-directory root))
        (physical (expand-file-name "physical"))
        (virtual (expand-file-name "virtual"))
        (inside (expand-file-name "file" physical))
        (qa104-directory-operations nil)
        (qa104-resolved-directory (file-truename physical)))
   (unwind-protect
       (progn
         (make-directory physical)
         (write-region "data" nil inside nil 'quiet)
         (make-symbolic-link "virtual" "alias")
         (let ((file-name-handler-alist
                (list (cons (regexp-quote virtual) 'qa104-directory-handler))))
           (list (file-in-directory-p inside virtual)
                 (file-in-directory-p "alias/file" physical)
                 (nreverse qa104-directory-operations))))
     (delete-directory root t)))
 '(t t ((file-directory-p "virtual") (file-truename "virtual") (file-truename "virtual"))))

(princ (qa--done)) (terpri)
