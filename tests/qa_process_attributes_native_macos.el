;;; -*- lexical-binding: nil; -*-
;; macOS process-attributes works without spawning external ps (#607).
(when (eq system-type 'darwin)
  (qa
   (let ((attrs (process-attributes (emacs-pid))))
     (list (consp (car attrs))
           (stringp (cdr (assq 'args attrs)))
           (stringp (cdr (assq 'comm attrs)))
           (integerp (cdr (assq 'euid attrs)))
           (integerp (cdr (assq 'egid attrs)))
           (integerp (cdr (assq 'rss attrs)))
           (integerp (cdr (assq 'vsize attrs)))))
   '(t t t t t t t))
  (qa (process-attributes 99999999) nil))
(when (eq system-type 'darwin)
  (qa-lex
   (with-temp-buffer
     (let* ((argument "日本é")
            (octets (encode-coding-string argument 'utf-8-unix))
            (coding-system-for-write 'utf-8-unix)
            (child (make-process :name "qa-attrs-locale" :buffer (current-buffer)
                                       :connection-type 'pipe :sentinel #'ignore
                                       :command (list "/bin/sh" "-c" "printf ready; read line" argument))))
       (unwind-protect
           (progn
             (let ((deadline (+ (float-time) 3)))
               (while (and (zerop (buffer-size)) (< (float-time) deadline))
                 (accept-process-output child 0.01)))
             (mapcar (lambda (coding)
                       (let* ((locale-coding-system coding)
                              (args (alist-get 'args (process-attributes (process-id child))))
                              (argument (substring args (- (length args)
                                                           (if (eq coding 'utf-8-unix)
                                                               3
                                                             (length octets))))))
                         (list (multibyte-string-p args) (string-to-list argument))))
                     '(utf-8-unix iso-latin-1-unix no-conversion)))
         (delete-process child))))
   '((t (26085 26412 233))
     (t (230 151 165 230 156 172 195 169))
     (nil (230 151 165 230 156 172 195 169)))))
(when (eq system-type 'darwin)
  (let* ((current-time-list nil)
         (attributes (process-attributes (emacs-pid))))
    (qa (mapcar (lambda (key) (cdr (alist-get key attributes)))
                '(start etime time utime stime))
        '(1000000 1000000 1000000000 1000000000 1000000000))
    (qa (= (car (alist-get 'time attributes))
           (+ (car (alist-get 'utime attributes))
              (car (alist-get 'stime attributes))))
        t)))
(when (and (eq system-type 'darwin)
           (with-temp-buffer
             (and (zerop (call-process "/usr/bin/getconf" nil t nil "ARG_MAX"))
                  (> (string-to-number (buffer-string)) 450000))))
  (qa-lex
   (with-temp-buffer
     (let* ((large (make-string 48000 ?x))
            (program (append '("/bin/sh" "-c" "printf ready; read line" "label")
                             (make-list 8 large)
                             '("end-of-arguments")))
            (child (make-process :name "qa-large-process-attributes"
                                       :buffer (current-buffer)
                                       :connection-type 'pipe :sentinel #'ignore
                                       :command program)))
       (unwind-protect
           (progn
             (let ((deadline (+ (float-time) 3)))
               (while (and (zerop (buffer-size)) (< (float-time) deadline))
                 (accept-process-output child 0.01)))
             (equal (alist-get 'args (process-attributes (process-id child)))
                    (mapconcat #'identity program " ")))
         (delete-process child))))
   t))
(princ (qa--done))
