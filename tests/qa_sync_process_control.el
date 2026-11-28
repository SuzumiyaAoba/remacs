;;; -*- lexical-binding: t; -*-

(defun qa-sync-wait (predicate)
  (let ((deadline (+ (float-time) 5)))
    (while (and (not (funcall predicate)) (< (float-time) deadline))
      (sleep-for 0.02))
    (and (funcall predicate) t)))

(defun qa-sync-detached (region)
  (let* ((dir (make-temp-file "qa-sync-detached-" t))
         (release (expand-file-name "release" dir))
         (data (expand-file-name "data" dir))
         (pid-file (expand-file-name "pid" dir))
         (err-file (expand-file-name "stderr" dir))
         (command (concat "n=0; printf %s $$ > \"$1\"; "
                          "while [ ! -f \"$2\" ]; do "
                          "[ \"$n\" -lt 60 ] || exit 7; "
                          "n=$((n+1)); sleep 0.05; done; "
                          "if [ \"$4\" = region ]; then cat > \"$3\"; "
                          "else printf ready > \"$3\"; fi; printf err >&2"))
         (args (list nil (list 0 err-file) nil "-c" command
                     "child" pid-file release data (if region "region" "file")))
         result)
    (unwind-protect
        (let ((coding-system-for-write 'no-conversion))
          (setq result
                (if region
                    (apply #'call-process-region (unibyte-string 0 139 255) nil "/bin/sh" args)
                  (apply #'call-process "/bin/sh" args)))
          (let ((before-release (file-exists-p data))
                (visible (process-list)))
            (write-region "run" nil release nil 'silent)
            (unless (qa-sync-wait
                     (lambda () (let ((attrs (file-attributes pid-file)))
                                  (and attrs (> (file-attribute-size attrs) 0)))))
              (error "Detached process did not start"))
            (let ((pid (with-temp-buffer
                         (insert-file-contents-literally pid-file)
                         (string-to-number (buffer-string)))))
              (list result before-release visible
                    (and (> pid 0) (qa-sync-wait (lambda () (not (process-attributes pid)))))
                    (with-temp-buffer
                      (set-buffer-multibyte nil)
                      (insert-file-contents-literally data)
                      (string-to-list (buffer-string)))
                    (with-temp-buffer
                      (insert-file-contents-literally err-file)
                      (buffer-string))))))
      (delete-directory dir t))))

(qa (qa-sync-detached nil) '(nil nil nil t (114 101 97 100 121) "err"))
(qa (qa-sync-detached t) '(nil nil nil t (0 139 255) "err"))
(qa (call-process "/bin/sh" nil nil nil "-c" "exit 37") 37)
(qa (call-process-region "text" nil "/bin/sh" nil nil nil "-c" "exit 38") 38)
(qa (string-match-p "\\`Terminated\\(?:: 15\\)?\\'"
                    (call-process "/bin/sh" nil nil nil "-c" "kill -TERM $$"))
    0)
(qa (string-match-p "\\`Killed\\(?:: 9\\)?\\'"
                    (call-process-region "text" nil "/bin/sh" nil nil nil "-c" "kill -KILL $$"))
    0)

(princ (qa--done)) (terpri)
