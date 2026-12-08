;;; -*- lexical-binding: nil; -*-
;; file-attributes keeps valid timestamps before the Unix epoch (#494).
(let ((file (make-temp-file "qa-pre-epoch-")))
  (unwind-protect
      (progn
        (set-file-times file (seconds-to-time -315619200))
        (qa (list (nth 4 (file-attributes file))
                  (nth 5 (file-attributes file)))
            '((-4816 2176 0 0) (-4816 2176 0 0))))
    (delete-file file)))
(qa
 (let ((file (make-temp-file "qa-pre-epoch-visit-" nil nil "content"))
       buffer)
   (unwind-protect
       (progn
         (set-file-times file -315619200)
         (setq buffer (find-file-noselect file))
         (with-current-buffer buffer
           (let ((initial (list (time-equal-p (visited-file-modtime) -315619200)
                                (verify-visited-file-modtime buffer))))
             (set-file-times file -315619190)
             (let ((unchanged (verify-visited-file-modtime buffer)))
               (set-visited-file-modtime)
               (append initial
                       (list unchanged
                             (time-equal-p (visited-file-modtime) -315619190)
                             (verify-visited-file-modtime buffer)))))))
     (when (buffer-live-p buffer) (kill-buffer buffer))
     (delete-file file)))
 '(t t nil t t))

(qa
 (with-temp-buffer
   (let ((results
          (mapcar (lambda (ticks)
                    (let ((time (cons ticks 1000000000)))
                      (set-visited-file-modtime time)
                      (time-equal-p (visited-file-modtime) time)))
                  '(-1 -2))))
     (set-visited-file-modtime -1)
     (append results
             (list (visited-file-modtime)
                   (progn (clear-visited-file-modtime) (visited-file-modtime))))))
 '(t t -1 0))

(qa
 (let ((file (make-temp-file "qa-set-time-wide-")))
   (unwind-protect
       (mapcar
        (lambda (time)
          (set-file-times file 1000)
          (list (condition-case err (set-file-times file time)
                  (error (cadr err)))
                (time-equal-p (file-attribute-modification-time (file-attributes file))
                              1000)))
        (list (expt 2 64) (- (expt 2 64)) (expt 2 160)))
     (delete-file file)))
 '(("Specified time is not representable" t)
   ("Specified time is not representable" t)
   ("Specified time is not representable" t)))

(princ (qa--done))
