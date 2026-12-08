;;; qa_temp_text_bytes.el --- Encode temporary initial text -*- lexical-binding: t; -*-

(defun qa327-temp-bytes (internal text coding &optional local-coding)
  (with-temp-buffer
    (when local-coding (setq-local buffer-file-coding-system local-coding))
    (let* ((parent (make-temp-file "qa327-parent-" t))
           (coding-system-for-write coding)
           (prefix (expand-file-name "text-" parent))
           (file nil))
      (unwind-protect
          (progn
            (setq file (if internal
                           (make-temp-file-internal prefix nil "" text)
                         (make-temp-file prefix nil nil text)))
            (with-temp-buffer
              (set-buffer-multibyte nil)
              (insert-file-contents-literally file)
              (string-to-list (buffer-string))))
        (delete-directory parent t)))))

;; unibyte raw bytes internal=nil
(qa (qa327-temp-bytes nil (unibyte-string 0 128 255) nil)
    '(0 128 255))

;; ASCII internal=nil
(qa (qa327-temp-bytes nil "abc" nil)
    '(97 98 99))

;; Unicode internal=nil
(qa (qa327-temp-bytes nil "é日" nil)
    '(195 169 230 151 165))

;; explicit Latin-1 internal=nil
(qa (qa327-temp-bytes nil "é" 'iso-latin-1)
    '(233))

;; DOS newlines internal=nil
(qa (qa327-temp-bytes nil "a\nb" 'utf-8-dos)
    '(97 13 10 98))

;; raw bytes and DOS newlines internal=nil
(qa (qa327-temp-bytes nil (unibyte-string 0 10 255) 'utf-8-dos)
    '(0 13 10 255))

;; multibyte raw bytes internal=nil
(qa (qa327-temp-bytes nil (string-as-multibyte (unibyte-string 128 255)) 'utf-8-unix)
    '(128 255))

;; propertized unibyte bytes internal=nil
(qa (qa327-temp-bytes nil (propertize (unibyte-string 128 255) 'audit 42) nil)
    '(128 255))

;; buffer local coding internal=nil
(qa (qa327-temp-bytes nil "é" nil 'iso-latin-1)
    '(233))

;; unibyte raw bytes internal=t
(qa (qa327-temp-bytes t (unibyte-string 0 128 255) nil)
    '(0 128 255))

;; ASCII internal=t
(qa (qa327-temp-bytes t "abc" nil)
    '(97 98 99))

;; Unicode internal=t
(qa (qa327-temp-bytes t "é日" nil)
    '(195 169 230 151 165))

;; explicit Latin-1 internal=t
(qa (qa327-temp-bytes t "é" 'iso-latin-1)
    '(233))

;; DOS newlines internal=t
(qa (qa327-temp-bytes t "a\nb" 'utf-8-dos)
    '(97 13 10 98))

;; raw bytes and DOS newlines internal=t
(qa (qa327-temp-bytes t (unibyte-string 0 10 255) 'utf-8-dos)
    '(0 13 10 255))

;; multibyte raw bytes internal=t
(qa (qa327-temp-bytes t (string-as-multibyte (unibyte-string 128 255)) 'utf-8-unix)
    '(128 255))

;; propertized unibyte bytes internal=t
(qa (qa327-temp-bytes t (propertize (unibyte-string 128 255) 'audit 42) nil)
    '(128 255))

;; buffer local coding internal=t
(qa (qa327-temp-bytes t "é" nil 'iso-latin-1)
    '(233))

(defun qa327-open-file (internal)
  (with-temp-buffer
    (let* ((parent (make-temp-file "qa327-open-" t))
           (moved (expand-file-name "moved" parent))
           (selected nil)
           (file nil))
      (fset 'qa327-rename-select
            (lambda (_start _end _coding _interactive name)
              (unless selected
                (setq selected t)
                (rename-file name moved))
              'utf-8-unix))
      (unwind-protect
          (let ((select-safe-coding-system-function 'qa327-rename-select))
            (setq file (if internal
                           (make-temp-file-internal (expand-file-name "text-" parent) nil "" "é")
                         (make-temp-file (expand-file-name "text-" parent) nil nil "é")))
            (list selected (file-exists-p file)
                  (with-temp-buffer
                    (set-buffer-multibyte nil)
                    (insert-file-contents-literally moved)
                    (string-to-list (buffer-string)))))
        (fmakunbound 'qa327-rename-select)
        (delete-directory parent t)))))

;; Coding selection may rename the already open temporary file.
(qa (qa327-open-file nil) '(t nil (195 169)))
(qa (qa327-open-file t) '(t nil (195 169)))

(qa-lex
 (let* ((parent (make-temp-file "qa-temp-replaced-name-" t))
        (moved (expand-file-name "moved" parent))
        original
        (previous (symbol-function 'qa327-replace-temp-name)))
   (unwind-protect
       (progn
         (fset 'qa327-replace-temp-name
               (lambda (_start _end _coding _interactive name)
                 (setq original name)
                 (rename-file name moved)
                 (let ((coding-system-for-write 'utf-8-unix)
                       (select-safe-coding-system-function nil))
                   (write-region "replacement" nil name nil 'silent))
                 (error "Coding selection failed")))
         (let* ((select-safe-coding-system-function 'qa327-replace-temp-name)
                (error (condition-case failure
                           (make-temp-file (expand-file-name "initial-" parent) nil nil "é")
                         (error (error-message-string failure)))))
           (list error
                 (file-exists-p moved)
                 (with-temp-buffer
                   (insert-file-contents original)
                   (buffer-string)))))
     (if previous (fset 'qa327-replace-temp-name previous)
       (fmakunbound 'qa327-replace-temp-name))
     (delete-directory parent t)))
 '("Coding selection failed" t "replacement"))

(qa-lex
 (let ((parent (make-temp-file "qa-temp-no-descriptor-" t)))
   (unwind-protect
       (mapcar
        (lambda (flag)
          (let* ((prefix (expand-file-name "child-" parent))
                 (failure (condition-case err
                              (make-temp-file-internal prefix flag ".data" "text")
                            (file-error err)))
                 (file (nth 3 failure)))
            (list (nth 0 failure) (nth 1 failure) (nth 2 failure)
                  (string-prefix-p prefix file)
                  (string-suffix-p ".data" file)
                  (file-directory-p file)
                  (file-exists-p file))))
        '(t 0))
     (delete-directory parent t)))
 '((file-error "Write error" "Bad file descriptor" t t t t)
   (file-error "Write error" "Bad file descriptor" t t nil nil)))

(qa-lex
 (let ((root (make-temp-file "qa-temp-filename-coding-" t)))
   (unwind-protect
       (let* ((file-name-coding-system 'iso-2022-jp)
              (prefix (expand-file-name "日本-" root))
              (suffix "-末尾")
              (file (make-temp-file-internal prefix nil suffix "payload"))
              (native-names (let ((file-name-coding-system 'utf-8))
                              (directory-files root nil "^[^.]"))))
         (list (string-prefix-p prefix file)
               (string-suffix-p suffix file)
               (and (string-match-p "\e" (car native-names)) t)
               (with-temp-buffer (insert-file-contents file) (buffer-string))))
     (delete-directory root t)))
 '(t t t "payload"))

(defvar qa-nearby-temp-handler-directory nil)
(defvar qa-nearby-temp-handler-calls nil)

(defun qa-nearby-temp-handler (operation)
  (push operation qa-nearby-temp-handler-calls)
  qa-nearby-temp-handler-directory)
(put 'qa-nearby-temp-handler 'operations '(temporary-file-directory))

(qa-lex
 (let* ((root (make-temp-file "qa-nearby-temp-" t))
        (mounted (file-name-as-directory (expand-file-name "mounted" root)))
        (fallback (file-name-as-directory (expand-file-name "fallback" root)))
        (redirected (file-name-as-directory (expand-file-name "redirected" root))))
   (unwind-protect
       (progn
         (mapc #'make-directory (list mounted fallback redirected))
         (let* ((default-directory mounted)
                (temporary-file-directory fallback)
                (pattern (concat "^" (regexp-quote mounted)))
                (mounted-file-systems pattern)
                (qa-nearby-temp-handler-directory redirected)
                (qa-nearby-temp-handler-calls nil))
           (list
            (equal (file-name-directory (make-nearby-temp-file "child-")) mounted)
            (equal (file-name-directory (make-temp-file "child-")) fallback)
            (let ((file-name-handler-alist
                   (list (cons pattern #'qa-nearby-temp-handler))))
              (equal (file-name-directory (make-nearby-temp-file "child-")) redirected))
            qa-nearby-temp-handler-calls)))
     (delete-directory root t)))
 '(t t t (temporary-file-directory)))

(princ (qa--done))
