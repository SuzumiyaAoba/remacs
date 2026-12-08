;;; Load lookup must never substitute a replacement filename. -*- lexical-binding: nil; -*-
;; #767: U+FFFD and an extended character name distinct files.
(let* ((directory (make-temp-file "qa-load-name-" t))
       (replacement (expand-file-name (concat (string 65533) ".el") directory))
       (original (expand-file-name (concat (string 1703936) ".el") directory))
       (require-a (expand-file-name (concat "require-a-" (string 1703936) ".el") directory))
       (require-b (expand-file-name (concat "require-b-" (string 1703936) ".el") directory))
       (qa767-marker nil) (qa767-require-marker nil) (qa767-loaded-code nil)
       (qa767-load-names nil) (qa767-after-load nil))
  (unwind-protect
      (progn
        (with-temp-file replacement
          (insert ";;; -*- lexical-binding: nil; -*-\n(setq qa767-marker t)\n"))
        (dolist (entry '(("require-a-" qa767-feature-a) ("require-b-" qa767-feature-b)))
          (with-temp-file (expand-file-name (concat (car entry) (string 65533) ".el") directory)
            (insert ";;; -*- lexical-binding: nil; -*-\n(setq qa767-require-marker t)\n"
                    (format "(provide '%s)\n" (cadr entry)))))
        (qa (locate-library original t) nil)
        (qa-err (load original nil t t) 'file-missing)
        (qa qa767-marker nil)
        (qa (load original t t t) nil)
        (qa qa767-marker nil)
        (qa-err (load-file original) 'file-missing)
        (qa qa767-marker nil)
        (qa-err (require 'qa767-feature-a require-a) 'file-missing)
        (qa qa767-require-marker nil)
        (qa (featurep 'qa767-feature-a) nil)
        (setq qa767-require-marker nil)
        (qa (require 'qa767-feature-b require-b t) nil)
        (qa qa767-require-marker nil)
        (qa (featurep 'qa767-feature-b) nil)
        ;; A literal replacement filename remains a valid, explicitly chosen file.
        (qa (load replacement nil t t) t)
        (qa qa767-marker t)
        (dolist (code '(983168 983296))
          (let ((file (expand-file-name (concat (string code) ".el") directory)))
            (with-temp-file file
              (insert ";;; -*- lexical-binding: nil; -*-\n"
                      (format "(setq qa767-loaded-code %d)\n" code)
                      "(setq qa767-load-names (list load-file-name load-true-file-name (car current-load-list)))\n"
                      "(defun qa767-loaded-function () t)\n"))
            (let ((after-load-functions
                   (cons (lambda (name) (setq qa767-after-load name)) after-load-functions)))
              (qa (load file nil t t) t))
            (qa qa767-loaded-code code)
            (qa qa767-load-names (list file file file))
            (qa qa767-after-load file)
            (qa (symbol-file 'qa767-loaded-function 'defun) file)
            (qa (car (assoc file load-history)) file)
            (qa (locate-library file t) file)
            (qa (locate-library (file-name-nondirectory file) t (list directory)) file))))
    (dolist (feature '(qa767-feature-a qa767-feature-b))
      (when (featurep feature) (unload-feature feature t)))
    (delete-directory directory t)))
(when (eq system-type 'darwin)
  (qa
   (let* ((root (make-temp-file "qa-load-coded-name-" t))
          (physical (expand-file-name "dirÿ" root))
          (qa-load-coded-name nil))
     (unwind-protect
         (progn
           (let ((file-name-coding-system 'utf-8-unix))
             (make-directory physical)
             (write-region "(setq qa-load-coded-name load-file-name)\n" nil
                           (expand-file-name "leafÿ.el" physical) nil 'quiet))
           (let* ((file-name-coding-system 'iso-latin-1)
                  (directory (expand-file-name "dirÃ¿" root))
                  (expected (expand-file-name "leafÃ¿.el" directory))
                  (load-path (list directory)))
             (mapcar (lambda (name)
                       (setq qa-load-coded-name nil)
                       (list (load name t t) (equal qa-load-coded-name expected)))
                     (list "leafÃ¿" expected))))
       (let ((file-name-coding-system 'utf-8-unix))
         (delete-directory root t))))
   '((t t) (t t))))

(qa
 (let* ((root (make-temp-file "qa-load-default-" t))
        (default-directory (file-name-as-directory root))
        (file (expand-file-name "qa-load-default-leaf.el"))
        (qa-loaded-default-name nil))
   (unwind-protect
       (progn
         (write-region "(setq qa-loaded-default-name load-file-name)\n" nil file nil 'quiet)
         (let ((load-path nil))
           (list (load "qa-load-default-leaf" t t)
                 (equal qa-loaded-default-name file)
                 (load "./qa-load-default-leaf" t t)
                 (let ((load-path (list (expand-file-name "missing"))))
                   (load "./qa-load-default-leaf" t t)))))
     (delete-directory root t)))
 '(t t t nil))

(when (and (eq system-type 'darwin) (/= (user-real-uid) 0))
  (qa
   (let* ((root (make-temp-file "qa-load-permission-" t))
          (first (expand-file-name "first" root))
          (second (expand-file-name "second" root))
          (unreadable (expand-file-name "qa-load-access.el" first))
          (readable (expand-file-name "qa-load-access.el" second))
          (load-path (list first second))
          qa-loaded-access)
     (unwind-protect
         (progn
           (make-directory first)
           (make-directory second)
           (write-region "(setq qa-loaded-access 'first)\n" nil unreadable nil 'quiet)
           (write-region "(setq qa-loaded-access 'second)\n" nil readable nil 'quiet)
           (set-file-modes unreadable 0)
           (list (load "qa-load-access" t t)
                 qa-loaded-access
                 (load unreadable t t)
                 (condition-case err (load unreadable nil t)
                   (permission-denied (list (car err) (cadr err) (caddr err))))))
       (delete-directory root t)))
   '(t second nil (permission-denied "Cannot open load file" "Permission denied"))))

(qa
 (let* ((root (make-temp-file "qa-load-directory-" t))
        (first (expand-file-name "first" root))
        (second (expand-file-name "second" root))
        (shadow (expand-file-name "qa-load-dir.el" first))
        (compiled (expand-file-name "qa-load-dir.elc" second))
        (source (expand-file-name "qa-load-dir.el" second))
        (load-path (list first second))
        qa-loaded-directory)
   (unwind-protect
       (progn
         (make-directory shadow t)
         (make-directory compiled t)
         (write-region "(setq qa-loaded-directory load-file-name)\n"
                       nil source nil 'quiet)
         (list (load "qa-load-dir" t t)
               (equal qa-loaded-directory source)
               (load shadow t t t)
               (condition-case err (load shadow nil t t)
                 (file-error (list (car err) (caddr err))))))
     (delete-directory root t)))
 '(t t nil (file-error "Is a directory")))

(princ (qa--done))
