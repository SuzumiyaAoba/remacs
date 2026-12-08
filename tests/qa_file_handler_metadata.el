;;; qa_file_handler_metadata.el --- Dispatch metadata file handlers -*- lexical-binding: t; -*-

(defvar qa328-log nil)
(defvar qa328-result '(handled))
(defvar qa328-directory-name nil)
(defun qa328-handler (operation &rest arguments)
  (cond ((eq operation 'expand-file-name)
         (let ((file-name-handler-alist nil)) (apply #'expand-file-name arguments)))
        ((eq operation 'directory-file-name)
         (if qa328-directory-name
             (progn (push (list 'primary operation arguments) qa328-log)
                    qa328-directory-name)
           (let ((file-name-handler-alist nil)) (apply #'directory-file-name arguments))))
        (t (push (list 'primary operation arguments) qa328-log)
           qa328-result)))
(defun qa328-secondary (operation &rest arguments)
  (if (eq operation 'expand-file-name)
      (let ((file-name-handler-alist nil)) (apply #'expand-file-name arguments))
    (push (list 'secondary operation arguments) qa328-log)
    'secondary-result))
(defun qa328-run (operation arguments &optional operations)
  (let ((qa328-log nil)
        (old-operations (get 'qa328-handler 'operations))
        (default-directory "/qa328-virtual/")
        (file-name-handler-alist
         '(("\\`/qa328-virtual/" . qa328-handler)
           ("\\`qa328:" . qa328-handler)
           ("\\`/qa328-secondary/" . qa328-secondary))))
    (unwind-protect
        (progn
          (put 'qa328-handler 'operations operations)
          (list (condition-case error (apply operation arguments) (error (car error)))
                (nreverse qa328-log)))
      (put 'qa328-handler 'operations old-operations))))

;; access-file absolute handler
(qa (qa328-run #'access-file '("/qa328-virtual/file" "check access"))
    '((handled) ((primary access-file ("/qa328-virtual/file" "check access")))))

;; file-equal-p absolute handler
(qa (qa328-run #'file-equal-p '("/qa328-virtual/file" "/qa328-virtual/file"))
    '((handled) ((primary file-equal-p ("/qa328-virtual/file" "/qa328-virtual/file")))))

;; file-newer-than-file-p absolute handler
(qa (qa328-run #'file-newer-than-file-p '("/qa328-virtual/file" "/qa328-virtual/file"))
    '((handled) ((primary file-newer-than-file-p ("/qa328-virtual/file" "/qa328-virtual/file")))))

;; file-directory-p absolute handler
(qa (qa328-run #'file-directory-p '("/qa328-virtual/file"))
    '((handled) ((primary file-directory-p ("/qa328-virtual/file")))))

;; file-regular-p absolute handler
(qa (qa328-run #'file-regular-p '("/qa328-virtual/file"))
    '((handled) ((primary file-regular-p ("/qa328-virtual/file")))))

;; file-executable-p absolute handler
(qa (qa328-run #'file-executable-p '("/qa328-virtual/file"))
    '((handled) ((primary file-executable-p ("/qa328-virtual/file")))))

;; file-attributes absolute handler
(qa (qa328-run #'file-attributes '("/qa328-virtual/file"))
    '((handled) ((primary file-attributes ("/qa328-virtual/file")))))

;; file-symlink-p absolute handler
(qa (qa328-run #'file-symlink-p '("/qa328-virtual/file"))
    '((handled) ((primary file-symlink-p ("/qa328-virtual/file")))))

;; file-local-copy absolute handler
(qa (qa328-run #'file-local-copy '("/qa328-virtual/file"))
    '((handled) ((primary file-local-copy ("/qa328-virtual/file")))))

;; file-exists-p absolute handler
(qa (qa328-run #'file-exists-p '("/qa328-virtual/file"))
    '((handled) ((primary file-exists-p ("/qa328-virtual/file")))))

;; file-modes absolute handler
(qa (qa328-run #'file-modes '("/qa328-virtual/file"))
    '((handled) ((primary file-modes ("/qa328-virtual/file" nil)))))

;; access-file relative handler
(qa (qa328-run #'access-file '("qa328:file" "check access"))
    '((handled) ((primary access-file ("/qa328-virtual/qa328:file" "check access")))))

;; file-equal-p relative handler
(qa (qa328-run #'file-equal-p '("qa328:file" "qa328:other"))
    '((handled) ((primary file-equal-p ("qa328:file" "qa328:other")))))

;; file-newer-than-file-p relative handler
(qa (qa328-run #'file-newer-than-file-p '("qa328:file" "qa328:other"))
    '((handled) ((primary file-newer-than-file-p ("/qa328-virtual/qa328:file" "/qa328-virtual/qa328:other")))))

;; file-directory-p relative handler
(qa (qa328-run #'file-directory-p '("qa328:file"))
    '((handled) ((primary file-directory-p ("/qa328-virtual/qa328:file")))))

;; file-regular-p relative handler
(qa (qa328-run #'file-regular-p '("qa328:file"))
    '((handled) ((primary file-regular-p ("/qa328-virtual/qa328:file")))))

;; file-executable-p relative handler
(qa (qa328-run #'file-executable-p '("qa328:file"))
    '((handled) ((primary file-executable-p ("/qa328-virtual/qa328:file")))))

;; file-attributes relative handler
(qa (qa328-run #'file-attributes '("qa328:file"))
    '((handled) ((primary file-attributes ("/qa328-virtual/qa328:file")))))

;; file-symlink-p relative handler
(qa (qa328-run #'file-symlink-p '("qa328:file"))
    '((handled) ((primary file-symlink-p ("/qa328-virtual/qa328:file")))))

;; file-local-copy relative handler
(qa (qa328-run #'file-local-copy '("qa328:file"))
    '((handled) ((primary file-local-copy ("qa328:file")))))

;; file-directory-p strips directory slash
(qa (qa328-run #'file-directory-p '("/qa328-virtual/dir/"))
    '((handled) ((primary file-directory-p ("/qa328-virtual/dir")))))

;; file-regular-p strips directory slash
(qa (qa328-run #'file-regular-p '("/qa328-virtual/dir/"))
    '((handled) ((primary file-regular-p ("/qa328-virtual/dir")))))

;; file-newer-than-file-p strips directory slash
(qa (qa328-run #'file-newer-than-file-p '("/qa328-virtual/dir/" "/qa328-virtual/dir/"))
    '((handled) ((primary file-newer-than-file-p ("/qa328-virtual/dir" "/qa328-virtual/dir")))))

;; file-attributes optional format nil
(qa (qa328-run #'file-attributes '("/qa328-virtual/file" nil))
    '((handled) ((primary file-attributes ("/qa328-virtual/file")))))

;; file-attributes optional format string
(qa (qa328-run #'file-attributes '("/qa328-virtual/file" string))
    '((handled) ((primary file-attributes ("/qa328-virtual/file" string)))))

;; file-attributes optional format integer
(qa (qa328-run #'file-attributes '("/qa328-virtual/file" integer))
    '((handled) ((primary file-attributes ("/qa328-virtual/file" integer)))))

;; file-equal-p operand handler precedence
(qa (qa328-run #'file-equal-p '("/qa328-virtual/file" "/qa328-secondary/file"))
    '((handled) ((primary file-equal-p ("/qa328-virtual/file" "/qa328-secondary/file")))))

;; file-equal-p operand handler precedence
(qa (qa328-run #'file-equal-p '("/qa328-secondary/file" "/qa328-virtual/file"))
    '(secondary-result ((secondary file-equal-p ("/qa328-secondary/file" "/qa328-virtual/file")))))

;; file-equal-p operand handler precedence
(qa (qa328-run #'file-equal-p '("/qa328-physical-file" "/qa328-secondary/file"))
    '(secondary-result ((secondary file-equal-p ("/qa328-physical-file" "/qa328-secondary/file")))))

;; file-newer-than-file-p operand handler precedence
(qa (qa328-run #'file-newer-than-file-p '("/qa328-virtual/file" "/qa328-secondary/file"))
    '((handled) ((primary file-newer-than-file-p ("/qa328-virtual/file" "/qa328-secondary/file")))))

;; file-newer-than-file-p operand handler precedence
(qa (qa328-run #'file-newer-than-file-p '("/qa328-secondary/file" "/qa328-virtual/file"))
    '(secondary-result ((secondary file-newer-than-file-p ("/qa328-secondary/file" "/qa328-virtual/file")))))

;; file-newer-than-file-p operand handler precedence
(qa (qa328-run #'file-newer-than-file-p '("/qa328-physical-file" "/qa328-secondary/file"))
    '(secondary-result ((secondary file-newer-than-file-p ("/qa328-physical-file" "/qa328-secondary/file")))))

;; access-file validation order
(qa (qa328-run #'access-file '(42 "check"))
    '(wrong-type-argument nil))

;; access-file validation order
(qa (qa328-run #'access-file '("/qa328-virtual/file" 42))
    '(wrong-type-argument nil))

;; file-attributes validation order
(qa (qa328-run #'file-attributes '(42))
    '(nil nil))

;; file-equal-p validation order
(qa (qa328-run #'file-equal-p '("/qa328-virtual/file" 42))
    '((handled) ((primary file-equal-p ("/qa328-virtual/file" 42)))))

;; file-newer-than-file-p validation order
(qa (qa328-run #'file-newer-than-file-p '("/qa328-virtual/file" 42))
    '(wrong-type-argument nil))

;; handler operations property file-directory-p
(qa (qa328-run #'file-directory-p '("/qa328-virtual/file") '(file-directory-p))
    '((handled) ((primary file-directory-p ("/qa328-virtual/file")))))

;; handler operations property file-attributes
(qa (qa328-run #'file-directory-p '("/qa328-virtual/file") '(file-attributes))
    '(nil nil))

;; arbitrary handler return identity
(qa (let ((qa328-result (vector 'answer))) (mapcar (lambda (entry) (eq (car (apply #'qa328-run entry)) qa328-result)) '((access-file ("/qa328-virtual/file" "check access")) (file-equal-p ("/qa328-virtual/file" "/qa328-virtual/file")) (file-newer-than-file-p ("/qa328-virtual/file" "/qa328-virtual/file")) (file-directory-p ("/qa328-virtual/file")) (file-regular-p ("/qa328-virtual/file")) (file-executable-p ("/qa328-virtual/file")) (file-attributes ("/qa328-virtual/file")) (file-symlink-p ("/qa328-virtual/file")) (file-local-copy ("/qa328-virtual/file")))))
    '(t t t t t t t t t))

;; file-directory-p redirected directory handler
(qa (let ((qa328-directory-name "/qa328-secondary/redirected")) (qa328-run #'file-directory-p '("/qa328-virtual/dir/")))
    '(secondary-result ((primary directory-file-name ("/qa328-virtual/dir/")) (secondary file-directory-p ("/qa328-secondary/redirected")))))

;; file-directory-p invalid directory handler result
(qa (let ((qa328-directory-name 'invalid)) (qa328-run #'file-directory-p '("/qa328-virtual/dir/")))
    '(error ((primary directory-file-name ("/qa328-virtual/dir/")))))

;; file-regular-p redirected directory handler
(qa (let ((qa328-directory-name "/qa328-secondary/redirected")) (qa328-run #'file-regular-p '("/qa328-virtual/dir/")))
    '(secondary-result ((primary directory-file-name ("/qa328-virtual/dir/")) (secondary file-regular-p ("/qa328-secondary/redirected")))))

;; file-regular-p invalid directory handler result
(qa (let ((qa328-directory-name 'invalid)) (qa328-run #'file-regular-p '("/qa328-virtual/dir/")))
    '(error ((primary directory-file-name ("/qa328-virtual/dir/")))))

;; file-newer-than-file-p redirected directory handler
(qa (let ((qa328-directory-name "/qa328-secondary/redirected")) (qa328-run #'file-newer-than-file-p '("/qa328-virtual/dir/" "/qa328-virtual/dir/")))
    '(secondary-result ((primary directory-file-name ("/qa328-virtual/dir/")) (primary directory-file-name ("/qa328-virtual/dir/")) (secondary file-newer-than-file-p ("/qa328-secondary/redirected" "/qa328-secondary/redirected")))))

;; file-newer-than-file-p invalid directory handler result
(qa (let ((qa328-directory-name 'invalid)) (qa328-run #'file-newer-than-file-p '("/qa328-virtual/dir/" "/qa328-virtual/dir/")))
    '(error ((primary directory-file-name ("/qa328-virtual/dir/")))))

(defun qa-metadata-expand-handler (_operation path _directory)
  (concat "/qa328-redirected/" (substring path (length "qa328-expand:"))))
(put 'qa-metadata-expand-handler 'operations '(expand-file-name))
(defun qa-metadata-redirect-handler (operation &rest args) (cons operation args))
(put 'qa-metadata-redirect-handler 'operations
     '(file-exists-p file-readable-p file-writable-p file-directory-p
       file-accessible-directory-p file-regular-p file-executable-p file-symlink-p
       file-modes file-acl file-newer-than-file-p))

(qa-lex
 (let ((file-name-handler-alist '(("^qa328-expand:" . qa-metadata-expand-handler)
                                ("^/qa328-redirected/" . qa-metadata-redirect-handler)))
       (default-directory "/"))
   (append (mapcar (lambda (operation) (funcall operation "qa328-expand:dir/"))
                   '(file-exists-p file-readable-p file-writable-p file-directory-p
                     file-accessible-directory-p file-regular-p file-executable-p
                     file-symlink-p file-modes file-acl))
           (list (file-newer-than-file-p "qa328-expand:dir/" "qa328-expand:older"))))
 '((file-exists-p "/qa328-redirected/dir/")
   (file-readable-p "/qa328-redirected/dir/")
   (file-writable-p "/qa328-redirected/dir/")
   (file-directory-p "/qa328-redirected/dir")
   (file-accessible-directory-p "/qa328-redirected/dir/")
   (file-regular-p "/qa328-redirected/dir")
   (file-executable-p "/qa328-redirected/dir/")
   (file-symlink-p "/qa328-redirected/dir/")
   (file-modes "/qa328-redirected/dir" nil)
   (file-acl "/qa328-redirected/dir")
   (file-newer-than-file-p "/qa328-redirected/dir" "/qa328-redirected/older")))

(defvar qa-meta-update-log nil)
(defun qa-meta-update-expand (_operation path directory)
  (push (list path directory) qa-meta-update-log)
  "/qa-meta-updated/file/")
(defun qa-meta-update-handler (operation &rest args) (cons operation args))
(put 'qa-meta-update-expand 'operations '(expand-file-name))
(put 'qa-meta-update-handler 'operations '(set-file-modes set-file-times access-file))

(qa-lex
 (let ((file-name-handler-alist
        '(("^qa-meta-update:" . qa-meta-update-expand)
          ("^/qa-meta-updated/" . qa-meta-update-handler)))
       (default-directory "/")
       (qa-meta-update-log nil))
   (list (set-file-times "qa-meta-update:file" 0 t)
         (set-file-modes "qa-meta-update:file" #o600 t)
         (access-file "qa-meta-update:file" "read")
         (nreverse qa-meta-update-log)))
 '((set-file-times "/qa-meta-updated/file/" 0 t)
   (set-file-modes "/qa-meta-updated/file/" 384 t)
   (access-file "/qa-meta-updated/file/" "read")
   (("qa-meta-update:file" "/") ("qa-meta-update:file" "/") ("qa-meta-update:file" nil))))

(when (and (eq system-type 'darwin) (file-executable-p "/usr/bin/mkfifo"))
  (qa-lex
   (let* ((root (make-temp-file "qa-access-fifo-" t))
          (default-directory (file-name-as-directory root)))
     (unwind-protect
         (progn
           (unless (zerop (call-process "/usr/bin/mkfifo" nil nil nil "pipe"))
             (error "Could not create the test FIFO"))
           (list (access-file "pipe" "check")
                 (unless (zerop (user-uid))
                   (set-file-modes "pipe" 0)
                   (condition-case err (access-file "pipe" "check")
                     (file-error err)))))
       (delete-directory root t)))
   (list nil (unless (zerop (user-uid))
               '(permission-denied "check" "Permission denied" "pipe")))))

(defvar qa-file-equal-attributes-log nil)
(defun qa-file-equal-attributes (_operation file &rest _args)
  (push file qa-file-equal-attributes-log)
  (unless (string-suffix-p "/missing" file)
    (list nil 1 501 20 nil nil nil 2 "-rw-r--r--" t
          (if (string-suffix-p "/other" file) 124 123)
          9)))
(put 'qa-file-equal-attributes 'operations '(file-attributes))

(qa-lex
 (let ((file-name-handler-alist '(("^/qa-file-equal/" . qa-file-equal-attributes)))
       (qa-file-equal-attributes-log nil))
   (list (file-equal-p "/qa-file-equal/first" "/qa-file-equal/alias")
         (file-equal-p "/qa-file-equal/first" "/qa-file-equal/other")
         (file-equal-p "/qa-file-equal/missing" "/qa-file-equal/alias")
         (nreverse qa-file-equal-attributes-log)))
 '(t nil nil
     ("/qa-file-equal/first" "/qa-file-equal/alias"
      "/qa-file-equal/first" "/qa-file-equal/other" "/qa-file-equal/missing")))

(defun qa-visited-modtime-handler (operation argument)
  (list operation (if (bufferp argument) 'buffer argument)))
(put 'qa-visited-modtime-handler 'operations
     '(verify-visited-file-modtime set-visited-file-modtime))

(qa
 (with-temp-buffer
   (setq buffer-file-name "/qa-virtual-mtime/visited")
   (let ((file-name-handler-alist
          '(("^/qa-virtual-mtime/" . qa-visited-modtime-handler))))
     (list (verify-visited-file-modtime)
           (set-visited-file-modtime '(0 1000))
           (verify-visited-file-modtime)
           (verify-visited-file-modtime (current-buffer))
           (set-visited-file-modtime))))
 '(t nil (verify-visited-file-modtime nil)
         (verify-visited-file-modtime buffer) (set-visited-file-modtime nil)))

(qa
 (with-temp-buffer
   (setq default-directory "/qa-virtual-mtime/" buffer-file-name "relative")
   (let ((file-name-handler-alist
          '(("^/qa-virtual-mtime/" . qa-visited-modtime-handler))))
     (set-visited-file-modtime)))
 '(set-visited-file-modtime nil))

(defvar qa-virtual-lock-events nil)
(defun qa-virtual-lock-handler (operation filename)
  (push (list operation filename) qa-virtual-lock-events)
  'handled)
(put 'qa-virtual-lock-handler 'operations '(file-locked-p lock-file unlock-file))

(qa
 (let ((file-name-handler-alist '(("^qa-virtual-lock:" . qa-virtual-lock-handler)))
       (create-lockfiles nil)
       (qa-virtual-lock-events nil)
       (name "qa-virtual-lock:item")
       (file (make-temp-file "qa-lock-destination-")))
   (unwind-protect
       (list (file-locked-p name)
             (lock-file name)
             (unlock-file name)
             (write-region "payload" nil file nil 'silent name)
             (nreverse qa-virtual-lock-events))
     (delete-file file)))
 '(handled handled nil nil
   ((file-locked-p "qa-virtual-lock:item")
    (lock-file "qa-virtual-lock:item")
    (unlock-file "qa-virtual-lock:item")
    (lock-file "qa-virtual-lock:item")
    (unlock-file "qa-virtual-lock:item"))))

(qa
 (let ((qa328-directory-name 'handled))
   (mapcar (lambda (operation) (car (qa328-run operation '("qa328:item"))))
           '(file-name-nondirectory file-name-as-directory directory-file-name)))
 '(error error error))

(qa
 (let ((qa328-result "handled/")
       (qa328-directory-name "handled/"))
   (mapcar (lambda (operation) (car (qa328-run operation '("qa328:item"))))
           '(file-name-nondirectory file-name-as-directory directory-file-name)))
 '("handled/" "handled/" "handled/"))

(qa
 (let* ((root (file-truename (make-temp-file "qa-lock-transform-" t)))
        (file (expand-file-name "input.txt" root))
        (lock (expand-file-name ".#locked-input.txt" root))
        (ordinary-lock (expand-file-name ".#input.txt" root))
        (create-lockfiles t)
        (lock-file-name-transforms
         (list (list (regexp-quote file) (expand-file-name "locked-input.txt" root) nil)))
        buffer)
   (unwind-protect
       (progn
         (write-region "payload" nil file nil 'silent)
         (lock-file file)
         (let ((explicit (list (and (file-symlink-p lock) t)
                               (file-symlink-p ordinary-lock)
                               (file-locked-p file))))
           (unlock-file file)
           (let ((released (file-symlink-p lock)))
             (setq buffer (find-file-noselect file))
             (with-current-buffer buffer
               (insert "edit")
               (let ((editing (list (and (file-symlink-p lock) t)
                                    (file-symlink-p ordinary-lock)
                                    (file-locked-p file))))
                 (set-buffer-modified-p nil)
                 (let ((released-after-edit (file-symlink-p lock)))
                   (add-text-properties (point-min) (point-max) '(read-only t))
                   (set-buffer-modified-p nil)
                   (goto-char (1+ (point-min)))
                   (list explicit released editing released-after-edit
                         (condition-case error (insert "rejected") (error (car error)))
                         (file-locked-p file))))))))
     (when (buffer-live-p buffer) (kill-buffer buffer))
     (delete-directory root t)))
 '((t nil t) nil (t nil t) nil text-read-only nil))

(princ (qa--done))
