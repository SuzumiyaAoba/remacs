;;; -*- lexical-binding: t; -*-
(defvar qa205-directory nil)
(defvar qa205-other)
(defvar qa205-method)

(defun qa205-lookup (path method &optional command)
  (let* ((buffer (generate-new-buffer " *qa205-output*"))
         (default-directory qa205-directory)
         (exec-path path)
         (process-environment '("PATH=/no-such-directory")) p)
    (setq command (or command '("qa205-tool")))
    (unwind-protect
        (progn
          (cond
           ((memq method '(pipe pty start))
            (setq p
                  (if (eq method 'start)
                      (let ((process-connection-type nil))
                        (apply #'start-process "qa205" buffer (car command) (cdr command)))
                    (make-process :name "qa205" :buffer buffer :noquery t
                                  :sentinel #'ignore :connection-type method
                                  :command command)))
            (set-process-sentinel p #'ignore)
            (let ((deadline (+ (float-time) 3)))
              (while (and (process-live-p p) (< (float-time) deadline))
                (accept-process-output p 0.01)))
            (accept-process-output p 0.01))
           ((eq method 'call)
            (apply #'call-process (car command) nil buffer nil (cdr command)))
           ((eq method 'region)
            (apply #'call-process-region "" nil (car command) nil buffer nil (cdr command)))
           ((eq method 'lines)
            (let ((output (apply #'process-lines command)))
              (with-current-buffer buffer (insert (mapconcat #'identity output "\n"))))))
          (with-current-buffer buffer (string-trim (buffer-string))))
      (when (and p (process-live-p p)) (delete-process p))
      (kill-buffer buffer))))

(defun qa205-error (path method &optional command)
  (condition-case err
      (qa205-lookup path method command)
    (file-error (list (car err) (nth 1 err) (nth 2 err)
                      (equal (nth 3 err) (car (or command '("qa205-tool"))))))))

(defun qa205-write-tool (file output)
  (write-region (concat "#!/bin/sh\nprintf " output "\n") nil file nil 'silent)
  (set-file-modes file #o700))

(let* ((qa205-directory (make-temp-file "qa205 cwd 日本語 " t))
       (qa205-other (make-temp-file "qa205-other-" t))
       (a (expand-file-name "qa205-tool" qa205-directory))
       (b (expand-file-name "qa205-tool" qa205-other)))
  (unwind-protect
      (progn
        (qa205-write-tool a "CWD")
        (qa205-write-tool b "OTHER")
        (make-directory (expand-file-name "sub" qa205-directory))
        (make-directory (expand-file-name "sub" qa205-other))
        (qa205-write-tool (expand-file-name "sub/qa205-tool" qa205-directory) "CWD-SUB")
        (qa205-write-tool (expand-file-name "sub/qa205-tool" qa205-other) "OTHER-SUB")
        (dolist (qa205-method '(pipe pty start call region lines))
          ;; Original report: executable exists only in Lisp exec-path;
          ;; the child PATH deliberately cannot find it.
          (qa (qa205-lookup (list qa205-other) qa205-method) "OTHER")
          (qa (qa205-lookup (list nil qa205-other) qa205-method) "CWD")
          (qa (qa205-lookup (list qa205-other nil) qa205-method) "OTHER")
          (qa (qa205-lookup nil qa205-method) "CWD")
          (qa (qa205-lookup (list "" qa205-other) qa205-method) "CWD")
          (qa (qa205-lookup (list "." qa205-other) qa205-method) "CWD")
          (qa (qa205-lookup (list 42 qa205-other) qa205-method) "OTHER")
          (qa (qa205-lookup (cons qa205-other 42) qa205-method) "OTHER")
          (qa (qa205-lookup '("sub") qa205-method) "CWD-SUB")
          ;; A slash in a relative program does not bypass exec-path.
          (qa (qa205-lookup (list qa205-other) qa205-method '("./qa205-tool")) "OTHER")
          (qa (qa205-lookup (list qa205-other) qa205-method '("sub/qa205-tool")) "OTHER-SUB")
          (qa (qa205-lookup (list qa205-other) qa205-method
                            (list (expand-file-name "qa205-tool" qa205-directory))) "CWD")
          ;; A non-string base in a list means /, like expand-file-name.
          (qa (qa205-lookup '(42) qa205-method '("bin/echo" "ROOT")) "ROOT")
          ;; No implicit cwd fallback when a nonempty path has no match.
          (qa (qa205-error 42 qa205-method)
              '(file-missing "Searching for program" "No such file or directory" t))
          (qa (qa205-error '(42) qa205-method)
              '(file-missing "Searching for program" "No such file or directory" t))
          (qa (qa205-error '(42 . 43) qa205-method)
              '(file-missing "Searching for program" "No such file or directory" t))
          (qa (qa205-error '("/no-such-remacs-exec-path") qa205-method)
              '(file-missing "Searching for program" "No such file or directory" t)))
        ;; make-process directly accepts an absolute name; synchronous
        ;; openp still requires a path list, even for an absolute name.
        (dolist (qa205-method '(pipe pty start))
          (qa (qa205-lookup 42 qa205-method
                            (list (expand-file-name "qa205-tool" qa205-directory))) "CWD"))
        (dolist (qa205-method '(call region lines))
          (qa (qa205-error 42 qa205-method
                           (list (expand-file-name "qa205-tool" qa205-directory)))
              '(file-missing "Searching for program" "No such file or directory" t)))
        ;; A circular tail must not prevent an earlier successful hit.
        (qa (let ((path (list qa205-other)))
              (setcdr path path) (qa205-lookup path 'pipe)) "OTHER")
        ;; Check effective execution permission, rather than any x bit.
        (set-file-modes b #o600)
        (dolist (qa205-method '(pipe call))
          (qa (qa205-lookup (list qa205-other qa205-directory) qa205-method) "CWD")
          (qa (qa205-error (list qa205-other "/no-such-remacs-exec-path") qa205-method)
              '(permission-denied "Searching for program" "Permission denied" t)))
        (unless (= (user-uid) 0)
          (set-file-modes b #o001)
          (dolist (qa205-method '(pipe call))
            (qa (qa205-lookup (list qa205-other qa205-directory) qa205-method) "CWD")
            (qa (qa205-error (list qa205-other) qa205-method)
                '(permission-denied "Searching for program" "Permission denied" t))))
        ;; Preserve the last specific OS error across missing candidates.
        (delete-file b)
        (make-directory b)
        (dolist (qa205-method '(pipe call))
          (qa (qa205-lookup (list qa205-other qa205-directory) qa205-method) "CWD")
          (qa (qa205-error (list qa205-other "/no-such-remacs-exec-path") qa205-method)
              '(file-error "Searching for program" "Is a directory" t)))
        (delete-directory b)
        (make-symbolic-link "qa205-tool" b)
        (dolist (qa205-method '(pipe call))
          (qa (qa205-lookup (list qa205-other qa205-directory) qa205-method) "CWD")
          (qa (qa205-error (list qa205-other "/no-such-remacs-exec-path") qa205-method)
              '(file-error "Searching for program" "Too many levels of symbolic links" t))))
    (delete-directory qa205-directory t)
    (delete-directory qa205-other t)))
(when (eq system-type 'darwin)
  (qa
   (let* ((root (make-temp-file "qa-process-coded-path-" t))
          (physical (expand-file-name "dirÿ" root)))
     (unwind-protect
         (progn
           (let ((file-name-coding-system 'utf-8-unix))
             (make-directory physical)
             (qa205-write-tool (expand-file-name "leafÿ" physical) "coded"))
           (let* ((file-name-coding-system 'iso-latin-1)
                  (dir (expand-file-name "dirÃ¿" root))
                  (qa205-directory (file-name-as-directory dir))
                  (call (qa205-lookup (list dir) 'call '("leafÃ¿")))
                  (pipe (qa205-lookup '(nil) 'pipe '("leafÃ¿")))
                  (cwd (qa205-lookup '(nil) 'call '("/bin/pwd"))))
             (let ((file-name-coding-system 'utf-8-unix))
               (list call pipe (file-equal-p cwd physical)))))
       (let ((file-name-coding-system 'utf-8-unix))
         (delete-directory root t))))
   '("coded" "coded" t)))

(when (eq system-type 'darwin)
  (qa
   (let* ((root (make-temp-file "qa-process-mixed-exec-" t))
          (dir (expand-file-name "diré" root))
          (qa205-directory (file-name-as-directory root))
          (command (list (concat "leaf" (unibyte-string 195 169)))))
     (unwind-protect
         (progn
           (let ((file-name-coding-system 'utf-8-unix))
             (make-directory dir)
             (qa205-write-tool (expand-file-name "leafé" dir) "mixed"))
           (let ((file-name-coding-system 'iso-latin-1))
             (list (qa205-lookup (list dir) 'call command)
                   (qa205-lookup (list dir) 'pipe command))))
       (let ((file-name-coding-system 'utf-8-unix))
         (delete-directory root t))))
   '("mixed" "mixed")))

;; The native openp path uses the original C variable cell after its name
;; is removed from the public obarray.
(defvar qa-exec-handler-program nil)
(defvar qa-exec-handler-log nil)
(defun qa-exec-expand-handler (_operation name directory)
  (push (list name directory) qa-exec-handler-log)
  qa-exec-handler-program)
(put 'qa-exec-expand-handler 'operations '(expand-file-name))

(qa-lex
 (let* ((root (make-temp-file "qa-exec-handler-" t))
        (default-directory (file-name-as-directory root))
        (qa-exec-handler-program (expand-file-name "qa-exec-handler-script" root))
        (qa-exec-handler-log nil)
        (file-name-handler-alist '(("^qa-exec:" . qa-exec-expand-handler))))
   (unwind-protect
       (progn
         (write-region "#!/bin/sh\nprintf handler" nil qa-exec-handler-program nil 'silent)
         (set-file-modes qa-exec-handler-program #o700)
         (list (with-temp-buffer
                 (let ((exec-path '("qa-exec:path")))
                   (list (call-process "qa-exec-handler-script" nil t) (buffer-string))))
               (with-temp-buffer
                 (let ((exec-path '(nil)))
                   (list (call-process "qa-exec:program" nil t) (buffer-string))))
               (nreverse qa-exec-handler-log)))
     (delete-directory root t)))
 '((0 "handler") (0 "handler") (("qa-exec-handler-script" "qa-exec:path") ("qa-exec:program" nil))))

(qa-lex
 (let* ((root (make-temp-file "qa-exec-suffix-" t))
        (default-directory (file-name-as-directory root))
        (exec-path (list root))
        (qa205-directory default-directory))
   (unwind-protect
       (progn
         (dolist (pair '(("qa-suffix" . "plain") ("qa-suffix.alt" . "alternate")))
           (write-region (concat "#!/bin/sh\nprintf " (cdr pair)) nil (car pair) nil 'silent)
           (set-file-modes (car pair) #o700))
         (list
          (mapcar (lambda (suffixes)
                    (let ((exec-suffixes suffixes))
                      (with-temp-buffer
                        (call-process "qa-suffix" nil t)
                        (buffer-string))))
                  '((".alt" "") ("" ".alt") nil))
          (let ((exec-suffixes '(".alt")))
            (with-temp-buffer
              (call-process-region "" nil (expand-file-name "qa-suffix") nil t)
              (buffer-string)))
          (let ((exec-suffixes '(".alt")))
            (list (qa205-lookup exec-path 'pipe '("qa-suffix"))
                  (qa205-lookup exec-path 'pipe (list (expand-file-name "qa-suffix")))))
          (let ((exec-suffixes '("" 42)))
            (condition-case err (call-process "qa-suffix" nil nil)
              (wrong-type-argument err)))
          (let ((exec-suffixes '(".alt")))
            (condition-case err (call-process "qa-suffix.alt" nil nil)
              (file-missing (car err))))))
     (delete-directory root t)))
 '(("alternate" "plain" "plain") "alternate" ("alternate" "plain")
   (wrong-type-argument stringp 42) file-missing))

(qa-lex
 (let ((program (concat "/bin/true" (string 0) "ignored"))
       (exec-path '(nil)))
   (mapcar
    (lambda (start)
      (condition-case err
          (funcall start program)
        (wrong-type-argument
         (list (car err) (nth 1 err) (equal (nth 2 err) program)))))
    (list (lambda (program) (call-process program nil nil))
          (lambda (program) (call-process-region "" nil program nil nil))
          (lambda (program) (make-process :name "qa-process-nul" :command (list program)
                                          :connection-type 'pipe :sentinel #'ignore)))))
 '((wrong-type-argument filenamep t)
   (wrong-type-argument filenamep t)
   (wrong-type-argument filenamep t)))

(let* ((qa205-directory (make-temp-file "qa205-unintern-cwd-" t))
       (qa205-other (make-temp-file "qa205-unintern-path-" t)))
  (unwind-protect
      (progn
        (qa205-write-tool (expand-file-name "qa205-tool" qa205-directory) "CWD")
        (qa205-write-tool (expand-file-name "qa205-tool" qa205-other) "OTHER")
        (unintern 'exec-path obarray)
        (qa (qa205-lookup (list qa205-other) 'call) "OTHER"))
    (delete-directory qa205-directory t)
    (delete-directory qa205-other t)))

(princ (qa--done)) (terpri)
