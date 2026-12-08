;;; -*- lexical-binding: nil; -*-
;; file-system-info dispatches through filename handlers (#512).
(qa (let ((file-name-handler-alist
           (cons (cons "^/qa-vfs/"
                       (lambda (operation &rest args)
                         (if (eq operation 'file-system-info)
                             '(10 9 8)
                           (car args))))
                 file-name-handler-alist)))
      (file-system-info "/qa-vfs/file"))
    '(10 9 8))
(defun qa-fs-info-expand (_operation _path _directory) "/qa-fs-info/target")
(defun qa-fs-info-handler (operation path) (list operation path))
(put 'qa-fs-info-expand 'operations '(expand-file-name))
(put 'qa-fs-info-handler 'operations '(file-system-info))

(qa (let ((file-name-handler-alist '(("^qa-fs-info:" . qa-fs-info-expand)
                                    ("^/qa-fs-info/" . qa-fs-info-handler))))
      (file-system-info "qa-fs-info:source"))
    '(file-system-info "/qa-fs-info/target"))

(princ (qa--done))
