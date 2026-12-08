;; buffer<->file — visiting, inserting, writing, saving, locking,
;; auto-save names, modtime bookkeeping and buffer naming.
;; GNU 31.1 -Q --batch ground truth (all verified by probing):
;; - `find-file-wildcards' defaults to t, but `find-file'/
;;   `find-file-noselect' do NOT expand a wildcard name unless the
;;   WILDCARDS argument is non-nil — "dir/*.txt" is visited literally.
;; - `buffer-file-truename' and `buffer-auto-save-file-name' are
;;   VARIABLES, not functions (truename set at visit; the auto-save
;;   name stays nil until a real auto-save happens).
;; - `auto-save-mode' is a FUNCTION; there is no such variable.
;; - `visited-file-modtime' returns a Lisp timestamp list like
;;   (27323 4456 263013 904000), NOT an integer; after
;;   `clear-visited-file-modtime' it is integer 0.
;; - `set-visited-file-modtime' rejects a bare integer with
;;   args-out-of-range; a list like (0 0) becomes (0 0 0 0).
;; - `write-region', `write-file', `append-to-file', `save-buffer',
;;   `unlock-buffer' and `set-file-modes' all return nil.
;; - write-region APPEND as an integer OVERWRITES at that offset:
;;   writing "ZZ" at offset 0 of "STRAP" yields "ZZRAP".
;; - write-region VISIT: t sets buffer-file-name and clears the
;;   modified flag; a string becomes the new buffer-file-name;
;;   'quiet suppresses the message without updating visit state.
;; - `require-final-newline' defaults to t, so write-file puts a
;;   trailing newline in the FILE while the buffer stays "wf".
;; - `save-some-buffers' with a non-nil arg returns t when it saved
;;   something, nil when every visited buffer was unmodified.
;; - `save-buffer' on a buffer with no file prompts "File to save in:"
;;   and signals end-of-file in batch.
;; - `file-locked-p' returns t for a file locked by THIS Emacs,
;;   the login name (string) for a foreign lock, nil for a lock
;;   symlink owned by our user from a different pid, nil for a
;;   nonexistent file.  The lock file .#NAME is a dangling symlink:
;;   file-exists-p is nil, file-symlink-p is a string.
;; - A foreign lock makes the first buffer-modifying operation signal
;;   `file-locked'; `ask-user-about-lock' signals `file-locked' in
;;   batch ("Cannot resolve lock conflict in batch mode").
;; - `auto-save-file-name-p' returns an index (0), not t; it rejects
;;   names containing a slash ("/a/#b#" -> nil).
;; - `file-visited-newer-p' does not exist in GNU 31.1.
;; - insert-file-contents-literally on a UTF-8 BOM file keeps raw
;;   bytes: in a multibyte buffer they appear as chars
;;   4194287/4194235/4194239 (eight-bit range); the non-literal insert
;;   strips the signature and yields "x".
;; - find-file-visit-truename chooses the resolved name for a new visit.
;;   The default keeps the symlink name and can reuse another buffer
;;   visiting the same file.

;; Silence "Wrote ..."/auto-save message noise.
(setq inhibit-message t)

;; == fboundp / default values ==
(qa (fboundp 'find-file-existing) t)
(qa (fboundp 'find-file-literally) t)
(qa (fboundp 'file-visited-newer-p) nil)
(qa (fboundp 'delete-auto-save-file-if-necessary) t)
(qa find-file-wildcards t)
(qa find-file-visit-truename nil)
(qa auto-save-default t)
(qa (boundp 'buffer-file-truename) t)
(qa (boundp 'buffer-auto-save-file-name) t)

;; == write-region argument validation and preservation ==
(let* ((dir (make-temp-file "qa157-" t))
       (file (expand-file-name "existing" dir))
       (missing (expand-file-name "missing" dir)))
  (unwind-protect
      (with-temp-buffer
        (insert "abcdef")
        (write-region "OLD" nil file nil 'quiet)
        (qa (write-region 5 2 file nil 'quiet) nil)
        (qa (with-temp-buffer (insert-file-contents file) (buffer-string)) "bcd")
        (qa (write-region 5 2 missing nil 'quiet) nil)
        (qa (with-temp-buffer (insert-file-contents missing) (buffer-string)) "bcd")
        (qa (write-region 5 2 file t 'quiet) nil)
        (qa (with-temp-buffer (insert-file-contents file) (buffer-string)) "bcdbcd")
        (qa (write-region 2 2 file nil 'quiet) nil)
        (qa (nth 7 (file-attributes file)) 0)
        (write-region "KEEP" nil file nil 'quiet)
        (dolist (lock '(excl 17 t (x)))
          (qa-err-data (write-region nil nil file nil 'quiet lock)
                       'wrong-type-argument (list 'stringp lock)))
        (qa (with-temp-buffer (insert-file-contents file) (buffer-string)) "KEEP")
        (when (file-exists-p missing) (delete-file missing))
        (qa-err-data (write-region "BAD" nil missing nil 'quiet 'excl)
                     'wrong-type-argument '(stringp excl))
        (qa (file-exists-p missing) nil)
        (qa-err-data (write-region 1 nil file nil 'quiet)
                     'wrong-type-argument '(integer-or-marker-p nil))
        (qa-err-data (write-region 'bad 2 17 nil 'quiet 'bad-lock)
                     'wrong-type-argument '(integer-or-marker-p bad))
        (qa-err-data (write-region 1 2 17 nil 'quiet 'bad-lock)
                     'wrong-type-argument '(stringp 17))
        (qa-err-data (write-region nil nil file nil 'quiet 'bad-lock 'excl)
                     'wrong-type-argument '(stringp bad-lock))
        (qa (write-region "STR" 'ignored file nil 'quiet nil) nil)
        (qa (with-temp-buffer (insert-file-contents file) (buffer-string)) "STR")
        (narrow-to-region 2 5)
        (qa (write-region nil 'ignored file nil 'quiet) nil)
        (qa (with-temp-buffer (insert-file-contents file) (buffer-string)) "abcdef")
        (qa (write-region 5 2 file nil 'quiet) nil)
        (qa-err-data (write-region 1 2 file nil 'quiet)
                     'args-out-of-range (list (current-buffer) 1 2))
        (qa-err-data (write-region 6 2 file nil 'quiet)
                     'args-out-of-range (list (current-buffer) 6 2))
        (let ((first (copy-marker 2)) (last (copy-marker 5)))
          (qa (write-region last first file nil 'quiet) nil)
          (qa (with-temp-buffer (insert-file-contents file) (buffer-string)) "bcd")
          (set-marker first nil)
          (qa-err-data (write-region first last file nil 'quiet)
                       'error '("Marker does not point anywhere"))))
    (delete-directory dir t)))

;; == write-region / append-to-file / write-file / file-modes ==
(let* ((qabf-dir (make-temp-file "qabf-wr" t))
       (qabf-f (expand-file-name "w.txt" qabf-dir)))
  ;; write-region returns nil; START/END are buffer positions
  (qa (with-temp-buffer
        (insert "abcdefghij")
        (write-region 2 5 qabf-f nil 'quiet))
      nil)
  (qa (with-temp-buffer (insert-file-contents qabf-f) (buffer-string)) "bcd")
  ;; START as a string writes the string itself
  (qa (progn (write-region "STR" nil qabf-f nil 'quiet)
             (with-temp-buffer (insert-file-contents qabf-f)
                               (buffer-string)))
      "STR")
  ;; APPEND t appends
  (with-temp-buffer
    (write-region "AP" nil qabf-f t 'quiet)
    (qa (with-temp-buffer (insert-file-contents qabf-f) (buffer-string))
        "STRAP"))
  ;; APPEND as integer overwrites at that byte offset
  (with-temp-buffer
    (write-region "ZZ" nil qabf-f 0 'quiet)
    (qa (with-temp-buffer (insert-file-contents qabf-f) (buffer-string))
        "ZZRAP"))
  ;; Integral floats are offsets, including offsets past EOF.
  (write-region "Y" nil qabf-f 1.0 'quiet)
  (write-region "Z" nil qabf-f 7.0 'quiet)
  (qa (with-temp-buffer (insert-file-contents-literally qabf-f) (buffer-string))
      (concat "ZYRAP" (string 0 0) "Z"))
  (let ((missing (expand-file-name "missing.txt" qabf-dir)))
    (dolist (offset (list -1 0.5 (expt 2 63) (expt 2 128)))
      (qa-err-data (write-region "BAD" nil qabf-f offset 'quiet)
                   'wrong-type-argument (list 'file-offset offset))
      (qa-err-data (write-region "BAD" nil missing offset 'quiet)
                   'wrong-type-argument (list 'file-offset offset)))
    (qa (file-exists-p missing) nil)
    (qa (with-temp-buffer (insert-file-contents-literally qabf-f) (buffer-string))
        (concat "ZYRAP" (string 0 0) "Z")))
  ;; nil START/END writes the whole buffer
  (qa (with-temp-buffer (insert "xyz") (write-region nil nil qabf-f nil 'quiet))
      nil)
  ;; VISIT t: buffer-file-name set, modified flag cleared
  (qa (with-temp-buffer
        (insert "v")
        (write-region nil nil qabf-f nil t)
        (list (buffer-file-name) (buffer-modified-p)))
      (list qabf-f nil))
  ;; VISIT 'quiet: no buffer-file-name, but the file modtime is remembered
  (qa (with-temp-buffer
        (insert "v")
        (write-region nil nil qabf-f nil 'quiet)
        buffer-file-name)
      nil)
  (qa (with-temp-buffer
        (insert "v")
        (write-region nil nil qabf-f nil 'quiet)
        (verify-visited-file-modtime))
      t)
  ;; VISIT as a string becomes the new visited name
  (let ((qabf-f2 (expand-file-name "w2.txt" qabf-dir)))
    (qa (with-temp-buffer
          (insert "v")
          (write-region nil nil qabf-f nil qabf-f2)
          (list (buffer-file-name) (buffer-modified-p)))
        (list qabf-f2 nil)))
  ;; write-region into a directory signals file-error
  (qa-err (with-temp-buffer
            (insert "x") (write-region nil nil qabf-dir nil 'quiet))
          'file-error)
  ;; write-file: returns nil, visits the file, renames the buffer.
  ;; require-final-newline is t, so a newline is added to the buffer
  ;; before writing: the buffer (and file) end up "wf\n".
  (let ((qabf-f3 (expand-file-name "w3.txt" qabf-dir)))
    (qa (with-temp-buffer (insert "wf") (write-file qabf-f3)) nil)
    (qa (with-temp-buffer
          (insert "wf")
          (write-file qabf-f3)
          (list (buffer-file-name) (buffer-name) (buffer-modified-p)
                (buffer-string)))
        (list qabf-f3 "w3.txt" nil "wf\n"))
    (qa (with-temp-buffer (insert-file-contents qabf-f3) (buffer-string))
        "wf\n"))
  ;; append-to-file: nil return; END is exclusive; creates the file
  (let ((qabf-f4 (expand-file-name "ap.txt" qabf-dir)))
    (qa (with-temp-buffer
          (insert "abcdef")
          (append-to-file 2 4 qabf-f4)
          (append-to-file 1 2 qabf-f4)
          (with-temp-buffer (insert-file-contents qabf-f4) (buffer-string)))
        "bca"))
  (let ((qabf-f5 (expand-file-name "ap2.txt" qabf-dir)))
    (qa (with-temp-buffer
          (insert "XY")
          (list (append-to-file nil nil qabf-f5)
                (with-temp-buffer (insert-file-contents qabf-f5)
                                  (buffer-string))))
        (list nil "XY")))
  ;; file-modes / set-file-modes octal roundtrip
  (qa (logand (file-modes qabf-f) #o777) #o644)
  (qa (set-file-modes qabf-f #o600) nil)
  (qa (file-modes qabf-f) #o600)
  (set-file-modes qabf-f #o644)
  (qa (file-modes (expand-file-name "no.txt" qabf-dir)) nil)
  (qa-err (set-file-modes (expand-file-name "no.txt" qabf-dir) #o644)
          'file-missing)
  (delete-directory qabf-dir t))

;; == insert-file-contents / insert-file-contents-literally ==
(let* ((qabf-dir (make-temp-file "qabf-ins" t))
       (qabf-f (expand-file-name "ins.txt" qabf-dir)))
  (write-region "0123456789" nil qabf-f nil 'quiet)
  ;; return value is (FILENAME CHARS-INSERTED)
  (qa (with-temp-buffer (insert-file-contents qabf-f)) (list qabf-f 10))
  (qa (with-temp-buffer (insert-file-contents qabf-f) (buffer-string))
      "0123456789")
  ;; BEG/END are 0-based byte offsets; 3 chars inserted
  (qa (with-temp-buffer
        (list (insert-file-contents qabf-f nil 2 5) (buffer-string)))
      (list (list qabf-f 3) "234"))
  ;; REPLACE non-nil replaces the buffer content
  (qa (with-temp-buffer
        (insert "abcdef")
        (list (insert-file-contents qabf-f nil 1 4 t) (buffer-string)))
      (list (list qabf-f 3) "123"))
  ;; markers after the insertion point move with the text
  (qa (with-temp-buffer
        (insert "AB")
        (goto-char (point-min))
        (let ((m (copy-marker 2)))
          (insert-file-contents qabf-f nil 0 1)
          (list (buffer-string) (marker-position m))))
      '("0AB" 3))
  ;; VISIT non-nil: buffer-file-name is set as a side effect
  (qa (with-temp-buffer
        (list (insert-file-contents qabf-f t) (buffer-file-name)
              (buffer-string)))
      (list (list qabf-f 10) qabf-f "0123456789"))
  (qa-err (with-temp-buffer (insert-file-contents "/no/such-qafile-xyz"))
          'file-missing)
  (qa-err (with-temp-buffer (insert-file-contents qabf-dir)) 'file-error)
  ;; literally: UTF-8 BOM bytes stay raw in a multibyte buffer
  (let ((qabf-lf (expand-file-name "bom.txt" qabf-dir)))
    (write-region "\xEF\xBB\xBFx" nil qabf-lf nil 'quiet)
    (qa (with-temp-buffer (insert-file-contents-literally qabf-lf))
        (list qabf-lf 4))
    (qa (with-temp-buffer
          (insert-file-contents-literally qabf-lf)
          (string-to-list (buffer-string)))
        '(4194287 4194235 4194239 120))
    (qa (with-temp-buffer
             (insert-file-contents-literally qabf-lf)
             (set-buffer-multibyte nil)
             (string-to-list (buffer-string)))
           '(239 187 191 120))
    ;; non-literal: utf-8 signature is stripped, "x" remains
    (qa (with-temp-buffer (insert-file-contents qabf-lf) (buffer-string)) "x")
    (qa-err (with-temp-buffer (insert-file-contents-literally "/no/qa-xyz"))
            'file-missing))
  (delete-directory qabf-dir t))

;; == find-file / find-file-noselect ==
(let* ((qabf-dir (make-temp-file "qabf-ff" t))
       (qabf-f1 (expand-file-name "a.txt" qabf-dir))
       (qabf-f2 (expand-file-name "b.txt" qabf-dir))
       (qabf-elf (expand-file-name "x.el" qabf-dir)))
  (write-region "hello\n" nil qabf-f1 nil 'quiet)
  (write-region "world\n" nil qabf-f2 nil 'quiet)
  (write-region "(+ 1 2)" nil qabf-elf nil 'quiet)
  ;; noselect returns the visiting buffer
  (let ((b (find-file-noselect qabf-f1)))
    (qa (bufferp b) t)
    (qa (buffer-name b) "a.txt")
    (qa (with-current-buffer b (buffer-string)) "hello\n")
    (qa (buffer-file-name b) qabf-f1)
    ;; auto-mode picked from the .txt name
    (qa (with-current-buffer b major-mode) 'text-mode)
    (qa (buffer-modified-p b) nil)
    ;; same file -> same buffer (idempotent)
    (qa-same (find-file-noselect qabf-f1) b)
    ;; buffer-file-truename resolves the /var -> /private/var symlink
    (qa (buffer-local-value 'buffer-file-truename b)
        (abbreviate-file-name (file-truename qabf-f1)))
    ;; buffer-file-name is also a FUNCTION of one buffer arg
    (qa (buffer-file-name b) qabf-f1)
    (kill-buffer b))
  ;; .el -> emacs-lisp-mode via auto-mode-alist
  (let ((b (find-file-noselect qabf-elf)))
    (qa (with-current-buffer b major-mode) 'emacs-lisp-mode)
    (kill-buffer b))
  ;; nonexistent file: empty visiting buffer, buffer-file-name set
  (let* ((nf (expand-file-name "nonexist.txt" qabf-dir))
         (b (find-file-noselect nf)))
    (qa (buffer-name b) "nonexist.txt")
    (qa (buffer-file-name b) nf)
    (qa (with-current-buffer b (buffer-string)) "")
    (kill-buffer b))
  ;; directory: visited in dired-mode; buffer-file-name is nil there
  (let ((b (find-file-noselect qabf-dir)))
    (qa (with-current-buffer b major-mode) 'dired-mode)
    (qa (buffer-file-name b) nil)
    (kill-buffer b))
  ;; find-file in batch switches the current buffer
  (let ((cur (current-buffer)))
    (find-file qabf-f2)
    (qa (buffer-name) "b.txt")
    (qa-same (current-buffer) (find-buffer-visiting qabf-f2))
    (kill-buffer (current-buffer))
    (set-buffer cur))
  ;; find-file-literally visits without conversion
  (let ((b (find-file-literally qabf-f1)))
    (qa (buffer-name b) "a.txt")
    (qa (with-current-buffer b (buffer-string)) "hello\n")
    (kill-buffer b))
  ;; find-file-existing: ok on existing, plain `error' otherwise
  (qa (buffer-name (find-file-existing qabf-f1)) "a.txt")
  (kill-buffer (find-buffer-visiting qabf-f1))
  (qa-err (find-file-existing (expand-file-name "no.txt" qabf-dir)) 'error)
  ;; find-buffer-visiting nil for an unvisited file
  (qa (find-buffer-visiting (expand-file-name "zzz.txt" qabf-dir)) nil)
  ;; wildcards: NOT expanded by default — a literal "*.txt" buffer
  (let ((b (find-file-noselect (expand-file-name "*.txt" qabf-dir))))
    (qa (buffer-name b) "*.txt")
    (kill-buffer b))
  ;; ...but the WILDCARDS arg expands when find-file-wildcards is t.
  ;; Only files that actually exist on disk match.
  (let ((bufs (find-file-noselect (expand-file-name "*.txt" qabf-dir)
                                  nil nil t)))
    (qa (and (listp bufs) (mapcar #'buffer-name bufs)) '("a.txt" "b.txt"))
    (if (listp bufs) (mapc #'kill-buffer bufs) (kill-buffer bufs)))
  ;; find-file-wildcards nil disables expansion even with WILDCARDS arg
  (let ((find-file-wildcards nil))
    (let ((b (find-file-noselect (expand-file-name "*.txt" qabf-dir)
                                 nil nil t)))
      (qa (bufferp b) t)
      (qa (buffer-name b) "*.txt")
      (kill-buffer b)))
  (let ((wildcard-symbol 'find-file-wildcards)
        (find-file-wildcards nil))
    (unintern wildcard-symbol obarray)
    (let ((b (find-file-noselect (expand-file-name "*.txt" qabf-dir)
                                 nil nil t)))
      (qa (bufferp b) t)
      (qa (buffer-name b) "*.txt")
      (kill-buffer b)))
  (delete-directory qabf-dir t))

;; == find-file-visit-truename / buffer-file-truename ==
(let* ((qabf-dir (make-temp-file "qabf-tn" t))
       (qabf-real (expand-file-name "real.txt" qabf-dir))
       (qabf-link (expand-file-name "link.txt" qabf-dir)))
  (write-region "R" nil qabf-real nil 'quiet)
  (make-symbolic-link qabf-real qabf-link)
  ;; default: buffer-file-name keeps the symlink path
  (let ((b (find-file-noselect qabf-link)))
    (qa (buffer-file-name b) qabf-link)
    ;; buffer-file-truename always resolves the link
    (qa (buffer-local-value 'buffer-file-truename b)
        (abbreviate-file-name (file-truename qabf-real)))
    (kill-buffer b))
  (let* ((find-file-visit-truename t)
         (b (find-file-noselect qabf-link)))
    (qa (buffer-file-name b) (file-truename qabf-real))
    (qa (buffer-local-value 'buffer-file-truename b)
        (abbreviate-file-name (file-truename qabf-real)))
    (kill-buffer b))
  ;; but if the truename target is already visited, find-file-noselect
  ;; detects the alias and returns the SAME buffer
  (let ((br (find-file-noselect qabf-real)))
    (qa-same (find-file-noselect qabf-link) br)
    (kill-buffer br))
  (delete-directory qabf-dir t))

;; Files under HOME use abbreviated truenames while lookup still follows links.
(let* ((home (directory-file-name (file-truename (make-temp-file "qa-file-home-" t))))
       (process-environment (cons (concat "HOME=" home) process-environment))
       (saved-home (get 'abbreviated-home-dir 'home))
       (abbreviated-home-dir nil)
       (file (expand-file-name "target.txt" home))
       (first (expand-file-name "first.txt" home))
       (second (expand-file-name "second.txt" home))
       primary alternate)
  (unwind-protect
      (progn
        (qa (abbreviate-file-name (concat home "-sibling/target.txt"))
            (concat home "-sibling/target.txt"))
        (write-region "sample" nil file nil 'quiet)
        (make-symbolic-link file first)
        (make-symbolic-link file second)
        (setq primary (find-file-noselect first t))
        (qa (buffer-local-value 'buffer-file-truename primary) "~/target.txt")
        (qa-same (find-buffer-visiting second) primary)
        (qa-same (get-truename-buffer "~/target.txt") primary)
        (qa (get-truename-buffer file) nil)
        (let ((find-file-existing-other-name nil))
          (setq alternate (find-file-noselect second t)))
        (qa (eq primary alternate) nil)
        (kill-buffer alternate)
        (delete-file first)
        (setq alternate (find-file-noselect second t))
        (qa (eq primary alternate) nil))
    (put 'abbreviated-home-dir 'home saved-home)
    (dolist (buffer (list primary alternate))
      (when (buffer-live-p buffer) (kill-buffer buffer)))
    (delete-directory home t)))

;; == modified flags / save-buffer / save-some-buffers ==
(let* ((qabf-dir (make-temp-file "qabf-save" t))
       (qabf-f (expand-file-name "s.txt" qabf-dir)))
  (write-region "orig\n" nil qabf-f nil 'quiet)
  (let ((b (find-file-noselect qabf-f)))
    (with-current-buffer b
      (qa (buffer-modified-p) nil)
      (insert "x")
      (qa (buffer-modified-p) t)
      (qa (buffer-modified-p b) t)
      (set-buffer-modified-p nil)
      (qa (buffer-modified-p) nil)
      ;; clearing the flag does not touch the recorded modtime
      (qa (verify-visited-file-modtime) t)
      ;; restore-buffer-modified-p nil clears the flag, returns nil
      (set-buffer-modified-p t)
      (qa (restore-buffer-modified-p nil) nil)
      (qa (buffer-modified-p) nil)
      ;; save-buffer writes and clears the flag
      (erase-buffer)
      (insert "new-content\n")
      (qa (save-buffer) nil)
      (qa (buffer-modified-p) nil)
      (qa (verify-visited-file-modtime) t))
    (kill-buffer b))
  (qa (with-temp-buffer (insert-file-contents qabf-f) (buffer-string))
      "new-content\n")
  ;; save-some-buffers t: t when a buffer was saved
  (let ((b (find-file-noselect qabf-f)))
    (with-current-buffer b
      (insert "more")
      (qa (save-some-buffers t) t)
      (qa (buffer-modified-p) nil))
    (kill-buffer b))
  ;; nil when nothing needed saving
  (qa (save-some-buffers t) nil)
  ;; save-buffer with no visited file: prompt hits EOF in batch
  (qa-err (with-temp-buffer (insert "x") (save-buffer)) 'end-of-file)
  (delete-directory qabf-dir t))

(qa-lex
 (let* ((root (make-temp-file "qa-write-visit-modtime-" t))
        (file (expand-file-name "visited" root))
        buffer)
   (unwind-protect
       (progn
         (write-region "original" nil file nil 'silent)
         (setq buffer (find-file-noselect file))
         (with-current-buffer buffer
           (mapcar (lambda (visit)
                     (set-file-times file '(0 3000 0 0))
                     (set-visited-file-modtime)
                     (write-region "updated" nil file nil visit)
                     (verify-visited-file-modtime buffer))
                   '(nil quiet t))))
     (when buffer (kill-buffer buffer))
     (delete-directory root t)))
 '(nil nil t))

(qa-lex
 (let* ((dir (make-temp-file "qa-write-lock-" t))
        (file (expand-file-name "destination" dir))
        (lockname (expand-file-name "lock-target" dir))
        (lock (expand-file-name ".#lock-target" dir))
        (owner "qawriter@qa-foreign-host.42")
        (create-lockfiles t))
   (unwind-protect
       (progn
         (write-region "original" nil file nil 'silent)
         (make-symbolic-link owner lock)
         (let ((blocked (condition-case err
                             (write-region "overwritten" nil file nil 'silent lockname)
                           (file-locked (car err))))
               (contents (with-temp-buffer (insert-file-contents file) (buffer-string)))
               (retained-owner (file-symlink-p lock)))
           (delete-file lock)
           (condition-case nil
               (write-region "bad" nil (expand-file-name "missing/child" dir)
                             nil 'silent lockname)
             (file-missing nil))
           (list blocked contents retained-owner (file-symlink-p lock))))
     (delete-directory dir t)))
 '(file-locked "original" "qawriter@qa-foreign-host.42" nil))

;; == modtime bookkeeping ==
(let* ((qabf-dir (make-temp-file "qabf-mt" t))
       (qabf-f (expand-file-name "m.txt" qabf-dir)))
  (write-region "M" nil qabf-f nil 'quiet)
  (let ((b (find-file-noselect qabf-f)))
    (with-current-buffer b
      (qa (listp (visited-file-modtime)) t)
      (qa (verify-visited-file-modtime) t)
      ;; integer modtime arg is rejected
      (qa-err (set-visited-file-modtime 12345) 'args-out-of-range)
      ;; a Lisp timestamp list works and mismatches the file
      (qa (set-visited-file-modtime '(0 0)) nil)
      (qa (visited-file-modtime) '(0 0 0 0))
      (qa (verify-visited-file-modtime) nil)
      ;; nil arg re-reads the file's modtime
      (qa (set-visited-file-modtime) nil)
      (qa (verify-visited-file-modtime) t)
      ;; clear: modtime becomes integer 0, verify still t
      (qa (clear-visited-file-modtime) nil)
      (qa (visited-file-modtime) 0)
      (qa (verify-visited-file-modtime) t))
    ;; buffer argument form
    (qa (verify-visited-file-modtime b) t)
    (kill-buffer b))
  ;; non-visiting buffer: verify is t, modtime is 0
  (qa (with-temp-buffer (verify-visited-file-modtime)) t)
  (qa (with-temp-buffer (visited-file-modtime)) 0)
  (delete-directory qabf-dir t))

;; == set-visited-file-name ==
(let* ((qabf-dir (make-temp-file "qabf-svn" t))
       (qabf-f (expand-file-name "v.txt" qabf-dir)))
  (write-region "V" nil qabf-f nil 'quiet)
  (let ((b (get-buffer-create "qasvn-buf")))
    (with-current-buffer b
      (insert "q")
      (set-buffer-modified-p t)
      ;; returns nil, sets buffer-file-name, renames the buffer,
      ;; keeps the modified flag, records the truename
      (qa (set-visited-file-name qabf-f) nil)
      (qa buffer-file-name qabf-f)
      (qa (buffer-name) "v.txt")
      (qa (buffer-modified-p) t)
      (qa buffer-file-truename (abbreviate-file-name (file-truename qabf-f))))
    (kill-buffer b))
  ;; nil clears the visited name
  (let ((b (find-file-noselect qabf-f)))
    (with-current-buffer b
      (set-visited-file-name nil)
      (qa buffer-file-name nil))
    (kill-buffer b))
  (delete-directory qabf-dir t))

;; == file locks ==
(require 'cl-lib)
(qa-lex
 (let* ((dir (make-temp-file "qa-lock-choices-" t))
        (file (expand-file-name "file" dir))
        (lock (expand-file-name ".#file" dir))
        (owner "qawriter@qa-foreign-host.42")
        (create-lockfiles t)
        buffer choices)
   (unwind-protect
       (progn
         (write-region "initial" nil file nil 'silent)
         (setq buffer (find-file-noselect file))
         (make-symbolic-link owner lock)
         (cl-letf (((symbol-function 'ask-user-about-lock)
                    (lambda (name _opponent)
                      (push (equal (file-name-nondirectory name) "file") choices)
                      nil)))
           (with-current-buffer buffer (insert "proceed"))
           (write-region "proceeded" nil file nil 'silent))
         (let ((continued (equal (file-symlink-p lock) owner)))
           (cl-letf (((symbol-function 'ask-user-about-lock)
                      (lambda (name _opponent)
                        (push (equal (file-name-nondirectory name) "file") choices)
                        t)))
             (with-current-buffer buffer
               (set-visited-file-modtime nil)
               (lock-buffer)
               (let ((ours (file-locked-p file)))
                 (delete-file lock)
                 (make-symbolic-link owner lock)
                 (set-buffer-modified-p nil)
                 (list (nreverse choices) continued ours
                       (equal (file-symlink-p lock) owner)))))))
     (when buffer (kill-buffer buffer))
     (delete-directory dir t)))
 '((t t t) t t t))

(load "userlock" nil t)
(qa-lex
 (mapcar
  (lambda (create-lockfiles)
    (let* ((dir (make-temp-file "qa-file-supersession-" t))
           (file (expand-file-name "file" dir))
           (other (expand-file-name "replacement" dir))
           buffer)
      (unwind-protect
          (progn
            (write-region "original" nil file nil 'silent)
            (setq buffer (find-file-noselect file))
            (write-region "changed on disk" nil other nil 'silent)
            (rename-file other file t)
            (set-file-times file '(0 3000 0 0))
            (with-current-buffer buffer
              (cl-letf (((symbol-function 'ask-user-about-supersession-threat)
                         (lambda (name) (signal 'file-supersession (list name)))))
                (list (condition-case err (insert "local")
                        (file-supersession (car err)))
                      (buffer-string)))))
        (when buffer
          (with-current-buffer buffer (set-buffer-modified-p nil))
          (kill-buffer buffer))
        (delete-directory dir t))))
  '(t nil))
 '((file-supersession "original") (file-supersession "original")))

(qa-lex
 (let* ((dir (make-temp-file "qa-save-supersession-" t))
        (file (expand-file-name "file" dir))
        (replacement (expand-file-name "replacement" dir))
        (make-backup-files nil)
        buffer)
   (unwind-protect
       (progn
         (write-region "original\n" nil file nil 'silent)
         (set-file-times file '(0 3000))
         (setq buffer (find-file-noselect file))
         (with-current-buffer buffer
           (erase-buffer)
           (insert "local edit\n")
           (write-region "external edit\n" nil replacement nil 'silent)
           (set-file-times replacement '(0 4000))
           (rename-file replacement file t)
           (let ((decline
                  (cl-letf (((symbol-function 'yes-or-no-p) (lambda (_) nil)))
                    (condition-case err (save-buffer)
                      (user-error (car err)))))
                 (still-modified (buffer-modified-p))
                 (external (with-temp-buffer
                             (insert-file-contents file)
                             (buffer-string))))
             (cl-letf (((symbol-function 'yes-or-no-p) (lambda (_) t)))
               (save-buffer))
             (list decline still-modified external (buffer-modified-p)
                   (verify-visited-file-modtime buffer)
                   (with-temp-buffer
                     (insert-file-contents file)
                     (buffer-string))))))
     (when buffer (kill-buffer buffer))
     (delete-directory dir t)))
 '(user-error t "external edit\n" nil t "local edit\n"))

(qa-lex
 (let* ((dir (make-temp-file "qa-write-replaced-" t))
        (file (expand-file-name "file" dir))
        (replacement (expand-file-name "replacement" dir)))
   (unwind-protect
       (with-temp-buffer
         (write-region "external replacement\n" nil replacement nil 'silent)
         (set-file-times replacement '(0 4000))
         (insert "local edit\n")
         (let ((write-region-post-annotation-function
                (lambda () (rename-file replacement file t))))
           (write-region nil nil file nil t))
         (list (verify-visited-file-modtime (current-buffer))
               (buffer-modified-p)
               (with-temp-buffer
                 (insert-file-contents file)
                 (buffer-string))))
     (delete-directory dir t)))
 '(nil nil "external replacement\n"))

(let* ((dir (make-temp-file "qabf-lock-unavailable" t))
       (file (expand-file-name "new.txt" dir))
       (lock (expand-file-name ".#new.txt" dir))
       (missing (expand-file-name "missing/new.txt" dir)))
  (unwind-protect
      (with-temp-buffer
        (insert "contents\n")
        (qa (lock-buffer missing) nil)
        (make-directory lock)
        (qa (set-visited-file-name file) nil)
        (let ((make-backup-files nil))
          (save-buffer))
        (qa (file-directory-p lock) t)
        (qa (with-temp-buffer (insert-file-contents file) (buffer-string))
            "contents\n"))
    (delete-directory dir t)))

(let* ((qabf-dir (make-temp-file "qabf-lk" t))
       (qabf-f (expand-file-name "w.txt" qabf-dir))
       (qabf-lock (expand-file-name ".#w.txt" qabf-dir)))
  (write-region "orig\n" nil qabf-f nil 'quiet)
  (let ((b (find-file-noselect qabf-f)))
    (with-current-buffer b
      ;; no lock until the buffer is modified
      (qa (file-symlink-p qabf-lock) nil)
      (insert "y")
      ;; .#w.txt is a dangling symlink: file-symlink-p gives a string
      (qa (stringp (file-symlink-p qabf-lock)) t)
      (qa (file-locked-p qabf-f) t)
      ;; (lock-buffer) on our own lock: silent no-op
      (qa (lock-buffer) nil)
      (qa (unlock-buffer) nil)
      (qa (file-symlink-p qabf-lock) nil)
      (qa (file-locked-p qabf-f) nil)
      ;; re-lock, then release
      (qa (lock-buffer) nil)
      (qa (stringp (file-symlink-p qabf-lock)) t)
      (unlock-buffer)
      (set-buffer-modified-p nil))
    (kill-buffer b))
  ;; foreign lock: file-locked-p gives the login name only
  (make-symbolic-link "otheruser@otherhost.999:777" qabf-lock)
  (qa (file-locked-p qabf-f) "otheruser")
  ;; a lock by OUR user from a different pid still reports nil
  (delete-file qabf-lock)
  (make-symbolic-link (concat (user-login-name) "@" (system-name) ".1:1")
                      qabf-lock)
  (qa (file-locked-p qabf-f) nil)
  (delete-file qabf-lock)
  ;; foreign lock: first modify signals file-locked
  (make-symbolic-link "otheruser@otherhost.999:777" qabf-lock)
  (let ((b (find-file-noselect qabf-f)))
    (qa-err (with-current-buffer b (insert "z")) 'file-locked)
    (set-buffer-modified-p nil)
    (kill-buffer b))
  ;; ask-user-about-lock cannot ask in batch -> file-locked
  (qa-err (ask-user-about-lock qabf-f "otheruser@otherhost (pid 999)")
          'file-locked)
  (delete-file qabf-lock)
  (qa (file-locked-p "/no/such-qafile-xyz") nil)
  (delete-directory qabf-dir t))

;; == auto-save file names ==
(let* ((qabf-dir (make-temp-file "qabf-as" t))
       (qabf-f (expand-file-name "w.txt" qabf-dir)))
  (write-region "x" nil qabf-f nil 'quiet)
  (let ((b (find-file-noselect qabf-f)))
    (with-current-buffer b
      ;; variable, not function; nil until an auto-save happens
      (qa buffer-auto-save-file-name nil)
      (qa (make-auto-save-file-name)
          (expand-file-name "#w.txt#" qabf-dir))
      ;; auto-save-file-name-p returns an index, not t
      (qa (auto-save-file-name-p
           (file-name-nondirectory (make-auto-save-file-name))) 0)
      (qa (auto-save-file-name-p "#foo#") 0)
      (qa (auto-save-file-name-p buffer-file-name) nil)
      ;; a name with a slash is never an auto-save name
      (qa (auto-save-file-name-p "/a/#b#") nil)
      (qa (auto-save-file-name-p "foo") nil)
      ;; auto-save-mode returns the new state
      (qa (auto-save-mode 0) nil)
      (qa (auto-save-mode 1) t)
      (auto-save-mode 0))
    (kill-buffer b))
  ;; non-visiting buffer: generated name is still a string
  (qa (with-temp-buffer
        (stringp (make-auto-save-file-name)))
      t)
  ;; delete-auto-save-file-if-necessary keeps the file while modified
  (let* ((af (expand-file-name "as.txt" qabf-dir))
         (b (find-file-noselect af)))
    (with-current-buffer b
      (insert "aaa")
      (auto-save-mode 1)
      (let ((asf (expand-file-name "#as.txt#" qabf-dir)))
        (write-region "AUTO" nil asf nil 'quiet)
        (setq buffer-auto-save-file-name asf)
        (qa (let ((delete-auto-save-files t))
              (delete-auto-save-file-if-necessary))
            nil)
        (qa (file-exists-p asf) t)))
    (kill-buffer b))
  (delete-directory qabf-dir t))

;; == revert-buffer ==
(let* ((qabf-dir (make-temp-file "qabf-rv" t))
       (qabf-f (expand-file-name "r.txt" qabf-dir)))
  (write-region "REVERTED" nil qabf-f nil 'quiet)
  (let ((b (find-file-noselect qabf-f)))
    (with-current-buffer b
      (insert "zzzz")
      (qa (revert-buffer t t) t)
      (qa (buffer-string) "REVERTED")
      (qa (buffer-modified-p) nil))
    (kill-buffer b))
  ;; nothing to revert in a non-visiting buffer
  (qa-err (with-temp-buffer (insert "x") (revert-buffer t t)) 'error)
  (delete-directory qabf-dir t))

(let ((file (make-temp-file "qabf-revert-coding-")))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region (unibyte-string 233) nil file nil 'silent))
        (with-temp-buffer
          (set-buffer-multibyte nil)
          (setq-local buffer-file-coding-system-explicit '(iso-latin-1-unix))
          (let ((revert-buffer-preserve-modes nil))
            (revert-buffer-insert-file-contents--default-function file nil))
          (qa (list enable-multibyte-characters (buffer-string)) '(t "é")))
        (with-temp-buffer
          (require 'cl-lib)
          (let ((revert-buffer-preserve-modes t))
            (setq-local buffer-file-format '(original))
            (cl-letf (((symbol-function 'insert-file-contents)
                       (lambda (&rest _)
                         (setq buffer-file-format '(changed))
                         coding-system-for-read)))
              (qa (revert-buffer-insert-file-contents--default-function file t)
                  'auto-save-coding))
            (qa buffer-file-format '(original)))))
    (delete-file file)))

;; == buffer naming ==
(let ((b1 (get-buffer-create "qadup")))
  (qa-same (get-buffer-create "qadup") b1)
  ;; generate-new-buffer always makes a fresh, uniquified name
  (let ((b2 (generate-new-buffer "qadup")))
    (qa (buffer-name b2) "qadup<2>")
    (let ((b3 (generate-new-buffer "qadup")))
      (qa (buffer-name b3) "qadup<3>")
      (kill-buffer b3))
    (kill-buffer b2))
  (kill-buffer b1))
;; a killed buffer's name is immediately reusable
(let ((b (get-buffer-create "qareuse")))
  (kill-buffer b)
  (let ((b2 (generate-new-buffer "qareuse")))
    (qa (buffer-name b2) "qareuse")
    (kill-buffer b2)))
;; generate-new-buffer-name skips taken <N> forms
(let ((b1 (get-buffer-create "qagnb"))
      (b2 (get-buffer-create "qagnb<2>")))
  (qa (generate-new-buffer-name "qagnb") "qagnb<3>")
  (kill-buffer b1)
  (kill-buffer b2))
;; rename-buffer UNIQUE arg produces <2> on conflict
(let ((b1 (get-buffer-create "qarn-a"))
      (b2 (get-buffer-create "qarn-d")))
  (qa (with-current-buffer b2 (rename-buffer "qarn-a" t)) "qarn-a<2>")
  (qa (buffer-name b2) "qarn-a<2>")
  (kill-buffer b1)
  (kill-buffer b2))
;; rename-buffer without UNIQUE: plain error on conflict
(let ((b1 (get-buffer-create "qarn-c"))
      (b2 (get-buffer-create "qarn-e")))
  (qa-err (with-current-buffer b2 (rename-buffer "qarn-c")) 'error)
  (kill-buffer b1)
  (kill-buffer b2))
;; renaming to the current name is a no-op returning the name
(qa (with-temp-buffer (rename-buffer "qasame") (rename-buffer "qasame"))
       "qasame")

(let ((base (get-buffer-create "qa-rename-hook"))
      (other (get-buffer-create "qa-rename-hook<2>")))
  (unwind-protect
      (with-current-buffer other
        (require 'cl-lib)
        (let* ((calls nil)
               (uniquify-buffer-name-style nil)
               (buffer-list-update-hook
                (list (lambda () (push (list 'hook (buffer-name)) calls)))))
          (setq-local buffer-auto-save-file-name "/qa-rename-auto-save")
          (cl-letf (((symbol-function 'rename-auto-save-file)
                     (lambda () (push (list 'auto-save (buffer-name)) calls))))
            (qa (rename-buffer "qa-rename-hook" t) "qa-rename-hook<2>")
            (qa (rename-buffer "qa-rename-hook<2>") "qa-rename-hook<2>")
            (qa (nreverse calls)
                '((auto-save "qa-rename-hook<2>") (hook "qa-rename-hook<2>"))))
          (setq buffer-auto-save-file-name nil)))
    (kill-buffer other)
    (kill-buffer base)))

;; Rename an auto-save file written by this session.
(qa
 (let ((directory (make-temp-file "qa-auto-save-real-" t))
       (buffer (generate-new-buffer "qa-auto-save-original"))
       visiting visited-copy
       (auto-save-list-file-name nil)
       (auto-save-file-name-transforms nil))
   (unwind-protect
       (with-current-buffer buffer
         (setq default-directory (file-name-as-directory directory))
         (setq visiting (find-file-noselect (expand-file-name "visited.txt" directory)))
         (with-current-buffer visiting
           (auto-save-mode 1)
           (setq visited-copy (concat buffer-file-name "\n" buffer-auto-save-file-name "\n")))
         (auto-save-mode 1)
         (let ((original buffer-auto-save-file-name)
               (auto-save-list-file-name
                (expand-file-name "sessions/.saves-fixture" directory)))
           (insert "before é after")
           (narrow-to-region 8 9)
           (do-auto-save t t)
           (let ((recent (recent-auto-save-p))
                 (modified (buffer-modified-p)))
             (rename-buffer "qa-auto-save-renamed")
             (let ((target buffer-auto-save-file-name))
               (list (not (equal original target))
                     (file-exists-p original)
                     (with-temp-buffer
                       (let ((coding-system-for-read 'utf-8-emacs-unix))
                         (insert-file-contents target))
                       (buffer-string))
                     recent modified (point-min) (point-max)
                     (with-temp-buffer
                       (insert-file-contents auto-save-list-file-name)
                       (and (string-match-p (regexp-quote
                                             (concat "\n" (if qa--remacs target original) "\n"))
                                            (buffer-string))
                            (or (not qa--remacs)
                                (not (string-match-p (regexp-quote (concat "\n" original "\n"))
                                                     (buffer-string))))
                            (string-match-p (regexp-quote visited-copy) (buffer-string))
                            t)))))))
     (when (buffer-live-p buffer)
       (with-current-buffer buffer (auto-save-mode -1))
       (kill-buffer buffer))
     (when (buffer-live-p visiting) (kill-buffer visiting))
     (delete-directory directory t)))
 '(t nil "before é after" t autosaved 8 9 t))

(when qa--remacs
  (qa
   (let ((directory (make-temp-file "qa-auto-save-failure-" t))
         (auto-save-list-file-name nil))
     (unwind-protect
         (with-temp-buffer
           (let ((target (expand-file-name "copy" directory)))
             (setq-local buffer-auto-save-file-name target)
             (insert "first version")
             (do-auto-save t t)
             (insert " second version")
             (let ((write-region-post-annotation-function
                    (lambda () (error "Injected auto-save failure"))))
               (do-auto-save t t))
             (let ((previous (with-temp-buffer
                               (insert-file-contents target)
                               (buffer-string))))
               (do-auto-save t t)
               (list previous
                     (with-temp-buffer
                       (insert-file-contents target)
                       (buffer-string))
                     (progn (clear-buffer-auto-save-failure)
                            (do-auto-save t t)
                            (recent-auto-save-p))
                     (with-temp-buffer
                       (insert-file-contents target)
                       (buffer-string))
                     (directory-files directory nil "remacs-autosave-")))))
       (delete-directory directory t)))
   '("first version" "first version" t "first version second version" nil)))

;; Large deletions preserve the previous auto-save until an explicit save.
(qa
 (let ((root (make-temp-file "qa-auto-save-deletion-" t))
       (auto-save-list-file-name nil)
       (auto-save-file-name-transforms nil)
       (auto-save-include-big-deletions nil)
       buffer)
   (unwind-protect
       (let ((file (expand-file-name "edit.txt" root)))
         (write-region (make-string 6000 ?x) nil file nil 'silent)
         (setq buffer (find-file-noselect file))
         (with-current-buffer buffer
           (auto-save-mode 1)
           (goto-char (point-max))
           (insert "!")
           (do-auto-save t t)
           (let ((copy buffer-auto-save-file-name))
             (delete-region (point-min) (point-max))
             (insert "short")
             (do-auto-save nil t)
             (do-auto-save t t)
             (let ((protected (with-temp-buffer
                                (insert-file-contents copy)
                                (= (buffer-size) 6001))))
               (save-buffer)
               (goto-char (point-max))
               (insert "new edit")
               (do-auto-save t t)
               (list protected
                     (with-temp-buffer
                       (insert-file-contents copy)
                       (and (search-forward "new edit" nil t) t)))))))
     (when (buffer-live-p buffer)
       (with-current-buffer buffer (set-buffer-modified-p nil))
       (kill-buffer buffer))
     (delete-directory root t)))
 '(t t))

;; Auto-save can use an independent format.
(qa
 (let ((file (make-temp-file "qa-autosave-format-"))
       (auto-save-list-file-name nil)
       (format-alist
        '((qa-normal "Normal" nil nil
                     (lambda (start _end _buffer) (list (cons (or start 1) "normal:"))))
          (qa-auto "Auto" nil nil
                   (lambda (start _end _buffer) (list (cons (or start 1) "auto:")))))))
   (unwind-protect
       (with-temp-buffer
         (setq-local buffer-auto-save-file-name file)
         (setq-local buffer-file-format '(qa-normal))
         (mapcar
          (lambda (format)
            (setq-local buffer-auto-save-file-format format)
            (erase-buffer)
            (insert "body")
            (do-auto-save t t)
            (list buffer-file-format
                  (with-temp-buffer
                    (insert-file-contents-literally file)
                    (buffer-string))))
          '(t nil (qa-auto))))
     (delete-file file)))
 '(((qa-normal) "normal:body") ((qa-normal) "body") ((qa-normal) "auto:body")))

;; dead buffers: buffer-name nil, buffer-live-p nil
(qa
 (let ((file (make-temp-file "qa-auto-save-visited-"))
       (auto-save-visited-file-name t)
       (auto-save-list-file-name nil)
       buffer)
   (unwind-protect
       (progn
         (setq buffer (find-file-noselect file))
         (with-current-buffer buffer
           (set-buffer-file-coding-system 'iso-latin-1-unix)
           (auto-save-mode 1)
           (insert "é")
           (do-auto-save t t)
           (list (equal buffer-auto-save-file-name file)
                 (buffer-modified-p)
                 (verify-visited-file-modtime (current-buffer))
                 (with-temp-buffer
                   (set-buffer-multibyte nil)
                   (insert-file-contents-literally file)
                   (string-to-list (buffer-string))))))
     (when (buffer-live-p buffer)
       (with-current-buffer buffer (set-buffer-modified-p nil))
       (kill-buffer buffer))
     (delete-file file)))
 '(t nil t (233)))

(when qa--remacs
  (qa
   (let* ((root (make-temp-file "qa-auto-save-conflict-" t))
         (file (expand-file-name "original.txt" root))
         (auto-save-visited-file-name t)
         (auto-save-list-file-name (expand-file-name "session" root))
         (auto-save-file-name-transforms nil)
         buffer)
     (unwind-protect
         (progn
           (write-region "original" nil file nil 'silent)
           (setq buffer (find-file-noselect file))
           (with-current-buffer buffer
             (auto-save-mode 1)
             (goto-char (point-max))
             (insert " buffer edit")
             (with-temp-buffer
               (write-region "external edit" nil file nil 'silent))
             (do-auto-save t t)
             (let ((copy buffer-auto-save-file-name))
               (list (buffer-string) (buffer-modified-p) (recent-auto-save-p)
                     (with-temp-buffer
                       (insert-file-contents file)
                       (buffer-string))
                     (with-temp-buffer
                       (insert-file-contents copy)
                       (buffer-string))
                     (with-temp-buffer
                       (insert-file-contents auto-save-list-file-name)
                       (equal (buffer-string) (concat file "\n" copy "\n")))))))
       (when (buffer-live-p buffer)
         (with-current-buffer buffer (set-buffer-modified-p nil))
         (kill-buffer buffer))
       (delete-directory root t)))
   '("original buffer edit" autosaved t "external edit" "original buffer edit" t)))

(let ((b (get-buffer-create "qadead")))
  (kill-buffer b)
  (qa (buffer-name b) nil)
  (qa (buffer-live-p b) nil))
;; buffer-file-name/truename nil in a non-visiting buffer
(qa (with-temp-buffer buffer-file-name) nil)
(qa (with-temp-buffer buffer-file-truename) nil)

;; save-buffer keeps the final-newline policy after its name is uninterned.
(qa (let* ((file (make-temp-file "qa-rfn-unintern-"))
           (option 'require-final-newline))
      (unwind-protect
          (with-temp-buffer
            (insert "wf")
            (set-visited-file-name file t)
            (set-buffer-modified-p t)
            (let ((require-final-newline t))
              (unintern option obarray)
              (save-buffer))
            (list (buffer-string)
                  (with-temp-buffer
                    (insert-file-contents file)
                    (buffer-string))))
        (delete-file file)))
    '("wf\n" "wf\n"))

;; A literal visit preserves the bytes and asks before switching representation.
(qa (let ((file (make-temp-file "qa-literal-" nil nil "日本"))
          buffer)
      (unwind-protect
          (save-window-excursion
            (setq buffer (find-file-literally file))
            (list (eq buffer (current-buffer)) enable-multibyte-characters
                  (string-to-list (buffer-string))
                  (cl-letf (((symbol-function 'y-or-n-p) (lambda (&rest _) nil)))
                    (condition-case err (find-file-noselect file t)
                      (error (cadr err))))))
        (when (buffer-live-p buffer) (kill-buffer buffer))
        (delete-file file)))
    '(t nil (230 151 165 230 156 172) "File already visited literally"))

;; Visiting a missing file records its name before reporting the error.
(qa (with-temp-buffer
      (let ((file (make-temp-name (expand-file-name "qa-visit" temporary-file-directory)))
            (original default-directory)
            (coding-system-for-read 'utf-8))
        (set-buffer-modified-p t)
        (list (condition-case e (insert-file-contents file t) (error (car e)))
              (equal buffer-file-name file) (visited-file-modtime)
              buffer-file-truename (equal default-directory original)
              (buffer-modified-p) buffer-file-coding-system)))
    '(file-missing t -1 nil t nil utf-8))
(when (eq system-type 'darwin)
  (qa (let ((write-region-inhibit-fsync nil))
        (write-region "discarded" nil "/dev/null" nil 'quiet))
      nil)
  (qa (with-temp-buffer
        (list (condition-case e (insert-file-contents "/dev/null" t) (error e))
              (progn (insert "old")
                     (condition-case e (insert-file-contents "/dev/null" t) (error e)))
              (progn (insert-file-contents "/dev/null" nil nil nil 'if-regular)
                     (buffer-string))))
      '((file-error "not a regular file" "/dev/null")
        (error "Cannot do file visiting in a non-empty buffer") "")))

;; Saving an unchanged buffer leaves the filesystem and save hooks alone.
(qa (with-temp-buffer
      (let ((before-save-hook (list (lambda () (error "Unexpected save")))))
        (save-buffer)))
    nil)

(qa (let* ((file (make-temp-file "qa-save-hooks-"))
           (buffer (find-file-noselect file))
           events)
      (unwind-protect
          (with-current-buffer buffer
            (let ((make-backup-files nil)
                  (require-final-newline nil)
                  (before-save-hook (list (lambda () (push 'before events) (insert "!"))))
                  (after-save-hook (list (lambda () (push 'after events)))))
              (insert "new")
              (save-buffer)
              (save-buffer)
              (list (reverse events) (buffer-modified-p)
                    (with-temp-buffer (insert-file-contents file) (buffer-string)))))
        (kill-buffer buffer)
        (delete-file file)))
    '((before after) nil "new!"))

(qa
 (let* ((root (make-temp-file "qa-visit-handler-" t))
        (alias (expand-file-name "alias.txt" root))
        (real (file-truename (expand-file-name "real.txt" root)))
        (handler (make-symbol "qa-visit-handler"))
        (file-name-handler-alist
         (list (cons "^qa-visit:target$" handler)
               (cons (concat "^" (regexp-quote alias) "$") handler)))
        (auto-save-default nil))
   (fset handler
         (lambda (operation _name &rest _args)
           (if (eq operation 'expand-file-name) alias real)))
   (put handler 'operations '(expand-file-name file-truename))
   (unwind-protect
       (cl-loop for visit-truename in '(nil t)
                collect
                (with-temp-buffer
                  (let ((find-file-visit-truename visit-truename))
                    (set-visited-file-name "qa-visit:target" t)
                    (list (equal buffer-file-name (if visit-truename real alias))
                          (equal buffer-file-truename (abbreviate-file-name real))))))
     (delete-directory root t)))
 '((t t) (t t)))

(qa
 (let* ((root (make-temp-file "qa-write-visit-" t))
        (output (expand-file-name "output.txt" root))
        (alias (expand-file-name "alias.txt" root))
        (old (expand-file-name "previous.txt" root))
        (auto-save-default nil))
   (unwind-protect
       (cl-loop for visit in (list t alias)
                append
                (cl-loop for previous in '(nil t)
                         collect
                         (with-temp-buffer
                           (when previous (set-visited-file-name old t))
                           (let ((original-truename buffer-file-truename)
                                 (default-directory temporary-file-directory))
                             (insert "written")
                             (write-region nil nil output nil visit)
                             (list (equal buffer-file-name (if (eq visit t) output alias))
                                   (equal buffer-file-truename original-truename)
                                   (equal default-directory temporary-file-directory)
                                   (buffer-modified-p))))))
     (delete-directory root t)))
 '((t t t nil) (t t t nil) (t t t nil) (t t t nil)))

(let* ((root (make-temp-file "qa-write-exclusive-" t))
       (file (expand-file-name "file" root))
       (link (expand-file-name "link" root))
       (target (expand-file-name "missing" root)))
  (unwind-protect
      (progn
        (make-symbolic-link target link)
        (dolist (append '(nil t 2))
          (qa (write-region "new" nil file append 'quiet nil 'excl) nil)
          (qa-err-data (write-region "BAD" nil file append 'quiet nil 'excl)
                       'file-already-exists (list "File exists" file))
          (qa-err-data (write-region "BAD" nil link append 'quiet nil 'excl)
                       'file-already-exists (list "File exists" link))
          (qa (with-temp-buffer
                (insert-file-contents-literally file)
                (buffer-string))
              (if (eq append 2) (concat (string 0 0) "new") "new"))
          (delete-file file))
        (qa (file-symlink-p link) target)
        (qa (file-exists-p target) nil))
    (delete-directory root t)))

(qa
 (let ((file (make-temp-file "qa-write-annotated-"))
       (replacement (generate-new-buffer " *qa-write-annotated*"))
       events)
   (unwind-protect
       (with-temp-buffer
         (insert "abcdef")
         (let* ((source (current-buffer))
                (write-region-annotate-functions
                 (list (lambda (start end)
                         (push (list start end) events)
                         '((2 . "〈") (4 . "〉")))
                       (lambda (_start _end)
                         (push write-region-annotations-so-far events)
                         '((2 . "★")))))
                (write-region-post-annotation-function
                 (lambda () (push 'post events))))
           (write-region 2 4 file nil 'quiet)
           (let ((annotated (with-temp-buffer (insert-file-contents file) (buffer-string))))
             (let ((write-region-annotate-functions
                    (list (lambda (_start _end)
                            (set-buffer replacement)
                            (insert "replacement")
                            nil))))
               (write-region nil nil file nil 'quiet))
             (list (reverse events) (buffer-string) annotated
                   (eq source (current-buffer))
                   (with-temp-buffer (insert-file-contents file) (buffer-string))))))
     (kill-buffer replacement)
     (delete-file file)))
 '(((2 4) ((2 . "〈") (4 . "〉")) post post post)
   "abcdef" "★〈bc〉" t "replacement"))

(qa
 (let ((file (make-temp-file "qa-write-narrowed-"))
       bounds)
   (unwind-protect
       (with-temp-buffer
         (insert "abcdef")
         (narrow-to-region 2 4)
         (let ((write-region-post-annotation-function
                (lambda ()
                  (push (list (point-min) (point-max)) bounds)
                  (goto-char (point-max))
                  (when (= (length bounds) 2) (error "Post annotation failed")))))
           (write-region nil nil file nil 'quiet)
           (let ((first (list (point-min) (point-max) (point)))
                 (failure (condition-case err
                              (write-region nil nil file nil 'quiet)
                            (error (cadr err)))))
             (list bounds first failure
                   (list (point-min) (point-max) (point))
                   (with-temp-buffer (insert-file-contents file) (buffer-string))))))
     (delete-file file)))
 '(((1 7) (1 7)) (2 4 4) "Post annotation failed" (2 4 4) "abcdef"))

(defvar qa-bufferfile-coding-args)
(defun qa-bufferfile-coding-policy (args)
  (setq qa-bufferfile-coding-args (cons (current-buffer) args))
  '(utf-8-unix . utf-8-unix))

(qa
 (let* ((root (make-temp-file "qa-write-coding-lock-" t))
        (directory (file-name-as-directory root))
        (file (expand-file-name "output" directory))
        (replacement (generate-new-buffer " *qa-write-coding-lock*"))
        (qa-bufferfile-coding-args nil)
        (file-coding-system-alist '(("output$" . qa-bufferfile-coding-policy))))
   (unwind-protect
       (with-temp-buffer
         (let ((default-directory directory)
               (write-region-annotate-functions
                (list (lambda (_start _end)
                        (set-buffer replacement)
                        (setq default-directory "/")
                        (insert "replacement")
                        nil))))
           (write-region nil nil file nil "visit")
           (list (eq (car qa-bufferfile-coding-args) replacement)
                 (nth 2 qa-bufferfile-coding-args)
                 (nth 3 qa-bufferfile-coding-args)
                 (equal (nth 4 qa-bufferfile-coding-args) file)
                 (equal (nth 7 qa-bufferfile-coding-args)
                        (expand-file-name "visit" directory))
                 (with-temp-buffer (insert-file-contents file) (buffer-string)))))
     (kill-buffer replacement)
     (delete-directory root t)))
 '(t 1 12 t t "replacement"))

(qa
 (let ((file (make-temp-file "qa-write-selective-")))
   (unwind-protect
       (with-temp-buffer
         (insert "a\rb")
         (let ((coding-system-for-write 'utf-8-dos)
               (write-region-annotate-functions
                (list (lambda (_start _end) '((2 . "x\ry"))))))
           (mapcar
            (lambda (setting)
              (let ((selective-display setting))
                (write-region nil nil file nil 'quiet)
                (let ((region (with-temp-buffer
                                (insert-file-contents-literally file)
                                (buffer-string))))
                  (write-region (buffer-string) nil file nil 'quiet)
                  (list region
                        (with-temp-buffer
                          (insert-file-contents-literally file)
                          (buffer-string))))))
            '(nil t 2))))
     (delete-file file)))
 '(("ax\ry\rb" "a\rb") ("ax\r\ny\r\nb" "a\rb") ("ax\ry\rb" "a\rb")))

(qa-lex
 (let ((file (make-temp-file "qa-find-file-same-window-" nil nil "日本\n"))
       buffer)
   (unwind-protect
       (save-window-excursion
         (delete-other-windows)
         (let ((window (selected-window)))
           (setq buffer (find-file file))
           (list (eq (selected-window) window)
                 (eq (window-buffer window) buffer)
                 (length (window-list nil 'nomini))
                 (buffer-string))))
     (when buffer (kill-buffer buffer))
     (delete-file file)))
 '(t t 1 "日本\n"))

(princ (qa--done))
