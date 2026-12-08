;; file-attributes / file-modes / file-newer-than-file-p — GNU 31.1 pins.
;;
;; GNU truths pinned:
;;   - file-attributes returns a 12-slot list.
;;   - slot 0 = nil for regular file, t for dir, target-string for symlink.
;;   - slot 8 = mode string like "-rw-------".
;;   - file-modes returns the octal mode integer.
;;   - file-newer-than-file-p compares mtimes.
;;   - file-name-absolute-p returns t for "~/foo" (shell-style tilde).
;;
;; `qa' evals its form in DYNAMIC scope — locals referenced inside a
;; `qa' form must be defvar'd (special) to be visible to `eval'.
(defvar attrs)
(defvar a)
(defvar f)
(defvar sl)
(defvar f1)
(defvar f2)
(defvar h)
(defvar tn)
(defvar realf)
(defvar an)
(defvar d)

;; == surface ==
(qa (fboundp 'file-attributes) t)
(qa (fboundp 'file-modes) t)
(qa (fboundp 'file-newer-than-file-p) t)
(qa (fboundp 'file-exists-p) t)
(qa (fboundp 'file-directory-p) t)
(qa (fboundp 'file-regular-p) t)
(qa (fboundp 'file-readable-p) t)
(qa (fboundp 'file-writable-p) t)
(qa (fboundp 'file-executable-p) t)
(qa (fboundp 'file-symlink-p) t)
(qa (fboundp 'file-accessible-directory-p) t)
(qa (fboundp 'file-name-absolute-p) t)

;; == file-attributes slot layout ==
(let* ((f (make-temp-file "qatest"))
       (attrs (file-attributes f)))
  (qa (listp attrs) t)
  (qa (length attrs) 12)
  ;; slot 0: t for dir, nil for regular file, string for symlink
  (qa (car attrs) nil)
  ;; slot 1: number of links
  (qa (integerp (nth 1 attrs)) t)
  ;; slot 2: uid
  (qa (integerp (nth 2 attrs)) t)
  ;; slot 3: gid
  (qa (integerp (nth 3 attrs)) t)
  ;; slot 4-6: atime/mtime/ctime (Lisp timestamp)
  (qa (consp (nth 5 attrs)) t)
  ;; slot 7: size
  (qa (integerp (nth 7 attrs)) t)
  ;; slot 8: modes string like "-rw-------"
  (qa (stringp (nth 8 attrs)) t)
  ;; slot 10: inode
  (qa (integerp (nth 10 attrs)) t)
  ;; slot 11: device
  (qa (integerp (nth 11 attrs)) t)
  (delete-file f))

;; == file-attributes on a directory ==
(let ((attrs (file-attributes "/tmp")))
  ;; slot 0 is the SYMLINK TARGET string "/private/tmp" on macOS
  ;; (since /tmp is a symlink); elsewhere t for a regular dir.
  (qa (or (stringp (car attrs)) (eq (car attrs) t)) t))

;; == file-attributes on nonexistent file → nil ==
(qa (file-attributes "/nonexistent-file-xyz-12345") nil)

(qa
 (let* ((root (make-temp-file "qa-metadata-errors-" t))
        (default-directory (file-name-as-directory root))
        (loop-path (expand-file-name "loop/child")))
   (unwind-protect
       (progn
         (make-symbolic-link "loop" (expand-file-name "loop"))
         (with-temp-file (expand-file-name "regular") (insert "test"))
         (let ((summarize (lambda (function args)
                            (condition-case err
                                (apply function args)
                              (file-error
                               (list (car err) (cadr err)
                                     (equal (nth 3 err) loop-path)))))))
           (list (funcall summarize 'file-attributes '("loop/child"))
                 (funcall summarize 'file-modes '("loop/child"))
                 (funcall summarize 'file-newer-than-file-p '("loop/child" "regular"))
                 (funcall summarize 'file-newer-than-file-p '("regular" "loop/child"))
                 (file-attributes "missing")
                 (file-modes "regular/child")
                 (file-attributes (concat "regular" (string 0) "tail"))
                 (file-newer-than-file-p "missing" "loop/child")
                 (file-newer-than-file-p "regular" "regular/child"))))
     (delete-directory root t)))
 '((file-error "Getting attributes" t)
   (file-error "Getting attributes" t)
   (file-error "Getting attributes" t)
   (file-error "Getting attributes" t)
   nil nil nil nil t))

(qa
 (let* ((root (make-temp-file "qa-raw-symlink-" t))
        (default-directory (file-name-as-directory root))
        (link (expand-file-name "link")))
   (unwind-protect
       (progn
         (make-symbolic-link (unibyte-string ?x #xff) link)
         (list (string-to-list (file-symlink-p "link"))
               (string-to-list (car (file-attributes "link")))
               (file-exists-p "link")
               (file-symlink-p "missing")))
     (delete-directory root t)))
 '((120 #x3fffff) (120 #x3fffff) nil nil))

(qa
 (let* ((root (make-temp-file "qa-symlink-coding-" t))
        (link (expand-file-name "link" root)))
   (unwind-protect
       (progn
         (make-symbolic-link (unibyte-string ?x #xff) link)
         (let ((last-coding-system-used 'raw-text))
           (list
            (let ((file-name-coding-system 'iso-latin-1)
                  (default-file-name-coding-system 'utf-8-unix))
              (list (string-to-list (file-symlink-p link))
                    (string-to-list (car (file-attributes link)))))
            (let ((file-name-coding-system nil)
                  (default-file-name-coding-system 'iso-latin-1))
              (string-to-list (file-symlink-p link)))
            (let ((file-name-coding-system nil)
                  (default-file-name-coding-system nil))
              (let ((target (file-symlink-p link)))
                (list (multibyte-string-p target) (string-to-list target))))
            last-coding-system-used)))
     (delete-directory root t)))
 '(((120 255) (120 255)) (120 255) (nil (120 255)) raw-text))

(qa
 (let* ((root (make-temp-file "qa-symlink-encode-" t))
        (default-directory (file-name-as-directory root))
        (last-coding-system-used 'raw-text))
   (unwind-protect
       (progn
         (let ((file-name-coding-system 'iso-latin-1))
           (make-symbolic-link "xÿ" "explicit"))
         (let ((file-name-coding-system nil)
               (default-file-name-coding-system 'iso-latin-1))
           (make-symbolic-link "xÿ" "default"))
         (let ((file-name-coding-system 'utf-8-unix))
           (make-symbolic-link (unibyte-string ?x #xff) "unibyte"))
         (let ((file-name-coding-system nil)
               (default-file-name-coding-system nil))
           (list (mapcar (lambda (link) (string-to-list (file-symlink-p link)))
                         '("explicit" "default" "unibyte"))
                 last-coding-system-used)))
     (delete-directory root t)))
 '(((120 255) (120 255) (120 255)) raw-text))

(qa
 (let* ((file-name-coding-system 'qa-no-such-file-name-coding)
        (name (expand-file-name "qa-symlink-handler-probe"))
        (file-name-handler-alist
         (list (cons (concat (regexp-quote name) "$")
                     (lambda (operation &rest arguments)
                       (if (eq operation 'make-symbolic-link)
                           (list operation (car arguments)
                                 (equal (cadr arguments) name) (nth 2 arguments))
                         (let ((file-name-handler-alist nil))
                           (apply operation arguments))))))))
   (make-symbolic-link "xÿ" name 'replace))
 '(make-symbolic-link "xÿ" t replace))

(qa
 (let* ((root (make-temp-file "qa-coded-metadata-" t))
        (default-directory (file-name-as-directory root)))
   (unwind-protect
       (progn
         (let ((file-name-coding-system 'utf-8-unix))
           (with-temp-file "fileÿ" (insert "data"))
           (make-directory "dirÿ"))
         (let ((file-name-coding-system 'iso-latin-1))
           (set-file-modes "fileÃ¿" #o700)
           (list (file-exists-p "fileÃ¿")
                 (file-regular-p "fileÃ¿")
                 (file-readable-p "fileÃ¿")
                 (file-writable-p "fileÃ¿")
                 (file-executable-p "fileÃ¿")
                 (file-modes "fileÃ¿")
                 (nth 8 (file-attributes "fileÃ¿"))
                 (file-directory-p "dirÃ¿/")
                 (file-accessible-directory-p "dirÃ¿/")
                 (file-newer-than-file-p "fileÃ¿" "missing")
                 (let ((file-name-coding-system nil)
                       (default-file-name-coding-system 'iso-latin-1))
                   (file-exists-p "fileÃ¿")))))
     (delete-directory root t)))
 (list t (and qa--remacs t) t t t #o700 "-rwx------" t t t t))

(qa
 (let* ((root (make-temp-file "qa-coded-directory-" t))
        (default-directory (file-name-as-directory root)))
   (unwind-protect
       (progn
         (let ((file-name-coding-system 'utf-8-unix))
           (make-directory "dirÿ")
           (with-temp-file "dirÿ/fileÿ" (insert "data")))
         (let* ((file-name-coding-system 'iso-latin-1)
                (entry (car (directory-files-and-attributes "dirÃ¿" nil "^fileÃ¿$")))
                (full (car (directory-files-and-attributes "dirÃ¿" t "^fileÃ¿$"))))
           (list (directory-files root nil "^dirÃ¿$")
                 (car entry)
                 (get-text-property 0 'charset (car entry))
                 (nth 7 (cdr entry))
                 (file-name-nondirectory (car full))
                 (nth 7 (cdr full))
                 (file-name-all-completions "fileÃ" "dirÃ¿"))))
     (delete-directory root t)))
 '(("dirÃ¿") "fileÃ¿" iso-8859-1 4 "fileÃ¿" 4 ("fileÃ¿")))

(qa
 (let* ((root (make-temp-file "qa-coded-file-io-" t))
        (default-directory (file-name-as-directory root)))
   (unwind-protect
       (list
        (let ((file-name-coding-system 'iso-latin-1)
              (coding-system-for-write 'iso-latin-1-unix))
          (with-temp-buffer
            (insert "é")
            (write-region (point-min) (point-max) "fileÃ¿" nil t)
            (list (equal buffer-file-name (expand-file-name "fileÃ¿"))
                  (verify-visited-file-modtime (current-buffer)))))
        (let ((file-name-coding-system 'utf-8-unix))
          (with-temp-buffer
            (set-buffer-multibyte nil)
            (insert-file-contents-literally "fileÿ")
            (string-to-list (buffer-string))))
        (let ((file-name-coding-system 'iso-latin-1)
              (coding-system-for-read 'iso-latin-1-unix))
          (with-temp-buffer
            (insert-file-contents "fileÃ¿" t)
            (list (buffer-string)
                  (verify-visited-file-modtime (current-buffer))
                  (progn (clear-visited-file-modtime)
                         (set-visited-file-modtime)
                         (verify-visited-file-modtime (current-buffer)))))))
     (delete-directory root t)))
 '((t t) (233) ("é" t t)))

(qa
 (let* ((root (make-temp-file "qa-coded-file-mutations-" t))
        (default-directory (file-name-as-directory root)))
   (unwind-protect
       (progn
         (let ((file-name-coding-system 'utf-8-unix))
           (with-temp-file "sourceÿ" (insert "content")))
         (let ((file-name-coding-system 'iso-latin-1))
           (make-directory "dirÃ¿/subÃ¿" t)
           (copy-file "sourceÃ¿" "dirÃ¿/subÃ¿/")
           (add-name-to-file "sourceÃ¿" "hardÃ¿")
           (rename-file "sourceÃ¿" "movedÃ¿")
           (set-file-times "movedÃ¿" (seconds-to-time 1234567890))
           (delete-file "hardÃ¿"))
         (let ((file-name-coding-system 'utf-8-unix))
           (list (file-exists-p "sourceÿ")
                 (file-exists-p "hardÿ")
                 (time-convert (nth 5 (file-attributes "movedÿ")) 'integer)
                 (with-temp-buffer
                   (insert-file-contents "dirÿ/subÿ/sourceÿ")
                   (buffer-string))
                 (progn
                   (let ((file-name-coding-system 'iso-latin-1))
                     (delete-directory "dirÃ¿" t))
                   (file-exists-p "dirÿ")))))
     (delete-directory root t)))
 '(nil nil 1234567890 "content" nil))

(qa
 (let* ((root (make-temp-file "qa-coded-identity-" t))
        (default-directory (file-name-as-directory root)))
   (unwind-protect
       (progn
         (let ((file-name-coding-system 'utf-8-unix))
           (make-directory "dirÿ")
           (make-directory "dirÿ-other")
           (with-temp-file "dirÿ/fileÿ" (insert "same file"))
           (add-name-to-file "dirÿ/fileÿ" "hardÿ")
           (make-symbolic-link "dirÿ/fileÿ" "linkÿ")
           (make-symbolic-link "dirÿ" "aliasÿ"))
         (let ((file-name-coding-system 'iso-latin-1))
           (list (file-equal-p "dirÃ¿/fileÃ¿" "hardÃ¿")
                 (file-equal-p "dirÃ¿/fileÃ¿" "linkÃ¿")
                 (file-equal-p "dirÃ¿/fileÃ¿" "missing")
                 (file-in-directory-p "linkÃ¿" "dirÃ¿")
                 (file-in-directory-p "aliasÃ¿/missing" "dirÃ¿")
                 (file-in-directory-p "dirÃ¿-other/missing" "dirÃ¿")
                 (file-in-directory-p "dirÃ¿" "dirÃ¿")
                 (length (file-system-info "dirÃ¿/fileÃ¿")))))
     (delete-directory root t)))
 '(t t nil t t nil t 3))

;; == file-attributes with ID-FORMAT 'integer ==
(let ((f (make-temp-file "qatest")))
  (let ((a (file-attributes f 'integer)))
    (qa (integerp (nth 2 a)) t))
  (delete-file f))

;; == file-modes returns the octal integer ==
(let ((f (make-temp-file "qatest")))
  (qa (integerp (file-modes f)) t)
  (delete-file f))

;; == file-exists-p ==
(let ((f (make-temp-file "qatest")))
  (qa (file-exists-p f) t)
  (delete-file f)
  (qa (file-exists-p f) nil))

;; == file-directory-p ==
(qa (file-directory-p "/tmp") t)
(let ((f (make-temp-file "qatest")))
  (qa (file-directory-p f) nil)
  (delete-file f))
(qa (file-directory-p "/nonexistent-xyz") nil)

;; == file-regular-p ==
(let ((f (make-temp-file "qatest")))
  (qa (file-regular-p f) t)
  (delete-file f))
(qa (file-regular-p "/tmp") nil)
(qa (file-regular-p "/nonexistent-xyz") nil)

;; == file-readable-p / file-writable-p ==
(let ((f (make-temp-file "qatest")))
  (qa (file-readable-p f) t)
  (qa (file-writable-p f) t)
  (delete-file f))

;; == file-symlink-p returns the target ==
(let* ((f (make-temp-file "qatest"))
       (sl (concat f ".lnk")))
  (make-symbolic-link f sl)
  (qa (file-symlink-p sl) f)
  (qa (file-symlink-p f) nil)
  (delete-file sl)
  (delete-file f))

;; == file-name-absolute-p ==
(qa (file-name-absolute-p "/tmp/foo") t)
(qa (file-name-absolute-p "tmp/foo") nil)
(qa (file-name-absolute-p "./foo") nil)
;; ~/foo IS absolute in GNU (shell-style tilde counts)
(qa (file-name-absolute-p "~/foo") t)

;; == file-newer-than-file-p ==
(let ((f1 (make-temp-file "qa1"))
      (f2 (make-temp-file "qa2")))
  (write-region "x" nil f1 nil 'quiet)
  (sleep-for 0.05)
  (write-region "x" nil f2 nil 'quiet)
  (qa (file-newer-than-file-p f2 f1) t)
  (qa (file-newer-than-file-p f1 f2) nil)
  (delete-file f1)
  (delete-file f2))

;; == set-file-modes ==
(let ((f (make-temp-file "qatest")))
  (set-file-modes f #o644)
  (qa (logand (file-modes f) #o777) #o644)
  (set-file-modes f #o600)
  (qa (logand (file-modes f) #o777) #o600)
  (delete-file f))

;; == file-name-directory / file-name-nondirectory ==
(qa (file-name-directory "/tmp/foo/bar.el") "/tmp/foo/")
(qa (file-name-directory "/tmp/foo/") "/tmp/foo/")
(qa (file-name-directory "/tmp/foo") "/tmp/")
(qa (file-name-directory "foo") nil)
(qa (file-name-nondirectory "/tmp/foo/bar.el") "bar.el")
(qa (file-name-nondirectory "/tmp/foo/") "")
(qa (file-name-nondirectory "foo.el") "foo.el")

;; == file-name-extension ==
(qa (file-name-extension "foo.el") "el")
(qa (file-name-extension "foo.tar.gz") "gz")
(qa (file-name-extension "foo") nil)
(qa (file-name-extension "foo.") "")
(qa (file-name-extension ".hidden") nil)
(qa (file-name-extension "foo.el" t) ".el")

;; == file-name-sans-extension ==
(qa (file-name-sans-extension "foo.el") "foo")
(qa (file-name-sans-extension "foo.tar.gz") "foo.tar")
(qa (file-name-sans-extension "foo") "foo")
(qa (file-name-sans-extension "/tmp/foo.el") "/tmp/foo")

;; == file-name-base ==
(qa (file-name-base "/tmp/foo/bar.el") "bar")
(qa (file-name-base "/tmp/foo/") "")
(qa (file-name-base "foo.el") "foo")

;; == expand-file-name ==
(qa (expand-file-name "foo" "/tmp") "/tmp/foo")
(qa (expand-file-name "/abs/path") "/abs/path")
(let ((h (expand-file-name "~/")))
  (qa (file-name-absolute-p h) t))
(qa (expand-file-name "./x" "/tmp") "/tmp/x")
(qa (expand-file-name "../x" "/tmp/a") "/tmp/x")

;; == file-truename — resolves symlinks ==
(let* ((f (make-temp-file "qatest"))
       (sl (concat f ".lnk")))
  (make-symbolic-link f sl)
  (let ((tn (file-truename sl))
        (realf (file-truename f)))
    (qa tn realf))
  (delete-file sl)
  (delete-file f))

;; == substitute-in-file-name ==
(qa (substitute-in-file-name "$HOME/foo") (concat (getenv "HOME") "/foo"))
(qa (substitute-in-file-name "/tmp/foo") "/tmp/foo")
;; undefined var keeps the name without "$"
(qa (string-match-p "UNDEFINED_XYZ_999"
        (substitute-in-file-name "$UNDEFINED_XYZ_999/x")) 1)

;; == abbreviate-file-name returns a string ==
(let ((an (abbreviate-file-name (expand-file-name "~/foo"))))
  (qa (stringp an) t))

;; == directory-file-name / file-name-as-directory ==
(qa (directory-file-name "/tmp/") "/tmp")
(qa (directory-file-name "/tmp") "/tmp")
(qa (file-name-as-directory "/tmp") "/tmp/")
(qa (file-name-as-directory "/tmp/") "/tmp/")

;; == make-temp-file / DIR-FLAG ==
(let ((f (make-temp-file "qa-test")))
  (qa (file-exists-p f) t)
  (qa (file-regular-p f) t)
  (delete-file f))
(let ((d (make-temp-file "qa-dir" t)))
  (qa (file-directory-p d) t)
  (delete-directory d))

(when (eq system-type 'darwin)
  (qa
   (let* ((root (make-temp-file "qa-mixed-file-name-" t))
          (dir (expand-file-name "diré" root))
          (leaf (concat "file" (unibyte-string 195 169))))
     (unwind-protect
         (progn
           (let ((file-name-coding-system 'utf-8-unix))
             (make-directory dir)
             (write-region "payload" nil (expand-file-name "fileé" dir) nil 'quiet))
           (let ((file-name-coding-system 'iso-latin-1)
                 (default-directory (file-name-as-directory dir)))
             (list (file-exists-p leaf)
                   (file-readable-p leaf)
                   (with-temp-buffer
                     (let ((result (insert-file-contents leaf)))
                       (list (buffer-string) (multibyte-string-p (car result)))))
                   (progn
                     (write-region "!" nil leaf t 'quiet)
                     (with-temp-buffer
                       (insert-file-contents leaf)
                       (buffer-string))))))
       (let ((file-name-coding-system 'utf-8-unix))
         (delete-directory root t))))
   '(t t ("payload" nil) "payload!")))

(when (eq system-type 'darwin)
  (qa
   (let* ((root (make-temp-file "qa-locate-coded-" t))
          (physical (expand-file-name "dirÿ" root)))
     (unwind-protect
         (progn
           (let ((file-name-coding-system 'utf-8-unix))
             (make-directory physical)
             (write-region "data" nil (expand-file-name "leafÿ.dat" physical) nil 'quiet))
           (let* ((file-name-coding-system 'iso-latin-1)
                  (dir (expand-file-name "dirÃ¿" root))
                  (default-directory (file-name-as-directory dir))
                  (expected (expand-file-name "leafÃ¿.dat" dir)))
             (list (equal (locate-file "leafÃ¿" (list dir) '(".dat")) expected)
                   (equal (locate-file "leafÃ¿" (list dir) '(".dat") 4) expected)
                   (equal (locate-file "leafÃ¿" (list dir) '(".dat") #'file-readable-p) expected)
                   (equal (locate-file "leafÃ¿" '(nil) '(".dat")) expected))))
       (let ((file-name-coding-system 'utf-8-unix))
         (delete-directory root t))))
   '(t t t t)))

(when (eq system-type 'darwin)
  (qa
   (let* ((root (make-temp-file "qa-symlink-mixed-name-" t))
          (directory (expand-file-name "diré" root))
          (link (concat "link" (unibyte-string 195 169)))
          (target (concat "target" (unibyte-string 195 169)))
          (nested (concat "elsewhere/new" (unibyte-string 195 169))))
     (unwind-protect
         (progn
           (let ((file-name-coding-system 'utf-8-unix))
             (make-directory directory)
             (write-region "data" nil (expand-file-name "targeté" directory) nil 'quiet))
           (let ((default-directory (file-name-as-directory directory))
                 (file-name-coding-system 'iso-latin-1))
             (make-symbolic-link target link)
             (make-symbolic-link nested default-directory)
             (list (file-exists-p link)
                   (equal (file-symlink-p (expand-file-name link)) "targetÃ©")
                   (equal (file-symlink-p (expand-file-name (file-name-nondirectory nested)))
                          "elsewhere/newÃ©"))))
       (let ((file-name-coding-system 'utf-8-unix))
         (delete-directory root t))))
   '(t t t)))

(when (eq system-type 'darwin)
  (qa
   (let* ((root (make-temp-file "qa-mixed-file-targets-" t))
          (default-directory (file-name-as-directory root))
          (leaf (concat "leaf" (unibyte-string 195 169))))
     (unwind-protect
         (progn
           (let ((file-name-coding-system 'utf-8-unix))
             (write-region "payload" nil "leafé" nil 'quiet)
             (mapc #'make-directory '("hardé/" "copyé/" "moveé/")))
           (let* ((file-name-coding-system 'iso-latin-1)
                  (hard (expand-file-name leaf "hardé/"))
                  (copy (expand-file-name leaf "copyé/"))
                  (moved (expand-file-name leaf "moveé/")))
             (add-name-to-file leaf "hardé/")
             (copy-file leaf "copyé/")
             (rename-file leaf "moveé/")
             (list (not (file-exists-p leaf))
                   (file-equal-p hard moved)
                   (with-temp-buffer
                     (insert-file-contents copy)
                     (buffer-string)))))
       (let ((file-name-coding-system 'utf-8-unix))
         (delete-directory root t))))
   '(t t "payload")))

(when (eq system-type 'darwin)
  (qa
   (let* ((root (make-temp-file "qa-hard-link-symlink-" t))
          (original (expand-file-name "original" root))
          (source (expand-file-name "source" root))
          (new (expand-file-name "new" root))
          (replacement (expand-file-name "replacement" root)))
     (unwind-protect
         (progn
           (make-symbolic-link "original" source)
           (let ((missing (condition-case err (add-name-to-file source new)
                            (file-missing (car err)))))
             (write-region "target" nil original nil 'quiet)
             (write-region "old" nil replacement nil 'quiet)
             (add-name-to-file source new)
             (add-name-to-file source replacement t)
             (list missing
                   (file-symlink-p new) (file-equal-p new original)
                   (file-symlink-p replacement) (file-equal-p replacement original)
                   (file-symlink-p source))))
       (delete-directory root t)))
   '(file-missing nil t nil t "original")))

;; Directory entries compare by their names, even with different metadata.
(qa (file-attributes-lessp '("A" nil nil nil nil 20) '("a" nil nil nil nil 10)) t)
(qa (file-attributes-lessp '("a" nil nil nil nil 10) '("A" nil nil nil nil 20)) nil)
(qa (file-attributes-lessp '("same" nil nil nil nil 10) '("same" nil nil nil nil 20)) nil)
(qa (file-attributes-lessp '(alpha . attributes) '("beta" . attributes)) t)
(qa (file-attributes-lessp '("a") nil) t)
(qa (file-attributes-lessp nil '("a")) nil)
(qa-err-data (file-attributes-lessp '(1) '(2)) 'wrong-type-argument '(stringp 1))
(qa-err-data (file-attributes-lessp '(1) 2) 'wrong-type-argument '(listp 2))
(qa-lex
 (let ((root (make-temp-file "qa-file-order-" t)))
   (unwind-protect
       (progn
         (dolist (name '("z-last" "b-middle" "A-first"))
           (write-region "" nil (expand-file-name name root) nil 'silent))
         (mapcar #'car
                 (sort (directory-files-and-attributes root nil "^[A-Za-z]" t)
                       #'file-attributes-lessp)))
     (delete-directory root t)))
 '("A-first" "b-middle" "z-last"))

(princ (qa--done))
