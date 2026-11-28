;;; -*- lexical-binding: nil; -*-
;; lock-file reports the caller's path while locking through its truename (#606).
(when (eq system-type 'darwin)
  (let* ((root (make-temp-file "qa-lock-original-path-" t))
         (dir (expand-file-name "real" root))
         (alias (expand-file-name "alias" root)))
    (unwind-protect
        (progn
          (make-directory dir)
          (make-symbolic-link dir alias)
          (let* ((file (expand-file-name "lock.txt" alias))
                 (canonical (file-truename file))
                 (lock (make-lock-file-name canonical)))
            (write-region "" nil file nil 'quiet)
            (make-symbolic-link "other@remote.42:1" lock)
            (qa (not (equal file canonical)) t)
            (qa (condition-case err
                    (progn (lock-file file) nil)
                  (file-locked (cadr err)))
                file)))
      (delete-directory root t))))
(princ (qa--done))
