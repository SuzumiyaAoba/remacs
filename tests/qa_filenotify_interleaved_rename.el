;;; -*- lexical-binding: t; -*-
;; Remacs regression for #1306.  GNU 31.1 still flushes a cookie-bearing
;; rename-from when an unrelated event arrives.
(require 'filenotify)

(when qa--remacs
  (qa
   (let* ((events nil)
          (watch (file-notify--watch-make
                  "/tmp/" nil (lambda (event) (push event events))))
          (file-notify-descriptors (make-hash-table :test #'equal))
          (file-notify--pending-rename nil))
     (puthash 'audit watch file-notify-descriptors)
     (file-notify--handle-event 'audit '(renamed-from) "old" 7)
     (file-notify--handle-event 'audit '(created) "other" nil)
     (file-notify--handle-event 'audit '(renamed-to) "new" 7)
     (nreverse events))
   '((audit created "/tmp/other")
     (audit renamed "/tmp/old" "/tmp/new")))
  ;; Preserve the old fallback when a backend has no rename cookie.
  (qa
   (let* ((events nil)
          (watch (file-notify--watch-make
                  "/tmp/" nil (lambda (event) (push event events))))
          (file-notify-descriptors (make-hash-table :test #'equal))
          (file-notify--pending-rename nil))
     (puthash 'audit watch file-notify-descriptors)
     (file-notify--handle-event 'audit '(renamed-from) "old" nil)
     (file-notify--handle-event 'audit '(created) "other" nil)
     (nreverse events))
   '((audit deleted "/tmp/old")
     (audit created "/tmp/other"))))

(defvar qa-watch-handler-path nil)
(defvar qa-watch-handler-calls nil)

(defun qa-watch-expand-handler (operation _file &optional _default-directory)
  (push operation qa-watch-handler-calls)
  qa-watch-handler-path)
(put 'qa-watch-expand-handler 'operations '(expand-file-name))

(when (and (eq system-type 'darwin) (fboundp 'kqueue-add-watch))
  (qa-lex
   (let ((qa-watch-handler-path (make-temp-file "qa-watch-handler-"))
         (qa-watch-handler-calls nil)
         watch events)
     (unwind-protect
         (let ((file-name-handler-alist '(("^qa-watch-handler:" . qa-watch-expand-handler))))
           (setq watch (kqueue-add-watch "qa-watch-handler:alias" '(write)
                                         (lambda (event) (push event events))))
           (write-region "changed" nil qa-watch-handler-path nil 'quiet)
           (let ((deadline (+ (float-time) 2)))
             (while (and (not events) (< (float-time) deadline))
               (read-event nil nil 0.02)))
           (list (and (kqueue-valid-p watch) t)
                 (and events t)
                 qa-watch-handler-calls))
       (when watch (kqueue-rm-watch watch))
       (delete-file qa-watch-handler-path)))
   '(t t (expand-file-name))))

(defun qa-watch-virtual-exists (_operation _file) t)
(put 'qa-watch-virtual-exists 'operations '(file-exists-p))

(when (and (eq system-type 'darwin) (fboundp 'kqueue-add-watch))
  (qa-lex
   (let* ((root (make-temp-file "qa-watch-open-error-" t))
          (file (expand-file-name "unbacked" root))
          (file-name-handler-alist
           (list (cons (regexp-quote file) #'qa-watch-virtual-exists))))
     (unwind-protect
         (condition-case err
             (let ((watch (kqueue-add-watch file '(write) #'ignore)))
               (kqueue-rm-watch watch)
               'unexpected-success)
           (file-missing
            (list (car err) (cadr err) (stringp (nth 2 err))
                  (equal (nth 3 err) file))))
       (delete-directory root t)))
   '(file-missing "File cannot be opened" t t)))

(when (and (eq system-type 'darwin) (fboundp 'kqueue-add-watch))
  (qa
   (let* ((root (make-temp-file "qa-watch-reuse-" t))
          (first (expand-file-name "first" root))
          (second (expand-file-name "second" root))
          old new events)
     (unwind-protect
         (progn
           (write-region "first" nil first nil 'quiet)
           (write-region "second" nil second nil 'quiet)
           (setq old (kqueue-add-watch first '(write) #'ignore))
           (write-region "change" nil first t 'quiet)
           ;; Let the kernel reader queue an event without dispatching it.
           (let ((deadline (+ (float-time) 0.15)))
             (while (< (float-time) deadline)))
           (kqueue-rm-watch old)
           (setq old nil
                 new (kqueue-add-watch second '(write)
                                       (lambda (event) (push event events))))
           (read-event nil nil 0.15)
           (let ((stale events))
             (write-region "change" nil second t 'quiet)
             (let ((deadline (+ (float-time) 2)))
               (while (and (eq events stale) (< (float-time) deadline))
                 (read-event nil nil 0.02)))
             (list stale (not (eq events stale)))))
       (when (and old (kqueue-valid-p old)) (kqueue-rm-watch old))
       (when (and new (kqueue-valid-p new)) (kqueue-rm-watch new))
       (delete-directory root t)))
   '(nil t)))

(when (and qa--remacs (eq system-type 'darwin) (fboundp 'kqueue-add-watch))
  (qa
   (let* ((root (make-temp-file "qa-watch-hard-links-" t))
          (original (expand-file-name "original" root))
          (alias (expand-file-name "alias" root))
          (other (expand-file-name "other" root))
          (renamed (expand-file-name "renamed" root))
          watch events)
     (unwind-protect
         (progn
           (write-region "payload" nil original nil 'quiet)
           (add-name-to-file original alias)
           (add-name-to-file original other)
           (setq watch (file-notify-add-watch
                        root '(change)
                        (lambda (event)
                          (when (memq (nth 1 event) '(created deleted renamed))
                            (push (cdr event) events)))))
           (delete-file original)
           (let ((deadline (+ (float-time) 2)))
             (while (and (null events) (< (float-time) deadline))
               (sleep-for 0.02)))
           (let ((deletion events))
             (setq events nil)
             (rename-file alias renamed)
             (let ((deadline (+ (float-time) 2)))
               (while (and (null events) (< (float-time) deadline))
                 (sleep-for 0.02)))
             (list (equal deletion (list (list 'deleted original)))
                   (equal events (list (list 'renamed alias renamed)))
                   (file-equal-p other renamed))))
       (when watch (file-notify-rm-watch watch))
       (delete-directory root t)))
   '(t t t)))

(when (and qa--remacs (eq system-type 'darwin) (fboundp 'kqueue-add-watch))
  (qa
   (let* ((root (make-temp-file "qa-watch-coding-" t))
          (default-directory (file-name-as-directory root))
          directory-watch file-watch directory-events file-events)
     (unwind-protect
         (progn
           (let ((file-name-coding-system 'utf-8-unix))
             (make-directory "dirÿ")
             (write-region "contents" nil "dirÿ/fileÿ" nil 'quiet))
           (let ((file-name-coding-system 'iso-latin-1))
             (setq directory-watch
                   (file-notify-add-watch "dirÃ¿" '(change)
                                          (lambda (e) (push e directory-events)))
                   file-watch
                   (file-notify-add-watch "dirÃ¿/fileÃ¿" '(change)
                                          (lambda (e) (push e file-events)))))
           (let ((file-name-coding-system 'utf-8-unix))
             (write-region "new" nil "dirÿ/newÿ" nil 'quiet)
             (write-region "more" nil "dirÿ/fileÿ" t 'quiet)
             (let ((deadline (+ (float-time) 2)))
               (while (and (not (and directory-events file-events))
                           (< (float-time) deadline))
                 (sleep-for 0.02))))
           (list (and (member (list directory-watch 'created
                                   (expand-file-name "dirÃ¿/newÃ¿" root))
                              directory-events)
                      t)
                 (and (member (list file-watch 'changed
                                   (expand-file-name "dirÃ¿/fileÃ¿" root))
                              file-events)
                      t)))
       (when directory-watch (file-notify-rm-watch directory-watch))
       (when file-watch (file-notify-rm-watch file-watch))
       (let ((file-name-coding-system 'utf-8-unix))
         (delete-directory root t))))
   '(t t)))

(when (and qa--remacs (eq system-type 'darwin) (fboundp 'kqueue-add-watch))
  (qa
   (let* ((root (make-temp-file "qa-watch-decoder-" t))
          (coding 'iso-latin-1)
          (file-name-coding-system coding)
          (old (coding-system-get coding :post-read-conversion))
          watch events)
     (unwind-protect
         (progn
           (setq watch (kqueue-add-watch root '(write)
                                         (lambda (event) (push event events))))
           (coding-system-put coding :post-read-conversion
                              (lambda (length)
                                (when (kqueue-valid-p watch)
                                  (kqueue-rm-watch watch))
                                length))
           (let ((file-name-coding-system 'utf-8-unix))
             (write-region "new" nil (expand-file-name "childÿ" root) nil 'quiet))
           (let ((deadline (+ (float-time) 2)))
             (while (and (kqueue-valid-p watch) (< (float-time) deadline))
               (sleep-for 0.02)))
           (list (kqueue-valid-p watch) events))
       (coding-system-put coding :post-read-conversion old)
       (when (and watch (kqueue-valid-p watch))
         (kqueue-rm-watch watch))
       (let ((file-name-coding-system 'utf-8-unix))
         (delete-directory root t))))
   '(nil nil)))

(when (and qa--remacs (eq system-type 'darwin) (fboundp 'kqueue-add-watch))
  (qa
   (let* ((root (make-temp-file "qa-watch-throw-" t))
          (dir (expand-file-name "dir" root))
          (before (expand-file-name "before" root))
          (after (expand-file-name "after" root))
          (coding 'iso-latin-1)
          (old (coding-system-get coding :post-read-conversion))
          watches events escaped)
     (unwind-protect
         (progn
           (make-directory dir)
           (dolist (file (list before after))
             (write-region "initial" nil file nil 'quiet)
             (push (kqueue-add-watch file '(write)
                                     (lambda (event) (push (nth 2 event) events)))
                   watches))
           (let ((file-name-coding-system coding))
             (push (kqueue-add-watch dir '(write) #'ignore) watches))
           (coding-system-put coding :post-read-conversion
                              (lambda (_) (throw 'qa-watch-decode 'escaped)))
           (let ((file-name-coding-system 'utf-8-unix))
             (dolist (file (list before (expand-file-name "childÿ" dir) after))
               (write-region "change" nil file t 'quiet)
               ;; Queue in order without dispatching from the Lisp wait pump.
               (let ((deadline (+ (float-time) 0.15)))
                 (while (< (float-time) deadline)))))
           (setq escaped (catch 'qa-watch-decode (sleep-for 0.1)))
           (let ((deadline (+ (float-time) 2)))
             (while (and (< (length events) 2) (< (float-time) deadline))
               (sleep-for 0.02)))
           (list escaped (equal (nreverse events) (list before after))))
       (coding-system-put coding :post-read-conversion old)
       (dolist (watch watches)
         (when (kqueue-valid-p watch) (kqueue-rm-watch watch)))
       (delete-directory root t)))
   '(escaped t)))

(when (and qa--remacs (eq system-type 'darwin) (fboundp 'kqueue-add-watch))
  (qa-lex
   (let* ((root (make-temp-file "qa-watch-swap-" t))
          (left (expand-file-name "left" root))
          (right (expand-file-name "right" root))
          (temporary (expand-file-name "temporary" root))
          watch renames)
     (unwind-protect
         (progn
           (write-region "left" nil left nil 'silent)
           (write-region "right" nil right nil 'silent)
           (setq watch (file-notify-add-watch
                        root '(change)
                        (lambda (event)
                          (when (eq (nth 1 event) 'renamed)
                            (push (mapcar #'file-name-nondirectory (cddr event)) renames)))))
           ;; Deliver all three kernel changes in one directory snapshot.
           (rename-file left temporary)
           (rename-file right left)
           (rename-file temporary right)
           (let ((deadline (+ (float-time) 2)))
             (while (and (< (length renames) 2) (< (float-time) deadline))
               (read-event nil nil 0.02)))
           (sort renames (lambda (a b) (string-lessp (car a) (car b)))))
       (when watch (file-notify-rm-watch watch))
       (delete-directory root t)))
   '(("left" "right") ("right" "left"))))
(when (and qa--remacs (eq system-type 'darwin) (fboundp 'kqueue-add-watch))
  (qa-lex
   (let ((root (make-temp-file "qa-watch-cancel-" t))
         watch callbacks)
     (unwind-protect
         (progn
           (setq watch
                 (kqueue-add-watch root '(create write)
                   (lambda (_event)
                     (push (kqueue-valid-p watch) callbacks)
                     (when (kqueue-valid-p watch)
                       (kqueue-rm-watch watch)))))
           ;; Both children are observed in the same directory snapshot.
           (write-region "one" nil (expand-file-name "one" root) nil 'quiet)
           (write-region "two" nil (expand-file-name "two" root) nil 'quiet)
           (let ((deadline (+ (float-time) 2)))
             (while (and (null callbacks) (< (float-time) deadline))
               (read-event nil nil 0.02)))
           (list callbacks (kqueue-valid-p watch)))
       (when (and watch (kqueue-valid-p watch)) (kqueue-rm-watch watch))
       (delete-directory root t)))
   '((t) nil)))

(princ (qa--done)) (terpri)
