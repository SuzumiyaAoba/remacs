;;; -*- lexical-binding: nil; -*-
;; The file-completion setting controls case folding when the path cannot
;; identify a case-insensitive filesystem.
(let ((root (make-temp-file "qa-file-relative-case-" t)))
  (unwind-protect
      (let* ((base (expand-file-name "Ä/" root))
             (file (expand-file-name "ä/leaf" root)))
        (qa (let ((read-file-name-completion-ignore-case t))
              (file-relative-name file base))
            "leaf")
        (qa (let ((read-file-name-completion-ignore-case nil))
              (file-relative-name file base))
            "../ä/leaf")
        (when (file-name-case-insensitive-p root)
          (make-directory base)
          (qa (let ((read-file-name-completion-ignore-case nil))
                (file-relative-name file base))
              "leaf")))
    (delete-directory root t)))
(princ (qa--done))
