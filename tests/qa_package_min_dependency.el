;;; qa_package_min_dependency.el --- Package dependency version regression -*- lexical-binding:t -*-

(require 'package-activate)

(qa (cdr (assq 'cl-lib package--builtin-versions)) '(1 0))
(qa (package-built-in-p 'cl-lib '(1 0)) t)
(qa (package-built-in-p 'cl-lib '(1 1)) nil)

(qa
 (let* ((app (package-desc-create :name 'qa-cl-lib-client :version '(1 0)
                                  :reqs '((cl-lib (1 0)))
                                  :dir temporary-file-directory))
        (package-alist `((qa-cl-lib-client ,app)))
        (package-activated-list nil)
        (package-load-list '(all))
        (package--quickstart-pkgs nil))
   (and (package-activate 'qa-cl-lib-client)
        (memq 'qa-cl-lib-client package-activated-list)
        t))
 t)

(qa
 (let ((root (make-temp-file "remacs-package-min-dependency-" t)))
   (unwind-protect
       (let* ((dep-dir (expand-file-name "qa-dep-1.0" root))
              (app-dir (expand-file-name "qa-app-1.0" root)))
         (make-directory dep-dir)
         (make-directory app-dir)
         (let* ((dep (package-desc-create
                      :name 'qa-dep :version '(1 0) :dir dep-dir))
                (app (package-desc-create
                      :name 'qa-app :version '(1 0)
                      :reqs '((qa-dep (2 0))) :dir app-dir))
                (package-alist `((qa-app ,app) (qa-dep ,dep)))
                (package-activated-list nil)
                (package-load-list '(all))
                (package--builtin-versions nil)
                (package--builtins nil)
                (package--quickstart-pkgs nil))
           (list (package-activate 'qa-app)
                 (memq 'qa-app package-activated-list)
                 (memq 'qa-dep package-activated-list))))
     (delete-directory root t)))
 '(nil nil nil))

(princ (qa--done))
