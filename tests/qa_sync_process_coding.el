;;; -*- lexical-binding: t; -*-

(defun qa-sync-read (format-string multibyte coding)
  (with-temp-buffer
    (set-buffer-multibyte multibyte)
    (let ((coding-system-for-read coding)
          (last-coding-system-used nil))
      (let ((status (call-process "/usr/bin/printf" nil t nil format-string))
            (output (buffer-string)))
        (list status (string-to-list output)
              (multibyte-string-p output) last-coding-system-used)))))

(qa (qa-sync-read "\\037\\213\\010\\000\\377" nil nil)
    '(0 (31 139 8 0 255) nil raw-text-unix))
(qa (qa-sync-read "\\037\\213\\010\\000\\377" nil 'no-conversion)
    '(0 (31 139 8 0 255) nil no-conversion))
(qa (qa-sync-read "\\037\\213\\010\\000\\377" t 'no-conversion)
    '(0 (31 4194187 8 0 4194303) t no-conversion))
(qa (qa-sync-read "\\351\\r\\nA" t 'iso-8859-1-dos)
    '(0 (233 10 65) t iso-8859-1-dos))
(qa (qa-sync-read "\\303\\251\\r\\nA" nil 'utf-8-dos)
    '(0 (195 169 10 65) nil raw-text-dos))
(qa (qa-sync-read "\\202\\240\\r\\n" t 'shift_jis-dos)
    '(0 (12354 10) t shift_jis-dos))
(qa (qa-sync-read "\\377\\376\\351\\000\\r\\000\\n\\000" t 'utf-16-dos)
    '(0 (233 10) t utf-16le-with-signature-dos))
(qa (qa-sync-read "\\351\\r\\nA\\r\\n" nil 'raw-text)
    '(0 (233 10 65 10) nil raw-text-dos))

(qa (let ((default-process-coding-system '(iso-8859-1-dos . utf-8-unix)))
      (qa-sync-read "\\351\\r\\n" t nil))
    '(0 (233 10) t iso-8859-1-dos))
(qa (let ((default-process-coding-system nil))
      (qa-sync-read "\\353\\r\\n" nil nil))
    '(0 (195 171 10) nil iso-latin-1-dos))
(qa (let ((default-process-coding-system '(utf-8-unix . iso-8859-1-unix)))
      (mapcar (lambda (coding)
                (with-temp-buffer
                  (set-buffer-multibyte nil)
                  (let ((coding-system-for-write coding)
                        (coding-system-for-read 'no-conversion))
                    (call-process "/usr/bin/printf" nil t nil "%s" "é\n")
                    (string-to-list (buffer-string)))))
              '(no-such-coding 42 nil undecided-dos)))
    '((233 10) (233 10) (233 10) (233 13 10)))
(qa (let ((process-coding-system-alist
           '(("printf" . (iso-8859-1-dos . iso-8859-1-unix)))))
      (list (qa-sync-read "\\351\\r\\n" t nil)
            (qa-sync-read "\\351\\r\\n" t 'no-conversion)
            (with-temp-buffer
              (set-buffer-multibyte nil)
              (let ((coding-system-for-read 'no-conversion))
                (call-process "/usr/bin/printf" nil t nil "%s" "é")
                (string-to-list (buffer-string))))))
    '((0 (233 10) t iso-8859-1-dos) (0 (4194281 13 10) t no-conversion) (233)))

(defun qa-sync-region (source encoding)
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (let ((coding-system-for-write encoding)
          (coding-system-for-read 'no-conversion)
          (last-coding-system-used nil))
      (let ((status (call-process-region source nil "/bin/cat" nil t)))
        (list status (string-to-list (buffer-string)) last-coding-system-used)))))

(qa (qa-sync-region "é\n" 'iso-8859-1-dos) '(0 (233 13 10) no-conversion))
(qa (qa-sync-region "あ\n" 'shift_jis-dos) '(0 (130 160 13 10) no-conversion))
(qa (qa-sync-region (unibyte-string 31 139 0 255) 'utf-8-unix)
    '(0 (31 139 0 255) no-conversion))
(qa (with-temp-buffer
      (insert "beforeMIDafter")
      (narrow-to-region 7 10)
      (let ((source (current-buffer)))
        (with-temp-buffer
          (let ((target (current-buffer)))
            (with-current-buffer source (call-process-region nil nil "/bin/cat" nil target)))
          (buffer-string))))
    "beforeMIDafter")
(qa (with-temp-buffer
      (let ((coding-system-for-read 'utf-8-unix)
            (coding-system-for-write 'utf-8-unix))
        (call-process-region (make-string 131072 ?x) nil "/bin/sh" nil '(t nil) nil "-c"
                             "/bin/dd if=/dev/zero bs=65536 count=2 2>/dev/null; /bin/cat")
        (list (buffer-size) (char-after (point-min)) (char-before (point-max)))))
    '(262144 0 120))

(qa (with-temp-buffer
      (let ((coding-system-for-read 'utf-8-dos)
            (last-coding-system-used nil)
            (before 0)
            (after 0))
        (add-hook 'before-change-functions
                  (lambda (_beg _end) (setq before (1+ before))) nil t)
        (add-hook 'after-change-functions
                  (lambda (_beg _end _old) (setq after (1+ after))) nil t)
        (let ((status (call-process "/bin/sh" nil '(t t) t "-c"
                                    (concat "printf 'A'; /bin/dd if=/dev/zero bs=16384 "
                                            "count=40 2>/dev/null; "
                                            "printf '\\303\\251\\r\\n' >&2"))))
          (list status (buffer-size) (char-after (point-min))
                (buffer-substring-no-properties (- (point-max) 2) (point-max))
                (> before 1) (= before after)
                last-coding-system-used))))
    '(0 655363 65 "é\n" t t utf-8-dos))

(qa (let* ((dir (make-temp-file "qa-process-raw-" t))
           (stdout (expand-file-name "stdout" dir))
           (stderr (expand-file-name "stderr" dir))
           (coding-system-for-read 'utf-8-dos)
           (last-coding-system-used 'utf-8-mac))
      (unwind-protect
          (let ((status (call-process "/bin/sh" nil (list (list :file stdout) stderr) nil
                                      "-c" "printf '\\351\\r\\n'; printf '\\377\\r\\n' >&2"))
                (used last-coding-system-used))
            (list status used
                  (mapcar (lambda (file)
                            (with-temp-buffer
                              (set-buffer-multibyte nil)
                              (insert-file-contents-literally file)
                              (string-to-list (buffer-string))))
                          (list stdout stderr))))
        (delete-directory dir t)))
    '(0 utf-8-mac ((233 13 10) (255 13 10))))

(qa (let ((coding-system-for-read 'no-such-coding)
          (last-coding-system-used 'utf-8-mac))
      (list (call-process "/usr/bin/printf" nil nil nil "ignored")
            last-coding-system-used
            (condition-case err
                (with-temp-buffer (call-process "/usr/bin/printf" nil t nil "abc"))
              (error (car err)))))
    '(0 utf-8-mac coding-system-error))

(qa (let ((coding-system-for-read 'no-conversion)
          (last-coding-system-used nil))
      (let ((output (shell-command-to-string "printf '\\351\\r\\n'")))
        (list (multibyte-string-p output) (string-to-list output) last-coding-system-used)))
    '(t (4194281 13 10) no-conversion))
(qa (let ((stdout (generate-new-buffer "qa-shell-stdout"))
          (stderr (generate-new-buffer "qa-shell-stderr"))
          (coding-system-for-read 'no-conversion))
      (unwind-protect
          (progn
            (with-current-buffer stdout (set-buffer-multibyte nil))
            (with-current-buffer stderr (set-buffer-multibyte nil))
            (list (shell-command "printf '\\351\\r\\n'; printf '\\377\\r\\n' >&2" stdout stderr)
                  (with-current-buffer stdout (string-to-list (buffer-string)))
                  (with-current-buffer stderr (string-to-list (buffer-string)))))
        (kill-buffer stdout)
        (kill-buffer stderr)))
    '(0 (233 13 10) (255 13 10)))

(when (eq system-type 'darwin)
  (qa
   (let ((directory (make-temp-file "qa-process-coded-redir-" t)))
     (unwind-protect
         (let ((default-directory (file-name-as-directory directory)))
           (let ((file-name-coding-system 'utf-8-unix))
             (write-region "input" nil "inÿ" nil 'quiet))
           (let ((status
                  (let ((file-name-coding-system 'iso-latin-1))
                    (call-process "/bin/sh" "inÃ¿" '((:file "outÃ¿") "errÃ¿")
                                  nil "-c" "cat; printf error >&2"))))
             (cons status
                   (let ((file-name-coding-system 'utf-8-unix))
                     (mapcar (lambda (file)
                               (with-temp-buffer
                                 (insert-file-contents file)
                                 (buffer-string)))
                             '("outÿ" "errÿ"))))))
       (delete-directory directory t)))
   '(0 "input" "error")))

(qa
 (let ((coding-system-for-write 'iso-latin-1-unix)
       (coding-system-for-read 'iso-latin-1-unix))
   (list (string-trim
          (car (process-lines "/bin/sh" "-c"
                              "printf %s \"$1\" | /usr/bin/od -An -tu1" "sh" "é")))
         (process-lines-ignore-status "/bin/sh" "-c" "printf '\\351'; exit 3")))
 '("233" ("é")))

(qa-lex
 (let ((arg (concat "head" (string 0) "tail")))
   (list (with-temp-buffer
           (call-process "/usr/bin/printf" nil t nil "%s" arg)
           (buffer-string))
         (with-temp-buffer
           (call-process-region "" nil "/usr/bin/printf" nil t nil "%s" arg)
           (buffer-string))
         (with-temp-buffer
           (let ((child (make-process :name "qa-argv-nul" :buffer (current-buffer)
                                      :command (list "/usr/bin/printf" "%s" arg)
                                      :connection-type 'pipe :sentinel #'ignore)))
             (while (process-live-p child) (accept-process-output child 0.05))
             (accept-process-output child 0.05)
             (buffer-string)))
         (with-temp-buffer
           (let ((coding-system-for-write 'no-conversion)
                 (coding-system-for-read 'no-conversion))
             (call-process-region arg nil "/bin/cat" nil t)
             (equal (buffer-string) arg)))))
 '("head" "head" "head" t))

(princ (qa--done)) (terpri)
