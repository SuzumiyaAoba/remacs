;;; -*- lexical-binding: nil; -*-
(when (eq system-type 'darwin)
  (let* ((base temporary-file-directory)
         (missing (make-temp-name (expand-file-name "remacs-missing-" base))))
    (qa (file-name-case-insensitive-p missing)
        (file-name-case-insensitive-p base))
    (qa (file-name-case-insensitive-p (file-name-as-directory missing)) nil)
    (qa (file-name-case-insensitive-p (concat missing "/child/file")) nil)))
(when (eq system-type 'darwin)
  (let ((file (make-temp-file "remacs-case-file-")))
    (unwind-protect
        (qa (file-name-case-insensitive-p (concat file "/child")) nil)
      (delete-file file))))
(when (getenv "REMACS_CASE_PROBE")
  ;; The test volume is case-sensitive and mounted beneath a case-insensitive
  ;; directory. Query the mount itself as well as a path below it.
  (qa (let ((mount (getenv "REMACS_CASE_PROBE")))
        (list (file-name-case-insensitive-p (file-name-directory mount))
              (file-name-case-insensitive-p mount)
              (file-name-case-insensitive-p (file-name-as-directory mount))
              (file-name-case-insensitive-p (expand-file-name "missing/child" mount))))
      '(t nil nil nil)))
(princ (qa--done))
