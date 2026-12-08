;;; -*- lexical-binding: t; -*-
;; Issue #224: file-name handlers own virtual operations and their results.
(defvar qa224-log nil)
(defvar qa224-result)
(defvar qa224-mode)
(defvar qa224-root)
(defvar qa224-source)
(defvar qa224-dest)
(defvar qa224-case)
(defvar qa224-op)
(defvar qa224-ops '(file-exists-p file-readable-p file-writable-p file-modes
				  copy-file rename-file delete-file set-file-modes set-file-times
				  insert-file-contents write-region))
(defun qa224-handler (operation &rest args)
  (push (cons operation args) qa224-log)
  (cond ((eq qa224-mode 'delegate)
         (let ((inhibit-file-name-handlers (cons 'qa224-handler inhibit-file-name-handlers))
               (inhibit-file-name-operation operation))
           (apply operation args)))
        ((eq qa224-mode 'error) (error "handler failure"))
        (t qa224-result)))
(defun qa224-source-handler (operation &rest args)
  (push (cons 'source (cons operation args)) qa224-log) qa224-result)
(defun qa224-dest-handler (operation &rest args)
  (push (cons 'dest (cons operation args)) qa224-log) qa224-result)
(put 'qa224-handler 'operations qa224-ops)
(put 'qa224-source-handler 'operations qa224-ops)
(put 'qa224-dest-handler 'operations qa224-ops)

(let* ((qa224-root (make-temp-file "qa224-handlers-" t))
       (default-directory (file-name-as-directory qa224-root))
       (qa224-source (expand-file-name "qa224:source"))
       (qa224-dest (expand-file-name "qa224:dest"))
       (qa224-mode nil)
       (qa224-result (list 'shared-result))
       (qa224-log nil)
       (file-name-handler-alist '(("qa224:" . qa224-handler))))
  (unwind-protect
      (progn
        (dolist (qa224-result (list nil (list 'shared-result)))
          (dolist (qa224-case
                   (list
                    (list '(file-exists-p "qa224:source") (list 'file-exists-p qa224-source))
                    (list '(file-readable-p "qa224:source") (list 'file-readable-p qa224-source))
                    (list '(file-writable-p "qa224:source") (list 'file-writable-p qa224-source))
                    (list '(file-modes "qa224:source/") (list 'file-modes qa224-source nil))
                    (list '(file-modes "qa224:source" 'flag) (list 'file-modes qa224-source 'flag))
                    (list '(copy-file "qa224:source" "qa224:dest")
                          (list 'copy-file qa224-source qa224-dest nil nil nil nil))
                    (list '(copy-file "qa224:source" "qa224:dir/" 'ok 'time 'uid 'permissions)
                          (list 'copy-file qa224-source (expand-file-name "qa224:dir/qa224:source")
				'ok 'time 'uid 'permissions))
                    (list '(rename-file "qa224:source" "qa224:dest")
                          (list 'rename-file qa224-source qa224-dest nil))
                    (list '(rename-file "qa224:source" "qa224:dir/" 'ok)
                          (list 'rename-file qa224-source (expand-file-name "qa224:dir/qa224:source") 'ok))
                    (list '(delete-file "qa224:source") (list 'delete-file qa224-source nil))
                    (list '(delete-file "qa224:source" 'trash) (list 'delete-file qa224-source 'trash))
                    (list '(set-file-modes "qa224:source" #o600) (list 'set-file-modes qa224-source #o600 nil))
                    (list '(set-file-modes "qa224:source" #o600 'flag) (list 'set-file-modes qa224-source #o600 'flag))
                    (list '(set-file-times "qa224:source" 0) (list 'set-file-times qa224-source 0 nil))
                    (list '(set-file-times "qa224:source" 0 'flag) (list 'set-file-times qa224-source 0 'flag))
                    (list '(insert-file-contents "qa224:source") (list 'insert-file-contents qa224-source nil nil nil nil))
                    (list '(insert-file-contents "qa224:source" t 'bad 'bad t)
                          (list 'insert-file-contents qa224-source t 'bad 'bad t))
                    (list '(insert-file-contents-literally "qa224:source")
                          (list 'insert-file-contents qa224-source nil nil nil nil))
                    (list '(write-region "body" 'ignored "qa224:dest")
                          (list 'write-region "body" 'ignored qa224-dest nil nil qa224-dest nil))
                    (list '(write-region "body" 'ignored "qa224:dest" 'append 'visit 'lock 'excl)
                          (list 'write-region "body" 'ignored qa224-dest 'append 'visit 'lock 'excl))))
            (setq qa224-log nil)
            (with-temp-buffer
              (qa (let ((result (eval (car qa224-case))))
                    (if (and (null qa224-result)
                             (eq (car (cadr qa224-case)) 'insert-file-contents))
			(equal result (list qa224-source 0))
                      (eq result qa224-result))) t)
              (qa (nreverse qa224-log) (list (cadr qa224-case))))))

        ;; Bad mode/time and read-only buffers reject before dispatch.
        (setq qa224-log nil)
        (qa-err-data (set-file-modes "qa224:source" 'bad) 'wrong-type-argument '(fixnump bad))
        (qa-err-data (set-file-times "qa224:source" 'bad) 'error '("Invalid time specification"))
        (with-temp-buffer
          (let ((buffer-read-only t))
            (qa-err (insert-file-contents "qa224:source") 'buffer-read-only)))
        (with-temp-buffer
          (qa-err-data (write-region 'bad nil "qa224:dest") 'wrong-type-argument '(integer-or-marker-p bad)))
        (qa qa224-log nil)

        ;; Source wins; destination-only handlers run before opening input.
        (let ((file-name-handler-alist '(("qa224:dest" . qa224-dest-handler)
                                         ("qa224:source" . qa224-source-handler))))
          (dolist (qa224-op '(copy-file rename-file))
            (setq qa224-log nil)
            (qa (eq (funcall qa224-op qa224-source qa224-dest) qa224-result) t)
            (qa (caar qa224-log) 'source)
            (setq qa224-log nil)
            (qa (eq (funcall qa224-op "missing-local-source" qa224-dest) qa224-result) t)
            (qa (caar qa224-log) 'dest)))

        ;; A rejected handler operation must use the physical fallback.
        (put 'qa224-handler 'operations '(copy-file))
        (setq qa224-log nil)
        (qa (file-exists-p qa224-source) nil)
        (qa qa224-log nil)
        (put 'qa224-handler 'operations qa224-ops)
        (let ((inhibit-file-name-handlers '(qa224-handler))
              (inhibit-file-name-operation 'file-exists-p))
          (qa (file-exists-p qa224-source) nil)
          (qa (eq (file-readable-p qa224-source) qa224-result) t))
        (let ((qa224-mode 'error))
          (qa-err-data (copy-file qa224-source qa224-dest) 'error '("handler failure")))
        (let ((file-name-handler-alist nil))
          (qa (file-exists-p qa224-source) nil)
          (qa (file-exists-p qa224-dest) nil)))
    (let ((file-name-handler-alist nil)) (delete-directory qa224-root t))))

;; Every operation can delegate to the real primitive without recursion.
(dolist (qa224-op qa224-ops)
  (let* ((qa224-root (make-temp-file "qa224-delegate-" t))
         (qa224-source (expand-file-name "qa224:source" qa224-root))
         (qa224-dest (expand-file-name "qa224:dest" qa224-root))
         (qa224-log nil)
         (qa224-mode 'delegate))
    (unwind-protect
        (progn
          (with-temp-file qa224-source (insert "abc"))
          (set-file-modes qa224-source #o600)
          (put 'qa224-handler 'operations (list qa224-op))
          (let ((file-name-handler-alist '(("qa224:" . qa224-handler))))
            (with-temp-buffer
              (qa (pcase qa224-op
                    ('copy-file (copy-file qa224-source qa224-dest))
                    ('rename-file (rename-file qa224-source qa224-dest))
                    ('delete-file (delete-file qa224-source))
                    ('set-file-modes (set-file-modes qa224-source #o640))
                    ('set-file-times (set-file-times qa224-source 0))
                    ('insert-file-contents (list (insert-file-contents qa224-source) (buffer-string)))
                    ('write-region (write-region "body" nil qa224-dest nil 'quiet))
                    (_ (funcall qa224-op qa224-source)))
                  (pcase qa224-op
                    ((or 'file-exists-p 'file-readable-p 'file-writable-p 'set-file-times) t)
                    ('file-modes #o600)
                    ('insert-file-contents (list (list qa224-source 3) "abc"))
                    (_ nil)))
              (qa (mapcar #'car qa224-log) (list qa224-op))))
          (let ((file-name-handler-alist nil))
            (when (memq qa224-op '(copy-file rename-file write-region))
              (qa (with-temp-buffer (insert-file-contents-literally qa224-dest) (buffer-string))
                  (if (eq qa224-op 'write-region) "body" "abc")))
            (when (memq qa224-op '(rename-file delete-file))
              (qa (file-exists-p qa224-source) nil))))
      (put 'qa224-handler 'operations qa224-ops)
      (let ((file-name-handler-alist nil)) (delete-directory qa224-root t)))))

(defvar qa224-prompts nil)
(let* ((qa224-root (make-temp-file "qa224-write-existing-" t))
       (qa224-source (expand-file-name "qa224:source" qa224-root))
       (qa224-dest (expand-file-name "qa224:dir" qa224-root))
       (saved (symbol-function 'y-or-n-p))
       (qa224-log nil) (qa224-prompts nil) (qa224-mode nil)
       (qa224-result (list 'shared)))
  (unwind-protect
      (progn
        (with-temp-file qa224-source (insert "original"))
        (make-directory qa224-dest)
        (fset 'y-or-n-p (lambda (prompt) (push prompt qa224-prompts) nil))
        (let ((file-name-handler-alist '(("qa224:" . qa224-handler))))
          (qa-err-data (write-region "body" nil qa224-source nil nil nil t)
                       'file-already-exists (list "File already exists" qa224-source))
          (qa qa224-log nil)
          (qa qa224-prompts (list (format "File %s already exists; overwrite anyway? " qa224-source)))
          (qa-err-data (write-region "body" nil qa224-dest nil nil nil t)
                       'file-error (list "File is a directory" qa224-dest))
          (qa (eq (write-region "body" nil qa224-source nil nil nil 'excl) qa224-result) t))
        (qa (with-temp-buffer (insert-file-contents-literally qa224-source) (buffer-string)) "original"))
    (fset 'y-or-n-p saved)
    (delete-directory qa224-root t)))

(defvar qa224-original)
(defun qa224-identity-handler (op &rest args)
  (let ((file (if (eq op 'write-region) (nth 2 args) (car args))))
    (list (eq file qa224-original) (text-properties-at 0 file))))
(put 'qa224-identity-handler 'operations qa224-ops)
(let* ((qa224-root (make-temp-file "qa224-identity-" t))
       (qa224-original (propertize (expand-file-name "qa224:identity" qa224-root) 'face 'bold))
       (file-name-handler-alist '(("qa224:" . qa224-identity-handler))))
  (unwind-protect
      (dolist (qa224-op qa224-ops)
        (with-temp-buffer
          (qa (cond ((memq qa224-op '(copy-file rename-file))
                     (funcall qa224-op qa224-original (expand-file-name "qa224:dest" qa224-root)))
                    ((eq qa224-op 'set-file-modes) (funcall qa224-op qa224-original #o600))
                    ((eq qa224-op 'set-file-times) (funcall qa224-op qa224-original 0))
                    ((eq qa224-op 'write-region) (funcall qa224-op "body" nil qa224-original))
                    (t (funcall qa224-op qa224-original)))
              '(t (face bold)))))
    (let ((file-name-handler-alist nil)) (delete-directory qa224-root t))))

(require 'cl-lib)

(qa
 (let* ((root (make-temp-file "qa-trash-route-" t))
        (default-directory (file-name-as-directory root))
        (file (expand-file-name "file"))
        (dir (expand-file-name "dir"))
        (nested (expand-file-name "inside" dir))
        (empty (expand-file-name "empty"))
        (permanent (expand-file-name "permanent"))
        calls)
   (unwind-protect
       (progn
         (make-directory dir)
         (make-directory empty)
         (write-region "file" nil file nil 'quiet)
         (write-region "contents" nil nested nil 'quiet)
         (write-region "temporary" nil permanent nil 'quiet)
         (let ((delete-by-moving-to-trash t))
           (cl-letf (((symbol-function 'move-file-to-trash)
                      (lambda (path) (push path calls) 'trashed)))
             (let ((results (list (delete-file "file" t)
                                  (condition-case err (delete-directory dir nil t)
                                    (error err))
                                  (delete-directory "dir/" t t)
                                  (delete-directory empty nil t)
                                  (delete-file permanent nil))))
               (list results
                     (equal (nreverse calls) (list file dir empty))
                     (file-exists-p file)
                     (file-exists-p nested)
                     (file-exists-p permanent))))))
     (delete-directory root t)))
 '((trashed (error "Directory is not empty, not moving to trash") trashed trashed nil)
   t t t nil))

(qa
 (let ((file (make-temp-file "qa-trash-failure-")))
   (unwind-protect
       (let ((delete-by-moving-to-trash t))
         (cl-letf (((symbol-function 'move-file-to-trash)
                    (lambda (_) (signal 'file-error '("Trash unavailable")))))
           (list (condition-case err (delete-file file t)
                   (file-error err))
                 (file-exists-p file))))
     (delete-file file)))
 '((file-error "Trash unavailable") t))

(qa
 (let ((missing (make-temp-name
                 (expand-file-name "qa-missing-trash-" temporary-file-directory))))
   (condition-case err (system-move-file-to-trash missing)
     (file-missing (list (car err) (equal (car (last err)) missing)))))
 '(file-missing t))

(qa-err-data (system-move-file-to-trash "qa-trash\0invalid")
             'wrong-type-argument '(filenamep "qa-trash\0invalid"))

(defvar qa224-trash-kind nil)
(defun qa224-trash-handler (operation &rest args)
  (pcase operation
    ('file-directory-p (memq qa224-trash-kind '(directory symlink)))
    ('file-symlink-p (and (eq qa224-trash-kind 'symlink) "target"))
    (_ (cons operation args))))
(put 'qa224-trash-handler 'operations
     '(file-directory-p file-symlink-p delete-directory delete-file))

(when (eq system-type 'darwin)
  (let ((file-name-handler-alist '(("qa224-trash:" . qa224-trash-handler))))
    (dolist (qa224-trash-kind '(file directory symlink))
      (qa (system-move-file-to-trash "qa224-trash:item/")
          (if (eq qa224-trash-kind 'directory)
              (list 'delete-directory (expand-file-name "qa224-trash:item"))
            (list 'delete-file (expand-file-name "qa224-trash:item/")))))))

(qa
 (let* ((root (make-temp-file "qa-confirm-overwrite-" t))
        (default-directory (file-name-as-directory root))
        (destination (expand-file-name "destination")))
   (unwind-protect
       (mapcar
        (lambda (operation)
          (mapcar
           (lambda (answer)
             (write-region "source" nil "source" nil 'quiet)
             (write-region "old" nil destination nil 'quiet)
             (let (prompt)
               (let ((result
                      (cl-letf (((symbol-function 'yes-or-no-p)
                                 (lambda (text) (setq prompt text) answer)))
                        (condition-case err
                            (funcall (car operation) "source" destination 1)
                          (file-already-exists (car err))))))
                 (prog1
                     (list result
                           (equal prompt (format "File %s already exists; %s anyway? "
                                                 destination (cdr operation)))
                           (with-temp-buffer
                             (insert-file-contents destination)
                             (buffer-string)))
                   (delete-file destination)))))
           '(nil t)))
        '((copy-file . "copy to it")
          (rename-file . "rename to it")
          (add-name-to-file . "make it a new name")
          (make-symbolic-link . "make it a link")))
     (delete-directory root t)))
 '(((file-already-exists t "old") (nil t "source"))
   ((file-already-exists t "old") (nil t "source"))
   ((file-already-exists t "old") (nil t "source"))
   ((file-already-exists t "old") (nil t "source"))))

(when (eq system-type 'darwin)
  (qa
   (let* ((root (make-temp-file "qa-file-acl-" t))
          (default-directory (file-name-as-directory root)))
     (unwind-protect
         (progn
           (write-region "source" nil "source" nil 'quiet)
           (write-region "destination" nil "destination" nil 'quiet)
           (unless (zerop (call-process "/bin/chmod" nil nil nil "+a"
                                        (format "user:%s allow readattr" (user-login-name))
                                        (expand-file-name "source")))
             (error "Could not assign the test ACL"))
           (let* ((acl (file-acl "source"))
                  (copied (set-file-acl "destination" acl)))
             (list (and (stringp acl) (string-match-p "readattr" acl) t)
                   copied
                   (equal (file-acl "destination") acl)
                   (set-file-acl "destination" "invalid ACL")
                   (equal (file-acl "destination") acl)
                   (file-acl "missing")
                   (set-file-acl "missing" acl))))
       (delete-directory root t)))
   '(t t t nil t nil nil)))

(defun qa-acl-handler (operation &rest args) (cons operation args))
(put 'qa-acl-handler 'operations '(file-acl set-file-acl))
(qa
 (let* ((name (expand-file-name "qa-acl:remote"))
        (file-name-handler-alist '(("qa-acl:" . qa-acl-handler))))
   (list (file-acl name) (set-file-acl name "ACL text")))
 (let ((name (expand-file-name "qa-acl:remote")))
   (list (list 'file-acl name) (list 'set-file-acl name "ACL text"))))

(defun qa-directory-handler (operation &rest args) (cons operation args))
(put 'qa-directory-handler 'operations
     '(directory-files directory-files-and-attributes
       file-name-completion file-name-all-completions))

(qa-lex
 (let ((file-name-handler-alist '(("/qa-virtual-directory" . qa-directory-handler)))
       (default-directory "/qa-virtual-directory/"))
   (list (directory-files ".")
         (directory-files "/qa-virtual-directory/" nil "[" nil -1)
         (directory-files-and-attributes ".")
         (directory-files-and-attributes "." t 9 nil 'integer -1)
         (file-name-completion 9 ".")
         (file-name-all-completions 9 ".")))
 '((directory-files "/qa-virtual-directory" nil nil nil nil)
   (directory-files "/qa-virtual-directory/" nil "[" nil -1)
   (directory-files-and-attributes "/qa-virtual-directory" nil nil nil nil nil)
   (directory-files-and-attributes "/qa-virtual-directory" t 9 nil integer -1)
   (file-name-completion 9 "/qa-virtual-directory" nil)
   (file-name-all-completions 9 "/qa-virtual-directory")))

(qa-lex
 (let* ((root (make-temp-file "qa-directory-errors-" t))
        (missing (expand-file-name "missing" root)))
   (unwind-protect
       (list (condition-case err (directory-files (concat missing "/") nil "[" nil 0)
               (file-missing (list (car err) (equal (nth 3 err) missing))))
             (condition-case err (directory-files root nil 9 nil -1)
               (wrong-type-argument err))
             (condition-case err (directory-files root nil "[" nil 0)
               (invalid-regexp (car err))))
     (delete-directory root t)))
 '((file-missing t) (wrong-type-argument wholenump -1) invalid-regexp))

(defun qa-completion-prefix-handler (operation &rest args)
  (cons 'prefix (cons operation args)))
(put 'qa-completion-prefix-handler 'operations
     '(file-name-completion file-name-all-completions))

(qa-lex
 (let ((file-name-handler-alist '(("qa-prefix:" . qa-completion-prefix-handler)
                                ("/qa-virtual-directory" . qa-directory-handler)))
       (default-directory "/"))
   (list (file-name-completion "qa-prefix:file" "local")
         (file-name-all-completions "qa-prefix:file" "local")
         (file-name-completion "qa-prefix:file" "/qa-virtual-directory" 'file-exists-p)
         (file-name-all-completions "qa-prefix:file" "/qa-virtual-directory")))
 '((prefix file-name-completion "qa-prefix:file" "/local" nil)
   (prefix file-name-all-completions "qa-prefix:file" "/local")
   (file-name-completion "qa-prefix:file" "/qa-virtual-directory" file-exists-p)
   (file-name-all-completions "qa-prefix:file" "/qa-virtual-directory")))

(defun qa-directory-expand-handler (_operation path _default-directory)
  (concat "/qa-virtual-directory/" path))
(put 'qa-directory-expand-handler 'operations '(expand-file-name))
(put 'qa-directory-handler 'operations
     (cons 'file-attributes (get 'qa-directory-handler 'operations)))

(qa-lex
 (let ((file-name-handler-alist '(("^qa-expand:" . qa-directory-expand-handler)
                                ("^/qa-virtual-directory/" . qa-directory-handler)))
       (default-directory "/"))
   (list (directory-files "qa-expand:dir")
         (directory-files-and-attributes "qa-expand:dir")
         (file-name-completion "prefix" "qa-expand:dir")
         (file-name-all-completions "prefix" "qa-expand:dir")
         (file-attributes "qa-expand:file" 'integer)))
 '((directory-files "/qa-virtual-directory/qa-expand:dir" nil nil nil nil)
   (directory-files-and-attributes "/qa-virtual-directory/qa-expand:dir" nil nil nil nil nil)
   (file-name-completion "prefix" "/qa-virtual-directory/qa-expand:dir" nil)
   (file-name-all-completions "prefix" "/qa-virtual-directory/qa-expand:dir")
   (file-attributes "/qa-virtual-directory/qa-expand:file" integer)))

(defun qa-mutation-expand-handler (_operation path directory)
  (cond ((equal directory "qa-mutation:dir/") "/qa-mutation-target/dir/source")
        ((equal path "qa-mutation:dir") "/qa-mutation-target/dir/")
        (t "/qa-mutation-target/source")))
(put 'qa-mutation-expand-handler 'operations '(expand-file-name))
(defun qa-mutation-handler (operation &rest args) (cons operation args))
(put 'qa-mutation-handler 'operations
     '(copy-file rename-file add-name-to-file make-symbolic-link))

(qa-lex
 (let ((file-name-handler-alist
        '(("^qa-mutation:" . qa-mutation-expand-handler)
          ("^/qa-mutation-target/" . qa-mutation-handler))))
   (list (copy-file "qa-mutation:source" "qa-mutation:dir" t t nil t)
         (rename-file "qa-mutation:source" "qa-mutation:dir")
         (add-name-to-file "qa-mutation:source" "qa-mutation:dir")
         (make-symbolic-link "qa-mutation:source" "qa-mutation:dir")
         (copy-file "qa-mutation:source" "qa-mutation:dir/")))
 '((copy-file "/qa-mutation-target/source" "/qa-mutation-target/dir/" t t nil t)
   (rename-file "/qa-mutation-target/source" "/qa-mutation-target/dir/" nil)
   (add-name-to-file "/qa-mutation-target/source" "/qa-mutation-target/dir/" nil)
   (make-symbolic-link "qa-mutation:source" "/qa-mutation-target/dir/" nil)
   (copy-file "/qa-mutation-target/source" "/qa-mutation-target/dir/source" nil nil nil nil)))

(defun qa-dir-mutation-expand (_operation path _directory)
  (concat "/qa-dir-mutation/" path "/"))
(defun qa-dir-mutation-trim (_operation _path)
  "/qa-dir-mutation/redirected")
(defun qa-dir-mutation-operation (operation &rest args) (cons operation args))
(put 'qa-dir-mutation-expand 'operations '(expand-file-name))
(put 'qa-dir-mutation-trim 'operations '(directory-file-name))
(put 'qa-dir-mutation-operation 'operations '(make-directory delete-directory delete-file))

(qa-lex
 (let ((file-name-handler-alist
        '(("^qa-dir-virtual:" . qa-dir-mutation-expand)
          ("^/qa-dir-mutation/" . qa-dir-mutation-trim)
          ("^/qa-dir-mutation/" . qa-dir-mutation-operation))))
   (list (make-directory "qa-dir-virtual:dir" t)
         (delete-directory "qa-dir-virtual:dir" t t)
         (delete-file "qa-dir-virtual:file" t)))
 '((make-directory "/qa-dir-mutation/qa-dir-virtual:dir/" t)
   (delete-directory "/qa-dir-mutation/redirected" t t)
   (delete-file "/qa-dir-mutation/qa-dir-virtual:file/" t)))

(princ (qa--done)) (terpri)
