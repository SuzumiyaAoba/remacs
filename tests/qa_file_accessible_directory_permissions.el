;;; -*- lexical-binding: nil; -*-
;; Directory accessibility follows search permission (#519).
(unless (zerop (user-real-uid))
  (let ((directory (make-temp-file "qa-accessible-directory-" t)))
    (unwind-protect
        (progn
          (set-file-modes directory 0)
          (qa (list (file-directory-p directory)
                    (file-accessible-directory-p directory))
              '(t nil))
          (set-file-modes directory #o100)
          (qa (list (file-readable-p directory)
                    (file-accessible-directory-p directory))
              '(nil t))
          (set-file-modes directory #o400)
          (qa (list (file-readable-p directory)
                    (file-accessible-directory-p directory))
              '(t nil)))
      (set-file-modes directory #o700)
      (delete-directory directory))))
(princ (qa--done))
