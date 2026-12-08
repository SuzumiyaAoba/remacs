;;; qa_dired_chmod_directory_x.el --- Dired directory X regression -*- lexical-binding: t -*-

(require 'cl-lib)
(require 'dired-aux)

(defun qa-dired-chmod-directory (directory &optional reader)
  (cl-letf (((symbol-function 'dired-get-marked-files)
             (lambda (&rest _) (list directory)))
            ((symbol-function 'dired-get-filename)
             (lambda (&rest _) directory))
            ((symbol-function 'dired-mark-read-string)
             (or reader (lambda (&rest _) "u+X")))
            ((symbol-function 'dired-do-redisplay) #'ignore)
            ((symbol-function 'dired-post-do-command) #'ignore))
    (with-temp-buffer
      (dired-do-chmod))))

(if qa--remacs
    (progn
      (qa (file-modes-symbolic-to-number "u+X" #o600) #o600)
      (qa (file-modes-symbolic-to-number "u+X" #o600 t) #o700)
      (qa (let ((directory (make-temp-file "dired-read-mode-X-" t)))
            (unwind-protect
                (progn
                  (set-file-modes directory #o600)
                  (cl-letf (((symbol-function 'read-string) (lambda (&rest _) "u+X")))
                    (read-file-modes nil directory)))
              (set-file-modes directory #o700)
              (delete-directory directory t)))
          #o700)
      (qa (let ((directory (make-temp-file "dired-chmod-X-" t)))
            (unwind-protect
                (progn
                  (set-file-modes directory #o600)
                  (qa-dired-chmod-directory directory)
                  (file-modes directory))
              (set-file-modes directory #o700)
              (delete-directory directory t)))
          #o700))
  ;; GNU 31.1 leaves a directory at #o600 after Dired applies u+X.
  (qa-xf (let ((directory (make-temp-file "dired-chmod-X-" t)))
           (unwind-protect
               (progn
                 (set-file-modes directory #o600)
                 (qa-dired-chmod-directory directory)
                 (file-modes directory))
             (set-file-modes directory #o700)
             (delete-directory directory t)))
         #o700
         "Dired applies X to directories without existing execute bits"))

(when qa--remacs
  (qa (let ((directory (make-temp-file "dired-chmod-default-" t))
            prompt-default)
        (unwind-protect
            (progn
              (set-file-modes directory #o1744)
              (qa-dired-chmod-directory
               directory
               (lambda (_prompt _initial _operation _arg _files default)
                 (setq prompt-default default)
                 (copy-sequence default)))
              (list prompt-default (file-modes directory)))
          (delete-directory directory t)))
      '("1744" #o1744)))

(princ (qa--done))
